use agent_session_service::{
    contract::*,
    error::{Error, Result},
    lifecycle::{Maintenance, MaintenanceConfig},
    memory,
    memory_stages::dream,
    model::Model,
    shared::Policy,
    store::Store,
};
use async_trait::async_trait;
use serde_json::{json, Value};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

fn scope(agent: &str) -> Scope {
    Scope {
        owner_id: "owner".into(),
        home_id: "home".into(),
        thread_id: "thread".into(),
        agent_id: agent.into(),
    }
}
fn item(id: &str, text: &str, count: u64, last: i64) -> MemoryEntry {
    MemoryEntry {
        id: id.into(),
        text: text.into(),
        kind: MemoryKind::Memory,
        created_at_ms: 1,
        updated_at_ms: 2,
        last_accessed_at_ms: last,
        source_thread_id: "old".into(),
        source_turn_id: "old".into(),
        user_asserted: true,
        evidence: text.into(),
        usage: MemoryUsage {
            access_count: count,
            ..Default::default()
        },
    }
}
fn state(text: &str) -> JobSnapshot {
    JobSnapshot {
        job: Job {
            id: 1,
            scope: scope("planner"),
            turn_id: "turn".into(),
            kind: "memory".into(),
            generation: 0,
            attempts: 1,
            message_seq: 1,
        },
        turn: Turn {
            turn_id: "turn".into(),
            completed_at_ms: now_ms(),
            messages: vec![Message {
                seq: 1,
                created_at_ms: now_ms(),
                memory_extracted: false,
                input: MessageInput {
                    message_id: "user".into(),
                    turn_id: "turn".into(),
                    ordinal: 0,
                    role: Role::User,
                    content: text.into(),
                    final_message: false,
                },
            }],
        },
        recent_turns: vec![],
        summary: Summary::default(),
        shared: vec![],
        private: MemorySnapshot::default(),
        dream: DreamDialoguePage::default(),
    }
}
struct Stub {
    calls: Mutex<Vec<(String, Value)>>,
    reply: Value,
    fail_dream: bool,
}
#[async_trait]
impl Model for Stub {
    async fn complete(&self, task: &str, input: Value, _: Duration) -> Result<Value> {
        self.calls.lock().unwrap().push((task.into(), input));
        if task == "dream_consolidate" {
            if self.fail_dream {
                Err(Error::Model)
            } else {
                Ok(json!({"merges":[],"deletes":[]}))
            }
        } else if task == "extract_private_memory" {
            Ok(self.reply.clone())
        } else {
            panic!("unexpected task {task}")
        }
    }
}
fn worker(store: Store, model: Arc<Stub>) -> Maintenance {
    Maintenance {
        store,
        model,
        policy: Arc::new(Policy::defaults().unwrap()),
        config: MaintenanceConfig::default(),
        wake: Arc::new(tokio::sync::Notify::new()),
    }
}
async fn append(store: &Store, s: &Scope, turn: &str, role: Role, text: &str) -> i64 {
    store
        .append(
            s.clone(),
            MessageInput {
                message_id: format!("{turn}-{role:?}"),
                turn_id: turn.into(),
                ordinal: if role == Role::User { 0 } else { 1 },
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
async fn seed(store: &Store, s: &Scope, entries: Vec<MemoryEntry>) {
    append(store, s, "seed", Role::User, "初始化记忆").await;
    let job = store.claim_job_kind("memory").await.unwrap().unwrap();
    store
        .finish_job(
            job,
            MaintenanceUpdate {
                private: Some(MemorySnapshot {
                    entries,
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
}
#[tokio::test]
async fn extract_sees_all_two_hundred_and_needs_only_one_model_call() {
    let mut s = state("我现在住在宁波，不再住在杭州");
    s.private.entries = (0..200)
        .map(|i| item(&format!("id{i}"), &format!("第{i}份档案放在柜子里"), 1, 1))
        .collect();
    s.private.entries[199].text = "我住在杭州".into();
    let model = Arc::new(Stub {
        calls: Mutex::new(vec![]),
        reply: json!({"private":[{"operation":"upsert","target_ids":["c199"],"text":"用户现在住在宁波","evidence":"我现在住在宁波，不再住在杭州"}]}),
        fail_dream: false,
    });
    let w = worker(Store::open(":memory:").await.unwrap(), model.clone());
    let update = w.process(&s).await.unwrap();
    assert!(update.memory_extracted);
    let entries = update.private.unwrap().entries;
    assert_eq!(entries.len(), 200);
    assert_eq!(
        entries.iter().find(|m| m.id == "id199").unwrap().text,
        "用户现在住在宁波"
    );
    let calls = model.calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, "extract_private_memory");
    assert_eq!(calls[0].1["memory"].as_array().unwrap().len(), 200);
}
#[test]
fn extract_rejects_foreign_ids_and_bad_evidence_without_partial_writes() {
    let s = state("周末有固定的读书会");
    for change in [
        json!({"operation":"upsert","target_ids":["foreign"],"text":"读书会每周末举行","evidence":"周末有固定的读书会"}),
        json!({"operation":"upsert","target_ids":[],"text":"读书会每周末举行","evidence":"不存在的证据"}),
    ] {
        assert!(agent_session_service::lifecycle::admit_extraction(
            &s,
            json!({"private":[change]}),
            &Policy::defaults().unwrap()
        )
        .is_err());
        assert!(s.private.entries.is_empty());
    }
}
#[test]
fn dream_merge_inherits_one_highest_score_source_not_independent_maxima() {
    let now = 100 * 86_400_000;
    let mut s = state("继续讨论晨练");
    s.job.kind = "dream".into();
    // High count but old loses to lower count used recently.
    s.private.entries = vec![
        item("old", "用户晨练通常慢跑", 100, now - 80 * 86_400_000),
        item("hot", "用户晨练慢跑五公里", 4, now - 86_400_000),
    ];
    s.private.entries[0].usage.last_recalled_at_ms = Some(now - 80 * 86_400_000);
    s.private.entries[1].usage.last_recalled_at_ms = Some(now - 86_400_000);
    let expected = s.private.entries[1].clone();
    let result = dream::apply(
        &s,
        json!({"merges":[{"source_ids":["c0","c1"],"text":"用户晨练慢跑五公里"}],"deletes":[]}),
        now,
    )
    .unwrap();
    assert_eq!(result.entries.len(), 1);
    assert_eq!(result.entries[0].usage, expected.usage);
    assert_eq!(
        result.entries[0].last_accessed_at_ms,
        expected.last_accessed_at_ms
    );
    assert_eq!(
        memory::score(&result.entries[0], now),
        memory::score(&expected, now)
    );
}
#[test]
fn dream_is_atomic_and_cannot_delete_without_existing_support() {
    let mut s = state("讨论计划");
    s.private.entries = vec![
        item("one", "下周周六参加读书会", 1, 1),
        item("two", "下周周日参加读书会", 1, 1),
    ];
    for plan in [
        json!({"merges":[],"deletes":[{"id":"c0","evidence_seqs":[],"replacement_id":null}]}),
        json!({"merges":[],"deletes":[{"id":"c0","evidence_seqs":[999],"replacement_id":null}]}),
        json!({"merges":[{"source_ids":["c0","c1"],"text":"下周读书会"}],"deletes":[{"id":"c0","evidence_seqs":[],"replacement_id":"c1"}]}),
    ] {
        assert!(dream::apply(&s, plan, now_ms()).is_err());
        assert_eq!(s.private.entries.len(), 2);
    }
    let result = dream::apply(
        &s,
        json!({"merges":[],"deletes":[{"id":"c0","evidence_seqs":[],"replacement_id":"c1"}]}),
        now_ms(),
    )
    .unwrap();
    assert_eq!(result.entries[0].id, "two");
}
#[tokio::test]
async fn extract_commit_survives_independent_dream_failure_and_marker_prevents_reextract() {
    let store = Store::open(":memory:").await.unwrap();
    let s = scope("planner");
    let text = "我每周五都参加羽毛球训练";
    let model = Arc::new(Stub {
        calls: Mutex::new(vec![]),
        reply: json!({"private":[{"operation":"upsert","target_ids":[],"text":"用户每周五参加羽毛球训练","evidence":text}]}),
        fail_dream: true,
    });
    let w = worker(store.clone(), model.clone());
    append(&store, &s, "t", Role::User, text).await;
    append(&store, &s, "t", Role::Assistant, "好的").await;
    let extract = store.claim_job_kind("memory").await.unwrap().unwrap();
    let update = w.process(&extract).await.unwrap();
    store.finish_job(extract, update).await.unwrap();
    let final_job = store.claim_job_kind("memory").await.unwrap().unwrap();
    assert!(final_job.turn.messages[0].memory_extracted);
    let update = w.process(&final_job).await.unwrap();
    store.finish_job(final_job, update).await.unwrap();
    let dream = store.claim_job_kind("memory").await.unwrap().unwrap();
    assert_eq!(dream.job.kind, "dream");
    assert!(w.process(&dream).await.is_err());
    store
        .fail_job(dream.job, "maintenance_failed")
        .await
        .unwrap();
    assert_eq!(store.private(s).await.unwrap().entries.len(), 1);
    assert_eq!(
        model
            .calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(t, _)| t == "extract_private_memory")
            .count(),
        1
    );
}
#[tokio::test]
async fn cursor_reads_only_public_and_own_private_dialogue_and_persists_pages() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    let store = Store::open(&path).await.unwrap();
    let s = scope("planner");
    seed(&store, &s, vec![item("fact", "用户每周参加读书会", 1, 1)]).await;
    // Raw messages are independently scoped by owner, home and agent.
    for (agent, owner, home) in [
        (MASTER_AGENT, "owner", "home"),
        ("other", "owner", "home"),
        ("planner", "foreign", "home"),
        ("planner", "owner", "foreign"),
    ] {
        let mut other = scope(agent);
        other.owner_id = owner.into();
        other.home_id = home.into();
        append(&store, &other, "context", Role::User, "跨域资料").await;
    }
    for n in 0..60 {
        append(&store, &s, &format!("t{n}"), Role::User, "这是用户背景信息").await;
        append(
            &store,
            &s,
            &format!("t{n}"),
            Role::Assistant,
            "已经记录背景信息",
        )
        .await;
    }
    // Drain extraction events; no model is needed to validate storage cursors.
    let mut pages = Vec::new();
    let mut last = 0;
    while let Some(job) = store.claim_job_kind("memory").await.unwrap() {
        let mut update = MaintenanceUpdate::default();
        if job.job.kind == "dream" {
            assert_eq!(job.dream.after_seq, last);
            assert!(job
                .dream
                .messages
                .iter()
                .all(|m| m.content != "跨域资料" || m.seq == 2));
            assert!(job.dream.messages.len() <= 64);
            last = job.dream.end_seq;
            pages.extend(job.dream.messages.iter().map(|m| m.seq));
            update.dream_cursor = Some(last);
        }
        store.finish_job(job, update).await.unwrap();
    }
    assert!(pages.len() > 64);
    let unique = pages.iter().collect::<std::collections::BTreeSet<_>>();
    assert_eq!(unique.len(), pages.len());
    drop(store);
    let store = Store::open(&path).await.unwrap();
    append(&store, &s, "later", Role::User, "新背景").await;
    append(&store, &s, "later", Role::Assistant, "收到").await;
    while let Some(job) = store.claim_job_kind("memory").await.unwrap() {
        let mut update = MaintenanceUpdate::default();
        if job.job.kind == "dream" {
            assert_eq!(job.dream.after_seq, last);
            assert_eq!(job.dream.messages.len(), 2);
            update.dream_cursor = Some(job.dream.end_seq);
        }
        store.finish_job(job, update).await.unwrap();
    }
}
#[tokio::test]
async fn recall_during_dream_rejects_stale_statistics_and_leaves_cursor_for_retry() {
    let store = Store::open(":memory:").await.unwrap();
    let s = scope("planner");
    seed(&store, &s, vec![item("fact", "每周羽毛球", 1, 1)]).await;
    append(&store, &s, "turn", Role::User, "讨论羽毛球").await;
    append(&store, &s, "turn", Role::Assistant, "好").await;
    for _ in 0..2 {
        let job = store.claim_job_kind("memory").await.unwrap().unwrap();
        store
            .finish_job(job, MaintenanceUpdate::default())
            .await
            .unwrap();
    }
    let job = store.claim_job_kind("memory").await.unwrap().unwrap();
    assert_eq!(job.job.kind, "dream");
    store.touch(s.clone(), vec!["fact".into()]).await.unwrap();
    assert!(store
        .finish_job(
            job.clone(),
            MaintenanceUpdate {
                private: Some(job.private.clone()),
                dream_cursor: Some(job.dream.end_seq),
                ..Default::default()
            }
        )
        .await
        .is_err());
    assert_eq!(
        store.private(s).await.unwrap().entries[0]
            .usage
            .access_count,
        2
    );
}
#[tokio::test]
async fn migration_v9_preserves_text_and_usage_and_removes_superseded_rows() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    let old = include_str!("legacy_v1/schema_v9.sql");
    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.execute_batch(old).unwrap();
    conn.execute_batch("INSERT INTO owner_state(owner_id,home_id) VALUES('owner','home'); INSERT INTO private_state(owner_id,home_id,agent_id) VALUES('owner','home','planner');
 INSERT INTO private_memories(owner_id,home_id,agent_id,id,text,tier,created_at_ms,updated_at_ms,last_accessed_at_ms,source_thread_id,source_turn_id,usage_json) VALUES('owner','home','planner','a','原有稳定事实','profile',1,2,3,'deleted-thread','t','{\"access_count\":7,\"recall_count\":6,\"cold_since_ms\":null,\"last_context_hit_at_ms\":2,\"context_hits\":3,\"last_promoted_at_ms\":3,\"promotion_count\":2,\"demotion_count\":1}');
 INSERT INTO private_memories(owner_id,home_id,agent_id,id,text,tier,created_at_ms,updated_at_ms,last_accessed_at_ms,source_thread_id,source_turn_id,superseded_by) VALUES('owner','home','planner','b','被替代事实','outdated',1,2,3,'t','t','a');").unwrap();
    drop(conn);
    let store = Store::open(&path).await.unwrap();
    let state = store.private(scope("planner")).await.unwrap();
    assert_eq!(state.entries.len(), 1);
    assert_eq!(state.entries[0].text, "原有稳定事实");
    assert_eq!(state.entries[0].usage.access_count, 7);
    drop(store);
    let conn = rusqlite::Connection::open(path).unwrap();
    assert_eq!(
        conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        10
    );
    assert_eq!(
        conn.query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| r
            .get::<_, i64>(
            0
        ))
        .unwrap(),
        0
    );
}

#[test]
fn unrequested_deletion_is_a_noop_not_a_poisoned_job() {
    let mut s = state("这次先不讨论我的旅行安排");
    s.private.entries = vec![item("trip", "用户下月去旅行", 2, now_ms())];
    let result=agent_session_service::lifecycle::admit_extraction(&s,json!({"private":[{"operation":"delete","target_ids":["trip"],"text":"","evidence":"这次先不讨论我的旅行安排"}]}),&Policy::defaults().unwrap()).unwrap();
    assert!(result.private.is_none());
    assert!(!result.memory_extracted);
}

#[test]
fn dream_cannot_delete_a_fresh_update_or_unrelated_fact_using_valid_dialogue_ids() {
    let mut s = state("更正，我已搬到镇江，不再住扬州");
    let mut current = item("home", "用户现已搬到镇江，不再住扬州", 1, now_ms());
    current.source_thread_id = "thread".into();
    current.source_turn_id = "turn".into();
    s.private.entries = vec![current, item("allergy", "用户对开心果过敏", 1, 1)];
    s.dream.messages = vec![
        DreamDialogueMessage {
            seq: 1,
            thread_id: "thread".into(),
            turn_id: "turn".into(),
            role: Role::User,
            content: "更正，我已搬到镇江，不再住扬州".into(),
        },
        DreamDialogueMessage {
            seq: 3,
            thread_id: "thread".into(),
            turn_id: "later".into(),
            role: Role::User,
            content: "忘记相机保修卡的位置".into(),
        },
    ];
    let result=dream::apply(&s,json!({"merges":[],"deletes":[{"id":"c0","evidence_seqs":[1],"replacement_id":null},{"id":"c1","evidence_seqs":[3],"replacement_id":null}]}),now_ms()).unwrap();
    let mut expected = s.private.entries;
    expected.sort_by(|a, b| a.id.cmp(&b.id));
    assert_eq!(result.entries, expected);
}

#[tokio::test]
async fn coalesced_dream_survives_deletion_of_the_older_source_thread() {
    let store = Store::open(":memory:").await.unwrap();
    let mut old = scope("planner");
    old.thread_id = "old-thread".into();
    let mut new = old.clone();
    new.thread_id = "new-thread".into();
    for (s, turn) in [(&old, "a"), (&new, "b")] {
        append(&store, s, turn, Role::User, "讨论已有计划").await;
        append(&store, s, turn, Role::Assistant, "好的").await;
        for _ in 0..2 {
            let job = store.claim_job_kind("memory").await.unwrap().unwrap();
            assert_eq!(job.job.kind, "memory");
            store
                .finish_job(job, MaintenanceUpdate::default())
                .await
                .unwrap();
        }
    }
    store.delete_thread(old).await.unwrap();
    let job = store.claim_job_kind("memory").await.unwrap().unwrap();
    assert_eq!(job.job.kind, "dream");
    assert_eq!(job.job.scope.thread_id, new.thread_id);
    assert_eq!(job.dream.messages.len(), 2);
}

#[test]
fn merging_legacy_never_recalled_row_preserves_effective_score_baseline() {
    let now = 100 * 86_400_000;
    let mut s = state("继续讨论通勤");
    let older = item("a", "用户骑车通勤", 1, 1);
    let mut recent = item("b", "用户骑车通勤每周三次", 2, 0);
    recent.created_at_ms = now;
    recent.updated_at_ms = now;
    s.private.entries = vec![older, recent.clone()];
    let result = dream::apply(
        &s,
        json!({"merges":[{"source_ids":["c0","c1"],"text":"用户每周骑车通勤三次"}],"deletes":[]}),
        now,
    )
    .unwrap();
    assert_eq!(
        memory::score(&result.entries[0], now),
        memory::score(&recent, now)
    );
    assert_eq!(result.entries[0].last_accessed_at_ms, 0);
}
