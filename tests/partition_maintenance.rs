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
        namespace: String::new(),
        memory_key: String::new(),
        row_revision: 1,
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
    let mut other_home = scope("A", "ha", "four");
    other_home.home_id = "other-home".into();
    user(&store, &other_home, "four").await;
    let a = store.claim_job().await.unwrap().unwrap();
    let b = store.claim_job().await.unwrap().unwrap();
    assert_ne!(a.job.scope.home_id, b.job.scope.home_id);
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
    assert!(store.claim_job().await.unwrap().is_none());
    let jobs = store.jobs(s.clone()).await.unwrap();
    assert_eq!(jobs["counts"]["canceled"], 1);
    assert!(jobs["counts"].get("dead").is_none());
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
    let same_home_other = store
        .shared(scope("other", DEFAULT_PUBLIC_AGENT, "B"))
        .await
        .unwrap();
    assert_eq!(same_home_other.len(), 1);
    assert_eq!(same_home_other[0].category, "device_aliases");
    let mut other_home = scope("other", DEFAULT_PUBLIC_AGENT, "B");
    other_home.home_id = "other-home".into();
    assert!(store.shared(other_home).await.unwrap().is_empty());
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
            },
        )
        .await
        .unwrap();
    let a_jobs = store.jobs(a).await.unwrap();
    assert_eq!(a_jobs["counts"]["pending"], 128);
    assert_eq!(a_jobs["counts"]["canceled"], 1);
    let mut other = scope("owner", "planner", "B");
    other.home_id = "other-home".into();
    user(&store, &other, "available").await;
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
    let mut b = scope("owner-b", "uclaw", "two");
    b.home_id = "other-home".into();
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

#[tokio::test]
async fn global_queue_overflow_evicts_only_over_quota_tenant_and_protects_quiet_tenant() {
    let store = Store::open(":memory:").await.unwrap();
    let quiet = scope("quiet", "uclaw", "q-thread");
    user(&store, &quiet, "q0").await;

    for agent_idx in 0..8 {
        let count = if agent_idx < 7 { 128 } else { 127 };
        let noisy = scope("noisy", &format!("agent-{agent_idx}"), "n-thread");
        for n in 0..count {
            user(&store, &noisy, &format!("a{agent_idx}-t{n}")).await;
        }
    }

    let noisy_last = scope("noisy", "agent-7", "n-thread");
    user(&store, &noisy_last, "overflow-trigger").await;

    let quiet_jobs = store.jobs(quiet).await.unwrap();
    assert_eq!(quiet_jobs["counts"]["pending"], 1);
    assert!(quiet_jobs["counts"].get("canceled").is_none());

    let mut noisy_pending = 0i64;
    let mut noisy_canceled = 0i64;
    for agent_idx in 0..8 {
        let noisy = scope("noisy", &format!("agent-{agent_idx}"), "n-thread");
        let j = store.jobs(noisy).await.unwrap();
        noisy_pending += j["counts"]["pending"].as_i64().unwrap_or(0);
        noisy_canceled += j["counts"]["canceled"].as_i64().unwrap_or(0);
    }
    assert_eq!(noisy_pending, 1023);
    assert_eq!(noisy_canceled, 1);
}

#[tokio::test]
async fn global_queue_overflow_from_quiet_tenant_evicts_bloated_tenant_not_self() {
    let store = Store::open(":memory:").await.unwrap();
    for agent_idx in 0..8 {
        let noisy = scope("noisy", &format!("agent-{agent_idx}"), "n-thread");
        for n in 0..128 {
            user(&store, &noisy, &format!("a{agent_idx}-t{n}")).await;
        }
    }

    let quiet = scope("quiet", "uclaw", "q-thread");
    user(&store, &quiet, "q0").await;

    let quiet_jobs = store.jobs(quiet).await.unwrap();
    assert_eq!(quiet_jobs["counts"]["pending"], 1);

    let mut noisy_pending = 0i64;
    let mut noisy_canceled = 0i64;
    for agent_idx in 0..8 {
        let noisy = scope("noisy", &format!("agent-{agent_idx}"), "n-thread");
        let j = store.jobs(noisy).await.unwrap();
        noisy_pending += j["counts"]["pending"].as_i64().unwrap_or(0);
        noisy_canceled += j["counts"]["canceled"].as_i64().unwrap_or(0);
    }
    assert_eq!(noisy_pending, 1023);
    assert_eq!(noisy_canceled, 1);
}

#[tokio::test]
async fn global_queue_saturated_by_fair_single_job_tenants_skips_without_stealing() {
    let store = Store::open(":memory:").await.unwrap();
    for tenant_idx in 0..1024 {
        let s = scope(&format!("tenant-{tenant_idx}"), "uclaw", "t");
        user(&store, &s, "t0").await;
    }

    let newcomer = scope("tenant-1024", "uclaw", "t");
    user(&store, &newcomer, "t0").await;
    let newcomer_jobs = store.jobs(newcomer.clone()).await.unwrap();
    assert!(newcomer_jobs["counts"].get("pending").is_none());

    let first = store.jobs(scope("tenant-0", "uclaw", "t")).await.unwrap();
    assert_eq!(first["counts"]["pending"], 1);
    assert!(first["counts"].get("canceled").is_none());
    let last = store.jobs(scope("tenant-1023", "uclaw", "t")).await.unwrap();
    assert_eq!(last["counts"]["pending"], 1);
    assert!(last["counts"].get("canceled").is_none());
}

#[tokio::test]
async fn global_queue_overflow_with_noisy_multi_agent_spread_still_protects_quiet_tenant() {
    let store = Store::open(":memory:").await.unwrap();
    let quiet = scope("quiet", "uclaw", "q-thread");
    for n in 0..24 {
        user(&store, &quiet, &format!("q{n}")).await;
    }

    for agent_idx in 0..100 {
        let noisy = scope("noisy", &format!("agent-{agent_idx}"), "n-thread");
        for n in 0..10 {
            user(&store, &noisy, &format!("a{agent_idx}-t{n}")).await;
        }
    }

    let noisy_extra = scope("noisy", "agent-0", "n-thread");
    user(&store, &noisy_extra, "extra").await;

    let quiet_jobs = store.jobs(quiet).await.unwrap();
    assert_eq!(quiet_jobs["counts"]["pending"], 24);
    assert!(quiet_jobs["counts"].get("canceled").is_none());

    let mut noisy_pending = 0i64;
    let mut noisy_canceled = 0i64;
    for agent_idx in 0..100 {
        let noisy = scope("noisy", &format!("agent-{agent_idx}"), "n-thread");
        let j = store.jobs(noisy).await.unwrap();
        noisy_pending += j["counts"]["pending"].as_i64().unwrap_or(0);
        noisy_canceled += j["counts"]["canceled"].as_i64().unwrap_or(0);
    }
    assert_eq!(noisy_pending, 1000);
    assert_eq!(noisy_canceled, 1);
}
