use agent_session_service::{
    contract::*,
    error::{Error, Result},
    lifecycle::Maintenance,
    memory_stages::thermal,
    model::Model,
    retrieval,
    shared::Policy,
    store::Store,
    tiering,
};
use async_trait::async_trait;
use serde_json::{json, Value};
use std::{
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

fn scope(agent: &str) -> Scope {
    Scope {
        owner_id: "cursor-owner".into(),
        home_id: "home".into(),
        thread_id: "private-thread".into(),
        agent_id: agent.into(),
    }
}
fn memory(id: &str, text: &str, age: i64, count: u64) -> MemoryEntry {
    let time = now_ms() - age * 86_400_000;
    MemoryEntry {
        id: id.into(),
        text: text.into(),
        tier: MemoryTier::Outdated,
        created_at_ms: time,
        updated_at_ms: time,
        last_accessed_at_ms: time,
        source_thread_id: "seed".into(),
        source_turn_id: "seed".into(),
        user_asserted: true,
        evidence: text.into(),
        superseded_by: None,
        usage: MemoryUsage {
            access_count: count,
            ..Default::default()
        },
    }
}
async fn append(store: &Store, s: &Scope, turn: &str, ordinal: u32, role: Role, text: &str) -> i64 {
    store
        .append(
            s.clone(),
            MessageInput {
                message_id: format!("{turn}-{ordinal}"),
                turn_id: turn.into(),
                ordinal,
                final_message: role == Role::Assistant,
                role,
                content: text.into(),
            },
        )
        .await
        .unwrap()["message_seq"]
        .as_i64()
        .unwrap()
}
async fn seed(store: &Store, agent: &str) {
    seed_text(store, agent, "自行车购买凭证保存在蓝色文件袋").await;
}
async fn seed_text(store: &Store, agent: &str, text: &str) {
    let s = scope(agent);
    append(store, &s, "seed", 0, Role::User, "初始化私有记忆").await;
    let snapshot = store.claim_job_kind("memory").await.unwrap().unwrap();
    store
        .finish_job(
            snapshot,
            MaintenanceUpdate {
                private: Some(MemorySnapshot {
                    entries: vec![memory("receipt", text, 20, 3)],
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
}
async fn claim_private(store: &Store, agent: &str) -> JobSnapshot {
    loop {
        let s = store.claim_job_kind("memory").await.unwrap().unwrap();
        if s.job.scope.agent_id == agent {
            return s;
        }
        store
            .finish_job(s, MaintenanceUpdate::default())
            .await
            .unwrap();
    }
}
#[derive(Default)]
struct Inspect {
    calls: Mutex<Vec<Value>>,
    fail: Mutex<bool>,
    no_selection: bool,
    extracts: AtomicUsize,
}
#[async_trait]
impl Model for Inspect {
    async fn complete(&self, task: &str, input: Value, _: Duration) -> Result<Value> {
        match task {
            "profile_stability" => Ok(
                json!({"classifications":input["candidates"].as_array().unwrap().iter().map(|v|json!({"id":v["id"],"subject":"unknown","persistence":"unknown"})).collect::<Vec<_>>()}),
            ),
            "profile_maintain" => Ok(json!({"promote_ids":[],"remove_ids":[],"demote_ids":[]})),
            "extract_private_memory" => {
                self.extracts.fetch_add(1, Ordering::SeqCst);
                Ok(json!({"private":[]}))
            }
            "dream_consolidate" => Ok(json!({"merges":[],"conflicts":[]})),
            "cold_conflicts" => Ok(json!({"conflicts":[]})),
            "context_relevance" => {
                self.calls.lock().unwrap().push(input);
                if *self.fail.lock().unwrap() {
                    Err(Error::Model)
                } else if self.no_selection {
                    Ok(json!({"ids":[]}))
                } else {
                    Ok(json!({"ids":["c0"]}))
                }
            }
            _ => panic!("unexpected task {task}"),
        }
    }
}
fn worker(store: Store, model: Arc<Inspect>) -> Maintenance {
    Maintenance {
        store,
        model,
        policy: Arc::new(Policy::defaults().unwrap()),
        config: Default::default(),
        wake: Arc::new(tokio::sync::Notify::new()),
    }
}
#[test]
fn dream_access_increments_global_count_without_resetting_age() {
    let now = now_ms();
    let mut old = memory("receipt", "自行车购买凭证", 20, 3);
    // Use the same clock sample as the expected 20-day decay. A second
    // now_ms() inside memory() can cross a millisecond under test load.
    old.last_accessed_at_ms = now - 20 * 86_400_000;
    let access = old.last_accessed_at_ms;
    let mut s = MemorySnapshot {
        entries: vec![old],
        ..Default::default()
    };
    thermal::apply(&mut s, &["receipt".into()], json!({"ids":["c0"]}), now).unwrap();
    let m = &s.entries[0];
    assert_eq!(m.usage.access_count, 4);
    assert_eq!(m.last_accessed_at_ms, access);
    assert_eq!(m.usage.recall_count, 0);
    assert!((tiering::score(m, now) - 4.0 * (-2.0f64).exp()).abs() < 1e-10);
}
#[test]
fn timeout_ranking_uses_seventy_thirty_normalized_weights() {
    let a = memory("specific", "alpha beta other other", 0, 1);
    let b = memory("popular", "alpha", 0, 100);
    let entries = vec![a, b];
    let bm = retrieval::bm25_scores("alpha beta", &entries);
    let max = bm.iter().copied().fold(0.0f64, f64::max);
    let mut expected = (0..2).collect::<Vec<_>>();
    expected.sort_by(|&a, &b| {
        (0.7 * bm[b] / max + 0.3 * entries[b].usage.access_count as f64 / 100.0)
            .total_cmp(&(0.7 * bm[a] / max + 0.3 * entries[a].usage.access_count as f64 / 100.0))
    });
    let got = retrieval::rank("alpha beta", &entries, true, now_ms(), 2);
    assert_eq!(
        got.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
        expected
            .iter()
            .map(|&i| entries[i].id.as_str())
            .collect::<Vec<_>>()
    );
}
#[tokio::test]
async fn dream_reads_public_user_and_assistant_and_commits_cursor() {
    let store = Store::open(":memory:").await.unwrap();
    seed(&store, "planner").await;
    let mut public = scope(DEFAULT_PUBLIC_AGENT);
    public.thread_id = "public-thread".into();
    append(
        &store,
        &public,
        "public",
        0,
        Role::User,
        "自行车售后需要什么资料？",
    )
    .await;
    let last = append(
        &store,
        &public,
        "public",
        1,
        Role::Assistant,
        "请准备自行车购买凭证。",
    )
    .await;
    append(
        &store,
        &scope("planner"),
        "trigger",
        0,
        Role::User,
        "请继续处理这件事",
    )
    .await;
    let model = Arc::new(Inspect::default());
    let w = worker(store.clone(), model.clone());
    let snapshot = claim_private(&store, "planner").await;
    let update = w.process(&snapshot).await.unwrap();
    store.finish_job(snapshot, update).await.unwrap();
    let calls = model.calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 1);
    let text = calls[0]["context"].as_str().unwrap();
    assert!(text.contains("user: 自行车售后需要什么资料？"));
    assert!(text.contains("assistant: 请准备自行车购买凭证。"));
    assert!(!text.contains("请继续处理这件事"));
    assert_eq!(
        store.jobs(scope("planner")).await.unwrap()["dream_cursor"],
        last
    );
}

#[tokio::test]
async fn paginated_dialogue_drains_fixed_high_water_without_reextracting() {
    for body_size in [40, 1100] {
        let store = Store::open(":memory:").await.unwrap();
        seed(&store, "planner").await;
        let public = scope(DEFAULT_PUBLIC_AGENT);
        let mut expected = Vec::new();
        for i in 0..70 {
            let text = format!("自行车购买凭证记录{i} {}", "x".repeat(body_size));
            expected.push(append(&store, &public, &format!("p{i}"), 0, Role::User, &text).await);
        }
        append(
            &store,
            &scope("planner"),
            "trigger",
            0,
            Role::User,
            "继续查找自行车资料",
        )
        .await;
        let model = Arc::new(Inspect {
            no_selection: true,
            ..Default::default()
        });
        let w = worker(store.clone(), model.clone());
        let mut snapshot = claim_private(&store, "planner").await;
        let id = snapshot.job.id;
        let head = *expected.last().unwrap();
        // A message arriving after the job starts must not extend this job forever.
        let later = append(
            &store,
            &public,
            "later",
            0,
            Role::User,
            "自行车购买凭证的新增信息",
        )
        .await;
        let mut seen = Vec::new();
        let mut pages = 0;
        loop {
            pages += 1;
            assert_eq!(snapshot.job.id, id);
            assert_eq!(snapshot.dream.through_seq, head);
            assert!(snapshot.dream.messages.len() <= 64);
            assert!(
                snapshot
                    .dream
                    .messages
                    .iter()
                    .map(|m| m.content.len())
                    .sum::<usize>()
                    <= 32768
            );
            assert_eq!(snapshot.dream.extraction_done, pages > 1);
            seen.extend(snapshot.dream.messages.iter().map(|m| m.seq));
            let end = snapshot.dream.end_seq;
            let update = w.process(&snapshot).await.unwrap();
            store.finish_job(snapshot, update).await.unwrap();
            if end == head {
                break;
            }
            snapshot = claim_private(&store, "planner").await;
        }
        assert!(pages > 1);
        assert_eq!(seen, expected);
        assert_eq!(model.extracts.load(Ordering::SeqCst), 1);
        assert_eq!(model.calls.lock().unwrap().len(), pages);
        append(
            &store,
            &scope("planner"),
            "next",
            0,
            Role::User,
            "继续查找自行车资料",
        )
        .await;
        let next = claim_private(&store, "planner").await;
        assert_eq!(next.dream.after_seq, head);
        assert_eq!(
            next.dream
                .messages
                .iter()
                .map(|m| m.seq)
                .collect::<Vec<_>>(),
            vec![later]
        );
    }
}

#[tokio::test]
async fn failed_relevance_and_invalid_checkpoint_leave_memory_and_cursor_unchanged() {
    let store = Store::open(":memory:").await.unwrap();
    seed(&store, "planner").await;
    let end = append(
        &store,
        &scope(DEFAULT_PUBLIC_AGENT),
        "public",
        0,
        Role::User,
        "需要自行车购买凭证",
    )
    .await;
    append(
        &store,
        &scope("planner"),
        "trigger",
        0,
        Role::User,
        "继续查找自行车资料",
    )
    .await;
    let model = Arc::new(Inspect::default());
    *model.fail.lock().unwrap() = true;
    let w = worker(store.clone(), model.clone());
    let snapshot = claim_private(&store, "planner").await;
    assert!(w.process(&snapshot).await.is_err());
    assert_eq!(
        store.jobs(scope("planner")).await.unwrap()["dream_cursor"],
        0
    );
    assert_eq!(
        store.private(scope("planner")).await.unwrap().entries[0]
            .usage
            .access_count,
        3
    );
    *model.fail.lock().unwrap() = false;
    let mut update = w.process(&snapshot).await.unwrap();
    update.dream_cursor = Some(end + 1);
    assert!(store.finish_job(snapshot.clone(), update).await.is_err());
    assert_eq!(
        store.private(scope("planner")).await.unwrap().entries[0]
            .usage
            .access_count,
        3
    );
    assert_eq!(
        store.jobs(scope("planner")).await.unwrap()["dream_cursor"],
        0
    );
    let update = w.process(&snapshot).await.unwrap();
    store
        .finish_job(snapshot.clone(), update.clone())
        .await
        .unwrap();
    assert!(store.finish_job(snapshot, update).await.is_err());
    assert_eq!(
        store.private(scope("planner")).await.unwrap().entries[0]
            .usage
            .access_count,
        4
    );
    assert_eq!(
        store.jobs(scope("planner")).await.unwrap()["dream_cursor"],
        end
    );
}

#[tokio::test]
async fn concurrent_foreground_recall_and_dream_increment_are_both_preserved() {
    let store = Store::open(":memory:").await.unwrap();
    // An oversized cold fact remains cold after recall, so the usage merge
    // can proceed without a structural revision conflict.
    seed_text(
        &store,
        "planner",
        &format!("自行车购买凭证 {}", "x".repeat(2200)),
    )
    .await;
    append(
        &store,
        &scope(DEFAULT_PUBLIC_AGENT),
        "public",
        0,
        Role::User,
        "需要自行车购买凭证",
    )
    .await;
    append(
        &store,
        &scope("planner"),
        "trigger",
        0,
        Role::User,
        "继续查找自行车资料",
    )
    .await;
    let w = worker(store.clone(), Arc::new(Inspect::default()));
    let snapshot = claim_private(&store, "planner").await;
    let update = w.process(&snapshot).await.unwrap();
    store
        .touch(scope("planner"), vec!["receipt".into()])
        .await
        .unwrap();
    let touched = store.private(scope("planner")).await.unwrap();
    store.finish_job(snapshot, update).await.unwrap();
    let after = store.private(scope("planner")).await.unwrap();
    let m = &after.entries[0];
    assert_eq!(m.usage.access_count, 5);
    assert_eq!(m.usage.recall_count, 1);
    assert_eq!(m.usage.context_hits, 1);
    assert_eq!(
        m.last_accessed_at_ms,
        touched.entries[0].last_accessed_at_ms
    );
}

#[tokio::test]
async fn cursor_persists_across_threads_and_isolates_agents_owners_homes_and_roles() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cursor.sqlite");
    let store = Store::open(&path).await.unwrap();
    seed(&store, "planner").await;
    let public = scope(DEFAULT_PUBLIC_AGENT);
    let first = append(&store, &public, "public", 0, Role::User, "自行车购买凭证").await;
    append(
        &store,
        &public,
        "public",
        1,
        Role::Tool,
        "工具输出不会进入Dream",
    )
    .await;
    let end = append(
        &store,
        &public,
        "public",
        2,
        Role::Assistant,
        "请查找自行车购买凭证",
    )
    .await;
    for field in ["owner", "home"] {
        let mut other = public.clone();
        if field == "owner" {
            other.owner_id = "other".into();
        } else {
            other.home_id = "other".into();
        }
        append(
            &store,
            &other,
            "foreign",
            0,
            Role::User,
            "隔离的自行车购买凭证",
        )
        .await;
    }
    append(
        &store,
        &scope("planner"),
        "trigger",
        0,
        Role::User,
        "继续查找自行车资料",
    )
    .await;
    let w = worker(store.clone(), Arc::new(Inspect::default()));
    let snapshot = claim_private(&store, "planner").await;
    assert_eq!(
        snapshot
            .dream
            .messages
            .iter()
            .map(|m| m.seq)
            .collect::<Vec<_>>(),
        vec![first, end]
    );
    let update = w.process(&snapshot).await.unwrap();
    store.finish_job(snapshot, update).await.unwrap();
    drop(w);
    drop(store);
    let store = Store::open(&path).await.unwrap();
    let mut next_scope = scope("planner");
    next_scope.thread_id = "another-private-thread".into();
    append(
        &store,
        &next_scope,
        "next",
        0,
        Role::User,
        "继续查找自行车资料",
    )
    .await;
    let next = claim_private(&store, "planner").await;
    assert_eq!(next.dream.after_seq, end);
    assert!(next.dream.messages.is_empty());
    store
        .finish_job(next, MaintenanceUpdate::default())
        .await
        .unwrap();
    append(
        &store,
        &scope("another-agent"),
        "start",
        0,
        Role::User,
        "继续查找自行车资料",
    )
    .await;
    let other = claim_private(&store, "another-agent").await;
    assert_eq!(other.dream.after_seq, 0);
    assert_eq!(other.dream.messages.len(), 2);
}

#[tokio::test]
async fn clear_revokes_inflight_dream_and_prevents_historical_replay() {
    let store = Store::open(":memory:").await.unwrap();
    seed(&store, "planner").await;
    append(
        &store,
        &scope(DEFAULT_PUBLIC_AGENT),
        "public",
        0,
        Role::User,
        "需要自行车购买凭证",
    )
    .await;
    append(
        &store,
        &scope("planner"),
        "trigger",
        0,
        Role::User,
        "继续查找自行车资料",
    )
    .await;
    let snapshot = claim_private(&store, "planner").await;
    let update = worker(store.clone(), Arc::new(Inspect::default()))
        .process(&snapshot)
        .await
        .unwrap();
    store.clear_memory(scope("planner"), false).await.unwrap();
    assert!(store.finish_job(snapshot, update).await.is_err());
    assert!(store
        .private(scope("planner"))
        .await
        .unwrap()
        .entries
        .is_empty());
    append(
        &store,
        &scope("planner"),
        "after-clear",
        0,
        Role::User,
        "继续查找自行车资料",
    )
    .await;
    assert!(claim_private(&store, "planner")
        .await
        .dream
        .messages
        .is_empty());
}

#[tokio::test]
async fn no_public_dialogue_never_falls_back_to_private_messages() {
    let store = Store::open(":memory:").await.unwrap();
    seed(&store, "planner").await;
    append(
        &store,
        &scope("planner"),
        "private",
        0,
        Role::User,
        "需要自行车购买凭证",
    )
    .await;
    let model = Arc::new(Inspect::default());
    let snapshot = claim_private(&store, "planner").await;
    let update = worker(store.clone(), model.clone())
        .process(&snapshot)
        .await
        .unwrap();
    store.finish_job(snapshot, update).await.unwrap();
    assert!(model.calls.lock().unwrap().is_empty());
    assert_eq!(
        store.private(scope("planner")).await.unwrap().entries[0].tier,
        MemoryTier::Outdated
    );
}

#[test]
fn promotion_does_not_protect_very_old_memory_from_capacity_pressure() {
    let now = now_ms();
    let mut hot = memory("hot", &"a".repeat(1900), 0, 2);
    hot.tier = MemoryTier::Active;
    let cold = memory("cold", &"b".repeat(300), 100, 1);
    let age = cold.last_accessed_at_ms;
    let mut state = MemorySnapshot {
        entries: vec![hot, cold],
        ..Default::default()
    };
    thermal::apply(&mut state, &["cold".into()], json!({"ids":["c0"]}), now).unwrap();
    let m = state.entries.iter().find(|m| m.id == "cold").unwrap();
    assert_eq!(m.tier, MemoryTier::Outdated);
    assert_eq!(m.last_accessed_at_ms, age);
    assert_eq!(m.usage.access_count, 2);
    assert!(memory_bytes(&state.entries, MemoryTier::Active) <= 2048);
}

#[tokio::test]
async fn v7_migration_preserves_memories_and_initializes_checkpoint_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("legacy.sqlite");
    let store = Store::open(&path).await.unwrap();
    seed(&store, "planner").await;
    drop(store);
    {
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch("ALTER TABLE private_state DROP COLUMN dream_cursor; ALTER TABLE jobs DROP COLUMN extraction_done; ALTER TABLE jobs DROP COLUMN dream_through_seq; DROP INDEX public_dream; PRAGMA user_version=7;").unwrap();
    }
    let store = Store::open(&path).await.unwrap();
    assert_eq!(
        store.jobs(scope("planner")).await.unwrap()["dream_cursor"],
        0
    );
    assert_eq!(
        store.private(scope("planner")).await.unwrap().entries[0]
            .usage
            .access_count,
        3
    );
    drop(store);
    let reopened = Store::open(&path).await.unwrap();
    assert_eq!(
        reopened.jobs(scope("planner")).await.unwrap()["dream_cursor"],
        0
    );
    let db = rusqlite::Connection::open(path).unwrap();
    assert_eq!(
        db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        9
    );
}

#[tokio::test]
async fn failed_page_retries_after_restart_without_losing_committed_progress() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("resume.sqlite");
    let store = Store::open(&path).await.unwrap();
    seed(&store, "planner").await;
    for i in 0..66 {
        append(
            &store,
            &scope(DEFAULT_PUBLIC_AGENT),
            &format!("public-{i}"),
            0,
            Role::User,
            "需要查找自行车购买凭证",
        )
        .await;
    }
    append(
        &store,
        &scope("planner"),
        "trigger",
        0,
        Role::User,
        "继续查找自行车资料",
    )
    .await;
    let model = Arc::new(Inspect {
        no_selection: true,
        ..Default::default()
    });
    let w = worker(store.clone(), model.clone());
    let first = claim_private(&store, "planner").await;
    let first_end = first.dream.end_seq;
    let head = first.dream.through_seq;
    let update = w.process(&first).await.unwrap();
    store.finish_job(first, update).await.unwrap();
    let failed = claim_private(&store, "planner").await;
    assert!(failed.dream.extraction_done);
    assert_eq!(failed.dream.messages.len(), 2);
    *model.fail.lock().unwrap() = true;
    assert!(w.process(&failed).await.is_err());
    store
        .fail_job(failed.job, "invalid_model_output")
        .await
        .unwrap();
    assert_eq!(
        store.jobs(scope("planner")).await.unwrap()["dream_cursor"],
        first_end
    );
    drop(w);
    drop(store);
    // Move only the retry scheduler clock forward in this fixture.
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute(
        "UPDATE jobs SET next_at_ms=0 WHERE last_error='invalid_model_output'",
        [],
    )
    .unwrap();
    drop(db);
    let store = Store::open(&path).await.unwrap();
    let retry = claim_private(&store, "planner").await;
    assert!(retry.dream.extraction_done);
    assert_eq!(retry.dream.after_seq, first_end);
    assert_eq!(retry.dream.through_seq, head);
    assert_eq!(retry.job.attempts, 2);
    *model.fail.lock().unwrap() = false;
    let update = worker(store.clone(), model.clone())
        .process(&retry)
        .await
        .unwrap();
    store.finish_job(retry, update).await.unwrap();
    assert_eq!(model.extracts.load(Ordering::SeqCst), 1);
    assert_eq!(
        store.jobs(scope("planner")).await.unwrap()["dream_cursor"],
        head
    );
}

#[tokio::test]
async fn foreground_promotion_rejects_stale_dream_without_advancing_cursor() {
    let store = Store::open(":memory:").await.unwrap();
    seed(&store, "planner").await;
    append(
        &store,
        &scope(DEFAULT_PUBLIC_AGENT),
        "public",
        0,
        Role::User,
        "需要自行车购买凭证",
    )
    .await;
    append(
        &store,
        &scope("planner"),
        "trigger",
        0,
        Role::User,
        "继续查找自行车资料",
    )
    .await;
    let snapshot = claim_private(&store, "planner").await;
    let update = worker(store.clone(), Arc::new(Inspect::default()))
        .process(&snapshot)
        .await
        .unwrap();
    store
        .touch(scope("planner"), vec!["receipt".into()])
        .await
        .unwrap();
    assert!(matches!(
        store.finish_job(snapshot, update).await,
        Err(Error::Conflict("revision_conflict"))
    ));
    assert_eq!(
        store.jobs(scope("planner")).await.unwrap()["dream_cursor"],
        0
    );
    let current = store.private(scope("planner")).await.unwrap();
    assert_eq!(current.entries[0].usage.access_count, 4);
    assert_eq!(current.entries[0].usage.context_hits, 0);
}

#[tokio::test]
async fn deleting_public_thread_revokes_its_inflight_dialogue_page() {
    let store = Store::open(":memory:").await.unwrap();
    seed(&store, "planner").await;
    let mut public = scope(DEFAULT_PUBLIC_AGENT);
    public.thread_id = "delete-public".into();
    append(
        &store,
        &public,
        "public",
        0,
        Role::User,
        "需要自行车购买凭证",
    )
    .await;
    append(
        &store,
        &scope("planner"),
        "trigger",
        0,
        Role::User,
        "继续查找自行车资料",
    )
    .await;
    let snapshot = claim_private(&store, "planner").await;
    let update = worker(store.clone(), Arc::new(Inspect::default()))
        .process(&snapshot)
        .await
        .unwrap();
    store.delete_thread(public).await.unwrap();
    assert!(store.finish_job(snapshot, update).await.is_err());
    let current = store.private(scope("planner")).await.unwrap();
    assert_eq!(current.entries[0].usage.access_count, 3);
    assert_eq!(
        store.jobs(scope("planner")).await.unwrap()["dream_cursor"],
        0
    );
    assert!(claim_private(&store, "planner")
        .await
        .dream
        .messages
        .is_empty());
}
