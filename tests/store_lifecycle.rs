use agent_session_service::{contract::*, error::Error, store::Store};
use serde_json::json;

fn scope(owner: &str, agent: &str) -> Scope {
    Scope {
        owner_id: owner.into(),
        home_id: "home".into(),
        thread_id: "thread".into(),
        agent_id: agent.into(),
    }
}
fn msg(turn: &str, ordinal: u32, role: Role, text: &str, done: bool) -> MessageInput {
    MessageInput {
        message_id: format!("{turn}-{ordinal}"),
        turn_id: turn.into(),
        ordinal,
        role,
        content: text.into(),
        lang: "zh-Hans".into(),
        final_message: done,
    }
}
async fn complete(store: &Store, s: &Scope, id: &str, text: &str) {
    store
        .append(s.clone(), msg(id, 0, Role::User, text, false))
        .await
        .unwrap();
    store
        .append(s.clone(), msg(id, 1, Role::Assistant, "好的", true))
        .await
        .unwrap();
}
// These regressions target final-turn commits. Drain preceding user events as
// successful no-ops so their original CAS/deletion/lease assertions stay focused.
// User-first extraction and markers are exercised directly in message_note_flows.rs.
async fn claim_final_job(
    store: &Store,
) -> agent_session_service::error::Result<Option<JobSnapshot>> {
    loop {
        let next = match store.claim_job_kind("memory").await? {
            Some(job) => Some(job),
            None => store.claim_job_kind("summary").await?,
        };
        let Some(job) = next else {
            return Ok(None);
        };
        if job.job.kind == "dream" {
            let end = job.dream.end_seq;
            store
                .finish_job(
                    job,
                    MaintenanceUpdate {
                        dream_cursor: Some(end),
                        ..Default::default()
                    },
                )
                .await?;
            continue;
        }
        let event = job
            .turn
            .messages
            .iter()
            .find(|m| m.seq == job.job.message_seq)
            .unwrap();
        if job.job.kind == "memory" && !event.input.final_message {
            store.finish_job(job, MaintenanceUpdate::default()).await?;
        } else {
            return Ok(Some(job));
        }
    }
}
#[tokio::test]
async fn ordered_idempotent_turns_public_writer_and_private_isolation() {
    let store = Store::open(":memory:").await.unwrap();
    let s = scope("one", DEFAULT_PUBLIC_AGENT);
    let user = msg("a", 0, Role::User, "宝宝房在哪", false);
    store.append(s.clone(), user.clone()).await.unwrap();
    store.append(s.clone(), user.clone()).await.unwrap();
    let mut conflict = user;
    conflict.content = "不同内容".into();
    assert!(matches!(
        store.append(s.clone(), conflict).await,
        Err(Error::Conflict(_))
    ));
    assert!(store.recent(s.clone(), true, 2).await.unwrap().is_empty());
    store
        .append(s.clone(), msg("a", 1, Role::Assistant, "是否次卧？", false))
        .await
        .unwrap();
    store
        .append(s.clone(), msg("a", 2, Role::User, "是的", false))
        .await
        .unwrap();
    store
        .append(s.clone(), msg("a", 3, Role::Assistant, "记好了", true))
        .await
        .unwrap();
    let recent = store.recent(s.clone(), true, 2).await.unwrap();
    assert_eq!(recent.len(), 2);
    assert_eq!(recent[0].messages.len(), 2);
    assert_eq!(recent[1].messages.len(), 2);
    store
        .append(s.clone(), msg("a", 4, Role::User, "追加", false))
        .await
        .unwrap();
    let other = scope("one", "uclaw");
    assert_eq!(store.recent(other.clone(), true, 2).await.unwrap().len(), 2);
    assert!(store
        .recent(other.clone(), false, 2)
        .await
        .unwrap()
        .is_empty());
    complete(&store, &other, "b", "归档").await;
    assert_eq!(store.recent(s.clone(), true, 2).await.unwrap().len(), 2);
    assert!(store
        .recent(scope("two", DEFAULT_PUBLIC_AGENT), true, 2)
        .await
        .unwrap()
        .is_empty());
    let mut other_home = s;
    other_home.home_id = "other".into();
    assert!(store.recent(other_home, true, 2).await.unwrap().is_empty());
}
#[tokio::test]
async fn memory_cross_thread_cas_and_summary_bytes_are_atomic() {
    let store = Store::open(":memory:").await.unwrap();
    let s = scope("one", DEFAULT_PUBLIC_AGENT);
    complete(&store, &s, "a", "宝宝房就是次卧").await;
    let snap = claim_final_job(&store).await.unwrap().unwrap();
    assert_eq!(snap.job.kind, "memory");
    let update = MaintenanceUpdate {
        memory_extracted: false,
        shared: vec![SharedUpdate {
            operation: agent_session_service::shared::Operation::Upsert,
            id: String::new(),
            category: "device_aliases".into(),
            value: json!([{"alias":"宝宝房","map":"次卧"}]),
            expected_revision: 0,
        }],
        ..Default::default()
    };
    store.finish_job(snap.clone(), update).await.unwrap();
    assert!(store
        .finish_job(snap, MaintenanceUpdate::default())
        .await
        .is_err());
    let mut across = s.clone();
    across.thread_id = "another".into();
    across.agent_id = "uclaw".into();
    assert_eq!(store.shared(across).await.unwrap().len(), 1);
    let summary = claim_final_job(&store).await.unwrap().unwrap();
    assert_eq!(summary.job.kind, "summary");
    let invalid = MaintenanceUpdate {
        summary: Some(Summary {
            text: "字".repeat(1433),
            through_seq: 2,
            ..Default::default()
        }),
        ..Default::default()
    };
    assert!(store.finish_job(summary.clone(), invalid).await.is_err());
    assert!(store.summary(s.clone()).await.unwrap().text.is_empty());
    store
        .finish_job(
            summary,
            MaintenanceUpdate {
                summary: Some(Summary {
                    text: "用户将宝宝房称为次卧".into(),
                    through_seq: 2,
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(store.summary(s).await.unwrap().revision, 1);
}
#[tokio::test]
async fn deleted_thread_cannot_be_resurrected_by_inflight_job() {
    let store = Store::open(":memory:").await.unwrap();
    let s = scope("one", DEFAULT_PUBLIC_AGENT);
    complete(&store, &s, "a", "记住事实").await;
    let snap = claim_final_job(&store).await.unwrap().unwrap();
    store.delete_thread(s.clone()).await.unwrap();
    assert!(store
        .finish_job(snap, MaintenanceUpdate::default())
        .await
        .is_err());
    assert!(store.recent(s.clone(), true, 2).await.unwrap().is_empty());
    assert!(claim_final_job(&store).await.unwrap().is_none());
    complete(&store, &s, "a", "新事实").await;
    assert!(claim_final_job(&store).await.unwrap().is_some());
}
#[tokio::test]
async fn raw_search_literal_keywords_and_time_bounds_are_scoped() {
    let store = Store::open(":memory:").await.unwrap();
    let s = scope("one", "uclaw");
    complete(&store, &s, "a", "查找 100%_[literal] 文档").await;
    complete(&store, &scope("two", "uclaw"), "b", "绝密文件").await;
    assert_eq!(
        store
            .search(s.clone(), None, None, vec!["%_[".into()], 10)
            .await
            .unwrap()
            .len(),
        1
    );
    assert!(store
        .search(s.clone(), None, None, vec!["绝密".into()], 10)
        .await
        .unwrap()
        .is_empty());
    assert!(store
        .search(s.clone(), Some(now_ms() + 1000), None, vec![], 10)
        .await
        .unwrap()
        .is_empty());
    assert!(store.search(s, None, None, vec![], 10).await.is_err());
}
#[tokio::test]
async fn clearing_memories_blocks_historical_reextraction() {
    let store = Store::open(":memory:").await.unwrap();
    let s = scope("one", DEFAULT_PUBLIC_AGENT);
    complete(&store, &s, "a", "记住以后中文").await;
    let snap = claim_final_job(&store).await.unwrap().unwrap();
    store.clear_memory(s.clone(), true).await.unwrap();
    assert!(store
        .finish_job(snap, MaintenanceUpdate::default())
        .await
        .is_err());
    assert!(store.enqueue_memory(s, "a".into()).await.is_err());
}
#[tokio::test]
async fn restart_keeps_queued_work_and_done_jobs_do_not_duplicate() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db.sqlite");
    let s = scope("one", "uclaw");
    let store = Store::open(&path).await.unwrap();
    complete(&store, &s, "a", "归档规则").await;
    drop(store);
    let store = Store::open(&path).await.unwrap();
    let snap = claim_final_job(&store).await.unwrap().unwrap();
    store
        .finish_job(snap, MaintenanceUpdate::default())
        .await
        .unwrap();
    store.enqueue_memory(s, "a".into()).await.unwrap();
    assert!(claim_final_job(&store).await.unwrap().is_none());
}

fn entry(text: &str, kind: MemoryKind) -> MemoryEntry {
    MemoryEntry {
        id: "m1".into(),
        text: text.into(),
        kind,
        created_at_ms: 1,
        create_time: "1970/01/01".into(),
        validity_date: String::new(),
        updated_at_ms: 1,
        last_accessed_at_ms: 0,
        source_thread_id: "thread".into(),
        source_turn_id: "a".into(),
        user_asserted: true,
        evidence: "原话".into(),

        recall_triggers: vec![],
        usage: Default::default(),
    }
}
#[tokio::test]
async fn actual_recall_access_survives_concurrent_maintenance_and_private_isolation() {
    let store = Store::open(":memory:").await.unwrap();
    let s = scope("one", "uclaw");
    complete(&store, &s, "a", "记住发票按月归档").await;
    let snapshot = claim_final_job(&store).await.unwrap().unwrap();
    store
        .finish_job(
            snapshot,
            MaintenanceUpdate {
                private: Some(MemorySnapshot {
                    entries: vec![entry("发票按月归档", MemoryKind::Memory)],
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let mut across = s.clone();
    across.thread_id = "next-thread".into();
    assert_eq!(
        store.private(across.clone()).await.unwrap().entries.len(),
        1
    );
    assert!(store
        .private(scope("one", "ha"))
        .await
        .unwrap()
        .entries
        .is_empty());
    complete(&store, &across, "b", "请归档").await;
    let snapshot = claim_final_job(&store).await.unwrap().unwrap();
    let old_memory = snapshot.private.clone();
    store.touch(s.clone(), vec!["m1".into()]).await.unwrap();
    let accessed = store.private(s.clone()).await.unwrap().entries[0].last_accessed_at_ms;
    assert!(accessed > 0);
    store
        .finish_job(
            snapshot,
            MaintenanceUpdate {
                private: Some(old_memory),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(
        store.private(s).await.unwrap().entries[0].last_accessed_at_ms,
        accessed
    );
}
#[tokio::test]
async fn invalid_private_capacity_does_not_partially_write_shared_memory() {
    let store = Store::open(":memory:").await.unwrap();
    let s = scope("one", "uclaw");
    complete(&store, &s, "a", "记住").await;
    let snap = claim_final_job(&store).await.unwrap().unwrap();
    let update = MaintenanceUpdate {
        memory_extracted: false,
        shared: vec![SharedUpdate {
            operation: agent_session_service::shared::Operation::Upsert,
            id: String::new(),
            category: "volume_preference".into(),
            value: json!([{ "defaultVolumeCap":"40" }]),
            expected_revision: 0,
        }],
        private: Some(MemorySnapshot {
            entries: vec![entry(&"x".repeat(2048), MemoryKind::Memory)],
            ..Default::default()
        }),
        ..Default::default()
    };
    assert!(store.finish_job(snap, update).await.is_err());
    assert!(store.shared(s.clone()).await.unwrap().is_empty());
    assert!(store.private(s).await.unwrap().entries.is_empty());
}
#[tokio::test]
async fn incomplete_turn_started_before_clear_does_not_reextract_after_clear() {
    let store = Store::open(":memory:").await.unwrap();
    let s = scope("one", "uclaw");
    store
        .append(s.clone(), msg("a", 0, Role::User, "秘密", false))
        .await
        .unwrap();
    store.clear_memory(s.clone(), false).await.unwrap();
    store
        .append(s.clone(), msg("a", 1, Role::Assistant, "明白", true))
        .await
        .unwrap();
    assert!(claim_final_job(&store).await.unwrap().is_none());
    complete(&store, &s, "b", "新内容").await;
    let snap = claim_final_job(&store).await.unwrap().unwrap();
    assert!(snap.recent_turns.is_empty());
}
#[tokio::test]
async fn jobs_serialize_shared_scope_but_allow_other_owners() {
    let store = Store::open(":memory:").await.unwrap();
    let a = scope("one", "uclaw");
    let mut b = scope("one", "uclaw");
    b.thread_id = "other-thread".into();
    let c = scope("two", "uclaw");
    complete(&store, &a, "a", "first").await;
    complete(&store, &b, "b", "second").await;
    complete(&store, &c, "c", "third").await;
    let first = claim_final_job(&store).await.unwrap().unwrap();
    assert_eq!(first.job.scope, a);
    let parallel = claim_final_job(&store).await.unwrap().unwrap();
    assert_eq!(parallel.job.scope, c);
    assert!(claim_final_job(&store).await.unwrap().is_none());
    store
        .finish_job(first, MaintenanceUpdate::default())
        .await
        .unwrap();
    assert_eq!(claim_final_job(&store).await.unwrap().unwrap().job.scope, b);
}
#[tokio::test]
async fn expired_lease_retries_and_rejects_stale_attempt() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db.sqlite");
    let store = Store::open(&path).await.unwrap();
    let s = scope("one", "uclaw");
    complete(&store, &s, "a", "first").await;
    let first = claim_final_job(&store).await.unwrap().unwrap();
    let connection = rusqlite::Connection::open(&path).unwrap();
    connection
        .execute("UPDATE jobs SET lease_until_ms=0", [])
        .unwrap();
    assert!(claim_final_job(&store).await.unwrap().is_none());
    connection
        .execute("UPDATE jobs SET next_at_ms=0", [])
        .unwrap();
    let second = claim_final_job(&store).await.unwrap().unwrap();
    assert_eq!(second.job.attempts, 2);
    assert!(store
        .finish_job(first, MaintenanceUpdate::default())
        .await
        .is_err());
    store
        .finish_job(second, MaintenanceUpdate::default())
        .await
        .unwrap();
}
#[tokio::test]
async fn queue_capacity_evicts_oldest_pending_job_without_rolling_back_dialogue() {
    let store = Store::open(":memory:").await.unwrap();
    let s = scope("one", "uclaw");
    for n in 0..63 {
        complete(&store, &s, &format!("t{n}"), "synthetic").await;
    }
    store
        .append(s.clone(), msg("over", 0, Role::User, "last", false))
        .await
        .unwrap();
    store
        .append(s.clone(), msg("filler", 0, Role::User, "capacity", false))
        .await
        .unwrap();
    // 129th job triggers oldest pending eviction, while the dialogue turn commits cleanly!
    store
        .append(s.clone(), msg("over", 1, Role::Assistant, "done", true))
        .await
        .unwrap();
    assert!(store
        .recent(s.clone(), false, 2)
        .await
        .unwrap()
        .iter()
        .any(|t| t.turn_id == "over"));
    let jobs = store.jobs(s).await.unwrap();
    assert_eq!(jobs["counts"]["pending"], 128);
    assert_eq!(jobs["counts"]["canceled"], 1);
}

#[tokio::test]
async fn unicode_keyword_casefold_is_literal_for_german() {
    let store = Store::open(":memory:").await.unwrap();
    let s = scope("one", "uclaw");
    complete(&store, &s, "a", "Äpfel und ÖL 100%").await;
    assert_eq!(
        store
            .search(s.clone(), None, None, vec!["äpfel".into()], 10)
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        store
            .search(s, None, None, vec!["öl".into()], 10)
            .await
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn legacy_database_is_rejected_without_creating_new_service_tables() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("legacy.sqlite");
    let connection = rusqlite::Connection::open(&path).unwrap();
    connection
        .execute("CREATE TABLE old_messages(text TEXT)", [])
        .unwrap();
    assert!(matches!(
        Store::open(&path).await,
        Err(Error::Invalid("legacy_database_requires_migration"))
    ));
    let count: i64 = connection
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE name='turns'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count, 0);
}
#[tokio::test]
async fn purge_owner_revokes_inflight_and_preserves_other_owner() {
    let store = Store::open(":memory:").await.unwrap();
    let a = scope("one", "uclaw");
    let b = scope("two", "uclaw");
    complete(&store, &a, "a", "private").await;
    complete(&store, &b, "b", "safe").await;
    let job = claim_final_job(&store).await.unwrap().unwrap();
    store.purge_owner(a.clone()).await.unwrap();
    assert!(store
        .finish_job(job, MaintenanceUpdate::default())
        .await
        .is_err());
    assert!(store.recent(a.clone(), false, 2).await.unwrap().is_empty());
    assert_eq!(store.recent(b, false, 2).await.unwrap().len(), 1);
    complete(&store, &a, "a", "new generation").await;
    assert_eq!(store.recent(a, false, 2).await.unwrap().len(), 1);
}
#[tokio::test]
async fn dead_summary_does_not_block_later_summary_and_requires_operator_retry() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db.sqlite");
    let store = Store::open(&path).await.unwrap();
    let s = scope("one", DEFAULT_PUBLIC_AGENT);
    complete(&store, &s, "a", "first").await;
    let memory = claim_final_job(&store).await.unwrap().unwrap();
    store
        .finish_job(memory, MaintenanceUpdate::default())
        .await
        .unwrap();
    let first = claim_final_job(&store).await.unwrap().unwrap();
    assert_eq!(first.job.kind, "summary");
    let connection = rusqlite::Connection::open(&path).unwrap();
    connection
        .execute(
            "UPDATE jobs SET state='dead',attempts=3 WHERE kind='summary'",
            [],
        )
        .unwrap();
    complete(&store, &s, "b", "second").await;
    let second_memory = claim_final_job(&store).await.unwrap().unwrap();
    assert_eq!(second_memory.job.kind, "memory");
    store
        .finish_job(second_memory, MaintenanceUpdate::default())
        .await
        .unwrap();
    let later = claim_final_job(&store).await.unwrap().unwrap();
    assert_eq!(later.job.turn_id, "b");
    assert_eq!(later.job.kind, "summary");
    assert!(store
        .retry_job(s, "summary".into(), "a".into())
        .await
        .is_err());
}
#[tokio::test]
async fn agent_enqueue_cannot_bypass_dead_review_without_operator_decision() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db.sqlite");
    let store = Store::open(&path).await.unwrap();
    let s = scope("one", "uclaw");
    complete(&store, &s, "a", "fact").await;
    let connection = rusqlite::Connection::open(&path).unwrap();
    connection
        .execute("UPDATE jobs SET state='dead',attempts=3", [])
        .unwrap();
    assert_eq!(
        store.enqueue_memory(s, "a".into()).await.unwrap()["status"],
        "dead"
    );
    assert!(claim_final_job(&store).await.unwrap().is_none());
}

#[tokio::test]
async fn zero_access_count_cannot_be_committed() {
    let store = Store::open(":memory:").await.unwrap();
    let s = scope("one", "uclaw");
    complete(&store, &s, "a", "new fact").await;
    let job = claim_final_job(&store).await.unwrap().unwrap();
    let mut old = entry("obsolete", MemoryKind::Memory);
    old.usage.access_count = 0;
    assert!(store
        .finish_job(
            job,
            MaintenanceUpdate {
                private: Some(MemorySnapshot {
                    entries: vec![old],
                    ..Default::default()
                }),
                ..Default::default()
            }
        )
        .await
        .is_err());
}
#[tokio::test]
async fn clearing_dead_memory_job_allows_new_turn_to_progress() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db.sqlite");
    let store = Store::open(&path).await.unwrap();
    let s = scope("one", "uclaw");
    complete(&store, &s, "a", "old").await;
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute("UPDATE jobs SET state='dead',attempts=3", [])
        .unwrap();
    store.clear_memory(s.clone(), false).await.unwrap();
    complete(&store, &s, "b", "new").await;
    assert_eq!(
        claim_final_job(&store).await.unwrap().unwrap().job.turn_id,
        "b"
    );
}

#[tokio::test]
async fn foreign_versioned_database_is_rejected_without_mutation() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("other.sqlite");
    let connection = rusqlite::Connection::open(&path).unwrap();
    connection
        .execute_batch("CREATE TABLE old_messages(text TEXT); PRAGMA user_version=1;")
        .unwrap();
    assert!(matches!(
        Store::open(&path).await,
        Err(Error::Invalid("foreign_database"))
    ));
}
#[tokio::test]
async fn database_file_and_wal_do_not_expose_user_data_to_other_accounts() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db.sqlite");
    let store = Store::open(&path).await.unwrap();
    complete(&store, &scope("one", "uclaw"), "a", "private").await;
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        std::fs::metadata(dir.path().join("db.sqlite-wal"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
}

#[tokio::test]
async fn a_job_token_cannot_be_rebound_to_another_owner_scope() {
    let store = Store::open(":memory:").await.unwrap();
    let a = scope("one", "uclaw");
    complete(&store, &a, "a", "source").await;
    let mut job = claim_final_job(&store).await.unwrap().unwrap();
    job.job.scope.owner_id = "other".into();
    assert!(store
        .finish_job(
            job,
            MaintenanceUpdate {
                memory_extracted: false,
                shared: vec![SharedUpdate {
                    operation: agent_session_service::shared::Operation::Upsert,
                    id: String::new(),
                    category: "volume_preference".into(),
                    value: json!([{"defaultVolumeCap":"40"}]),
                    expected_revision: 0
                }],
                ..Default::default()
            }
        )
        .await
        .is_err());
    assert!(store
        .shared(scope("other", "uclaw"))
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn category_conflict_rolls_back_every_category_and_keeps_job_retryable() {
    let store = Store::open(":memory:").await.unwrap();
    let s = scope("one", DEFAULT_PUBLIC_AGENT);
    complete(&store, &s, "a", "first").await;
    let first = claim_final_job(&store).await.unwrap().unwrap();
    store
        .finish_job(
            first,
            MaintenanceUpdate {
                memory_extracted: false,
                shared: vec![SharedUpdate {
                    operation: agent_session_service::shared::Operation::Upsert,
                    id: String::new(),
                    category: "volume_preference".into(),
                    value: json!([{ "defaultVolumeCap":"40" }]),
                    expected_revision: 0,
                }],
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let summary = store.claim_job_kind("summary").await.unwrap().unwrap();
    store
        .finish_job(
            summary.clone(),
            MaintenanceUpdate {
                summary: Some(Summary {
                    through_seq: summary.job.message_seq,
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    complete(&store, &s, "b", "second").await;
    let second = claim_final_job(&store).await.unwrap().unwrap();
    let bad = MaintenanceUpdate {
        memory_extracted: false,
        shared: vec![
            SharedUpdate {
                operation: agent_session_service::shared::Operation::Upsert,
                id: String::new(),
                category: "locale_preference".into(),
                value: json!([{ "locale":"de" }]),
                expected_revision: 0,
            },
            SharedUpdate {
                operation: agent_session_service::shared::Operation::Upsert,
                id: String::new(),
                category: "volume_preference".into(),
                value: json!([{ "defaultVolumeCap":"50" }]),
                expected_revision: 0,
            },
        ],
        ..Default::default()
    };
    assert!(matches!(
        store.finish_job(second.clone(), bad).await,
        Err(Error::Conflict("revision_conflict"))
    ));
    let current = store.shared(s.clone()).await.unwrap();
    assert_eq!(current.len(), 1);
    assert_eq!(current[0].value[0]["defaultVolumeCap"], "40");
    store
        .finish_job(
            second,
            MaintenanceUpdate {
                memory_extracted: false,
                shared: vec![SharedUpdate {
                    operation: agent_session_service::shared::Operation::Upsert,
                    id: String::new(),
                    category: "volume_preference".into(),
                    value: json!([{ "defaultVolumeCap":"50" }]),
                    expected_revision: 1,
                }],
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(store.shared(s).await.unwrap()[0].revision, 2);
}
#[tokio::test]
async fn deleting_source_thread_preserves_derived_cross_thread_memory() {
    let store = Store::open(":memory:").await.unwrap();
    let a = scope("one", "uclaw");
    complete(&store, &a, "a", "personal fact").await;
    let first = claim_final_job(&store).await.unwrap().unwrap();
    store
        .finish_job(
            first,
            MaintenanceUpdate {
                private: Some(MemorySnapshot {
                    entries: vec![entry("personal fact", MemoryKind::Memory)],
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let mut b = a.clone();
    b.thread_id = "new-thread".into();
    complete(&store, &b, "b", "followup").await;
    let second = claim_final_job(&store).await.unwrap().unwrap();
    let mut revised = second.private.clone();
    revised.entries[0].text = "derived personal fact".into();
    revised.entries[0].source_thread_id = b.thread_id.clone();
    store
        .finish_job(
            second,
            MaintenanceUpdate {
                private: Some(revised),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    store.delete_thread(a).await.unwrap();
    assert_eq!(
        store.private(b.clone()).await.unwrap().entries[0].text,
        "derived personal fact"
    );
    assert_eq!(store.recent(b, false, 2).await.unwrap().len(), 1);
}
#[tokio::test]
async fn turn_byte_limit_preserves_all_completed_clarification_messages() {
    let store = Store::open(":memory:").await.unwrap();
    let s = scope("one", "uclaw");
    let chunk = "x".repeat(16384);
    store
        .append(s.clone(), msg("a", 0, Role::User, &chunk, false))
        .await
        .unwrap();
    for n in 1..4 {
        store
            .append(s.clone(), msg("a", n, Role::Tool, &chunk, false))
            .await
            .unwrap();
    }
    assert!(matches!(
        store
            .append(s.clone(), msg("a", 4, Role::Assistant, "done", true))
            .await,
        Err(Error::Capacity)
    ));
    assert!(store.recent(s, false, 2).await.unwrap().is_empty());
}

#[tokio::test]
async fn in_flight_capacity_maintenance_cannot_demote_a_newly_recalled_hot_fact() {
    let store = Store::open(":memory:").await.unwrap();
    let s = scope("one", "uclaw");
    complete(&store, &s, "seed", "计划").await;
    let job = claim_final_job(&store).await.unwrap().unwrap();
    let mut entries = (0..4)
        .map(|i| {
            let mut m = entry(&"事实".repeat(75), MemoryKind::Memory);
            m.id = format!("m{i}");
            m
        })
        .collect::<Vec<_>>();
    store
        .finish_job(
            job,
            MaintenanceUpdate {
                private: Some(MemorySnapshot {
                    entries: entries.clone(),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    complete(&store, &s, "next", "新增计划").await;
    let job = claim_final_job(&store).await.unwrap().unwrap();
    let mut update = job.private.clone();
    entries = update.entries.clone();
    entries[0].kind = MemoryKind::Memory;
    let mut extra = entry(&"新事实".repeat(50), MemoryKind::Memory);
    extra.id = "new".into();
    entries.push(extra);
    update.entries = entries;
    store.touch(s.clone(), vec!["m0".into()]).await.unwrap();
    store
        .finish_job(
            job,
            MaintenanceUpdate {
                private: Some(update),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let current = store.private(s).await.unwrap();
    let recalled = current.entries.iter().find(|m| m.id == "m0").unwrap();
    assert_eq!(recalled.kind, MemoryKind::Memory);
    assert_eq!(recalled.usage.recall_count, 1);
    assert!(current.entries.len() <= MEMORY_ITEMS);
}

#[tokio::test]
async fn maintenance_cannot_erase_an_entry_recalled_after_snapshot() {
    let store = Store::open(":memory:").await.unwrap();
    let s = scope("recall-race", "uclaw");
    complete(&store, &s, "first", "记住归档习惯").await;
    let first = claim_final_job(&store).await.unwrap().unwrap();
    store
        .finish_job(
            first,
            MaintenanceUpdate {
                private: Some(MemorySnapshot {
                    entries: vec![entry("发票按月归档", MemoryKind::Memory)],
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    complete(&store, &s, "next", "记忆维护").await;
    let pending = claim_final_job(&store).await.unwrap().unwrap();
    let mut proposed = pending.private.clone();
    proposed.entries.clear();
    store.touch(s.clone(), vec!["m1".into()]).await.unwrap();
    // Concurrent touch no longer fails the job with revision_conflict, AND the freshly
    // recalled entry is preserved rather than erased by the stale snapshot.
    store
        .finish_job(
            pending,
            MaintenanceUpdate {
                private: Some(proposed),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let saved = store.private(s).await.unwrap();
    assert_eq!(saved.entries.len(), 1);
    assert_eq!(saved.entries[0].usage.recall_count, 1);
    assert!(saved.entries[0].usage.last_recalled_at_ms.is_some());
}
#[tokio::test]
async fn schema_four_summary_migrates_and_structured_notes_survive_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("notes.sqlite");
    {
        let c = rusqlite::Connection::open(&path).unwrap();
        let schema = include_str!("../evaluation/schema_v5.sql")
            .replace(", document_json TEXT NOT NULL DEFAULT '{}'", "")
            .replace("user_version = 5", "user_version = 4");
        // The fixture follows the exact v4 schema without the structured document column.
        let schema = schema.replace(" document_json TEXT NOT NULL DEFAULT '{}',\n", "");
        c.execute_batch(&schema).unwrap();
        c.execute("INSERT INTO summaries(owner_id,home_id,thread_id,text,through_seq,revision,updated_at_ms) VALUES('one','home','thread','旧摘要',0,0,1)",[]).unwrap();
    }
    let store = Store::open(&path).await.unwrap();
    let s = scope("one", DEFAULT_PUBLIC_AGENT);
    assert_eq!(store.summary(s.clone()).await.unwrap().text, "旧摘要");
    complete(&store, &s, "turn", "计划去苏州").await;
    let memory = claim_final_job(&store).await.unwrap().unwrap();
    assert_eq!(memory.job.kind, "memory");
    store
        .finish_job(memory, MaintenanceUpdate::default())
        .await
        .unwrap();
    let job = claim_final_job(&store).await.unwrap().unwrap();
    let document = NoteDocument {
        version: 1,
        summaries: vec![NoteItem {
            text: "旧摘要".into(),
            anchors: vec![],
            first_seq: 0,
            last_seq: 0,
        }],
        refined: vec![NoteItem {
            text: "计划去苏州".into(),
            anchors: vec!["苏州".into()],
            first_seq: 1,
            last_seq: 1,
        }],
        compression_count: 3,
        ..Default::default()
    };
    let summary = Summary {
        text: "##已经总结过的对话摘要:\n旧摘要\n\n##已经进行的对话精炼:\n计划去苏州".into(),
        document,
        through_seq: job.turn.messages.last().unwrap().seq,
        revision: 0,
        updated_at_ms: now_ms(),
    };
    store
        .finish_job(
            job,
            MaintenanceUpdate {
                summary: Some(summary),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    drop(store);
    let reopened = Store::open(&path).await.unwrap();
    let got = reopened.summary(s).await.unwrap();
    assert_eq!(got.document.compression_count, 3);
    assert_eq!(got.document.refined[0].anchors, vec!["苏州"]);
    assert_eq!(
        got.text,
        "##已经总结过的对话摘要:\n旧摘要\n\n##已经进行的对话精炼:\n计划去苏州"
    );
}
