use agent_session_service::{contract::*, store::Store};

fn scope(owner: &str, agent: &str, thread: &str) -> Scope {
    Scope {
        owner_id: owner.into(),
        home_id: "home".into(),
        agent_id: agent.into(),
        thread_id: thread.into(),
    }
}
async fn user(store: &Store, s: &Scope, turn: &str) {
    store
        .append(
            s.clone(),
            MessageInput {
                message_id: format!("{turn}-user"),
                turn_id: turn.into(),
                ordinal: 0,
                role: Role::User,
                content: "请记住，旅行凭证保存在文件柜中。".into(),
                lang: "zh-Hans".into(),
                final_message: false,
            },
        )
        .await
        .unwrap();
}
fn memory(s: &Scope, id: &str) -> MemoryEntry {
    MemoryEntry {
        id: id.into(),
        text: format!("独立事实{id}"),
        kind: MemoryKind::Memory,
        created_at_ms: 1,
        create_time: "1970/01/01".into(),
        validity_date: String::new(),
        updated_at_ms: 1,
        last_accessed_at_ms: 1,
        source_thread_id: s.thread_id.clone(),
        source_turn_id: "t".into(),
        user_asserted: true,
        evidence: "独立事实".into(),
        recall_triggers: vec![],
        usage: MemoryUsage::default(),
    }
}
#[tokio::test]
async fn deleting_thread_preserves_all_cross_thread_memories_and_usage() {
    let store = Store::open(":memory:").await.unwrap();
    let a = scope("owner", "uclaw", "A");
    user(&store, &a, "a").await;
    let job = store.claim_job().await.unwrap().unwrap();
    let mut snapshot = job.private.clone();
    snapshot.entries = vec![
        memory(&a, "from-A"),
        memory(&scope("owner", "uclaw", "B"), "from-B"),
    ];
    store
        .finish_job(
            job,
            MaintenanceUpdate {
                private: Some(snapshot),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    store.touch(a.clone(), vec!["from-A".into()]).await.unwrap();
    let before = store.private(a.clone()).await.unwrap();
    store.delete_thread(a.clone()).await.unwrap();
    let after = store.private(a).await.unwrap();
    assert_eq!(
        before.entries, after.entries,
        "thread deletion is not memory deletion"
    );
    assert_eq!(before.revision, after.revision);
}
#[tokio::test]
async fn queue_round_robin_prevents_old_partition_backlog_starvation() {
    let store = Store::open(":memory:").await.unwrap();
    let a = scope("A", "uclaw", "one");
    let b = scope("B", "uclaw", "two");
    for n in 0..5 {
        user(&store, &a, &format!("a{n}")).await;
    }
    user(&store, &b, "b").await;
    let first = store.claim_job().await.unwrap().unwrap();
    assert_eq!(first.job.scope.owner_id, "A");
    store
        .finish_job(first, MaintenanceUpdate::default())
        .await
        .unwrap();
    let next = store.claim_job().await.unwrap().unwrap();
    assert_eq!(next.job.scope.owner_id, "B");
}
#[tokio::test]
async fn queues_serialize_same_agent_across_threads_but_allow_other_agents() {
    let store = Store::open(":memory:").await.unwrap();
    user(&store, &scope("A", "uclaw", "one"), "one").await;
    user(&store, &scope("A", "uclaw", "two"), "two").await;
    user(&store, &scope("A", "ha", "three"), "three").await;
    let a = store.claim_job().await.unwrap().unwrap();
    let b = store.claim_job().await.unwrap().unwrap();
    assert_ne!(a.job.scope.agent_id, b.job.scope.agent_id);
    assert!(store.claim_job().await.unwrap().is_none());
}

async fn exhaust(store: &Store, s: &Scope) -> i64 {
    user(store, s, "bad").await;
    let mut id = 0;
    for attempt in 1..=3 {
        let job = store.claim_job().await.unwrap().unwrap();
        id = job.job.id;
        assert_eq!(job.job.attempts, attempt);
        store
            .fail_job(job.job, "invalid_model_output")
            .await
            .unwrap();
        if attempt < 3 {
            tokio::time::sleep(std::time::Duration::from_millis(
                1000 * u64::from(attempt) + 30,
            ))
            .await;
        }
    }
    id
}
#[tokio::test]
async fn exhausted_job_is_skipped_without_dead_queue_or_blocking_normal_work() {
    let store = Store::open(":memory:").await.unwrap();
    let s = scope("owner", "uclaw", "A");
    let _id = exhaust(&store, &s).await;
    // Exhausted job is skipped immediately after 3 failures: no dead queue, no notifications.
    assert!(store.claim_job().await.unwrap().is_none());
    let jobs = store.jobs(s.clone()).await.unwrap();
    assert_eq!(jobs["counts"]["canceled"], 1);
    assert!(jobs["counts"].get("dead").is_none());
    assert_eq!(
        store.maintenance_notifications(s.clone()).await.unwrap()["notifications"],
        serde_json::json!([])
    );
    assert!(store
        .retry_job(s.clone(), "memory".into(), "bad".into())
        .await
        .is_err());

    user(&store, &s, "good").await;
    let normal = store.claim_job().await.unwrap().unwrap();
    assert_eq!(normal.job.turn_id, "good");
    store
        .finish_job(normal, MaintenanceUpdate::default())
        .await
        .unwrap();
    assert!(store.claim_job().await.unwrap().is_none());
}
#[tokio::test]
async fn skipped_job_never_replays_over_newer_state() {
    let store = Store::open(":memory:").await.unwrap();
    let s = scope("owner", "uclaw", "A");
    let _id = exhaust(&store, &s).await;
    user(&store, &s, "new").await;
    let job = store.claim_job().await.unwrap().unwrap();
    let mut current = job.private.clone();
    current.entries.push(memory(&s, "new-fact"));
    store
        .finish_job(
            job,
            MaintenanceUpdate {
                private: Some(current),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    // Skipped job must never be claimed again to overwrite newer state.
    assert!(store.claim_job().await.unwrap().is_none());
    let state = store.private(s).await.unwrap();
    assert_eq!(state.entries.len(), 1);
    assert_eq!(state.entries[0].id, "new-fact");
}
#[tokio::test]
async fn deleted_public_thread_keeps_categories_and_other_owners() {
    let store = Store::open(":memory:").await.unwrap();
    let s = scope("owner", DEFAULT_PUBLIC_AGENT, "A");
    user(&store, &s, "one").await;
    let job = store.claim_job().await.unwrap().unwrap();
    store
        .finish_job(
            job,
            MaintenanceUpdate {
                shared: vec![SharedUpdate {
                    operation: agent_session_service::shared::Operation::Upsert,
                    id: String::new(),
                    category: "device_aliases".into(),
                    value: serde_json::json!([{"alias":"宝宝房","map":"次卧"}]),
                    expected_revision: 0,
                }],
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let before = store.shared(s.clone()).await.unwrap();
    store.delete_thread(s.clone()).await.unwrap();
    let after = store
        .shared(scope("owner", DEFAULT_PUBLIC_AGENT, "B"))
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(before).unwrap(),
        serde_json::to_value(after).unwrap()
    );
    assert!(store
        .shared(scope("other", DEFAULT_PUBLIC_AGENT, "B"))
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn skipped_job_stays_skipped_across_restart_and_never_consumes_quota() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db.sqlite");
    let store = Store::open(&path).await.unwrap();
    let s = scope("owner", "uclaw", "A");
    let _id = exhaust(&store, &s).await;
    store
        .delete_thread(scope("owner", DEFAULT_PUBLIC_AGENT, "unrelated"))
        .await
        .unwrap();
    drop(store);
    let store = Store::open(&path).await.unwrap();
    assert!(store.claim_job().await.unwrap().is_none());
    assert_eq!(
        store.maintenance_notifications(s.clone()).await.unwrap()["notifications"],
        serde_json::json!([])
    );
    // Skipped job must not occupy the 128 per-partition admission quota.
    for n in 0..128 {
        user(&store, &s, &format!("after-skip-{n}")).await;
    }
}

#[tokio::test]
async fn partition_capacity_evicts_oldest_without_blocking_messages_or_other_agents() {
    let store = Store::open(":memory:").await.unwrap();
    let a = scope("owner", "uclaw", "A");
    for n in 0..128 {
        user(&store, &a, &format!("a{n}")).await;
    }
    // 129th message must succeed by evicting the oldest pending job in partition A.
    store
        .append(
            a.clone(),
            MessageInput {
                message_id: "overflow".into(),
                turn_id: "overflow".into(),
                ordinal: 0,
                role: Role::User,
                content: "事实".into(),
                lang: "zh-Hans".into(),
                final_message: false,
            },
        )
        .await
        .unwrap();
    let a_jobs = store.jobs(a).await.unwrap();
    assert_eq!(a_jobs["counts"]["pending"], 128);
    assert_eq!(a_jobs["counts"]["canceled"], 1);
    user(&store, &scope("owner", "planner", "B"), "available").await;
    let first = store.claim_job().await.unwrap().unwrap();
    let second = store.claim_job().await.unwrap().unwrap();
    assert_ne!(first.job.scope.agent_id, second.job.scope.agent_id);
}

#[tokio::test]
async fn worker_pool_executes_two_partitions_concurrently() {
    use agent_session_service::{
        error::Result,
        lifecycle::{Maintenance, MaintenanceConfig},
        model::Model,
        shared::Policy,
    };
    use async_trait::async_trait;
    use serde_json::{json, Value};
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    struct Busy {
        active: AtomicUsize,
        maximum: AtomicUsize,
    }
    #[async_trait]
    impl Model for Busy {
        async fn complete(&self, task: &str, _: Value, _: std::time::Duration) -> Result<Value> {
            assert_eq!(task, "extract_private_memory");
            let n = self.active.fetch_add(1, Ordering::SeqCst) + 1;
            self.maximum.fetch_max(n, Ordering::SeqCst);
            tokio::time::sleep(std::time::Duration::from_millis(40)).await;
            self.active.fetch_sub(1, Ordering::SeqCst);
            Ok(json!({"private":[]}))
        }
    }
    let store = Store::open(":memory:").await.unwrap();
    let a = scope("owner-a", "uclaw", "one");
    let b = scope("owner-b", "uclaw", "two");
    for n in 0..3 {
        user(&store, &a, &format!("a{n}")).await;
        user(&store, &b, &format!("b{n}")).await;
    }
    let model = Arc::new(Busy {
        active: AtomicUsize::new(0),
        maximum: AtomicUsize::new(0),
    });
    let maintenance = Arc::new(Maintenance {
        store: store.clone(),
        model: model.clone(),
        policy: Arc::new(Policy::defaults().unwrap()),
        config: MaintenanceConfig {
            workers: 2,
            poll_ms: 10,
            ..Default::default()
        },
        wake: Arc::new(tokio::sync::Notify::new()),
    });
    let cancel = tokio_util::sync::CancellationToken::new();
    let one = tokio::spawn(maintenance.clone().run(cancel.clone(), "memory"));
    let two = tokio::spawn(maintenance.run(cancel.clone(), "memory"));
    let done = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let left = store.jobs(a.clone()).await.unwrap();
            let right = store.jobs(b.clone()).await.unwrap();
            if left["counts"]["done"] == 3 && right["counts"]["done"] == 3 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await;
    cancel.cancel();
    one.await.unwrap();
    two.await.unwrap();
    assert!(done.is_ok());
    assert_eq!(model.maximum.load(Ordering::SeqCst), 2);
}
