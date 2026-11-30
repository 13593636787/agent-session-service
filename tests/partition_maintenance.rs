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
        tier: MemoryTier::Active,
        created_at_ms: 1,
        updated_at_ms: 1,
        last_accessed_at_ms: 1,
        source_thread_id: s.thread_id.clone(),
        source_turn_id: "t".into(),
        user_asserted: true,
        evidence: "独立事实".into(),
        superseded_by: None,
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
async fn dead_queue_does_not_block_normal_work_and_failure_notifies_once() {
    let store = Store::open(":memory:").await.unwrap();
    let s = scope("owner", "uclaw", "A");
    let id = exhaust(&store, &s).await;
    user(&store, &s, "good").await;
    let normal = store.claim_job().await.unwrap().unwrap();
    assert_eq!(normal.job.turn_id, "good");
    store
        .finish_job(normal, MaintenanceUpdate::default())
        .await
        .unwrap();
    let recovery = store.claim_job().await.unwrap().unwrap();
    assert_eq!(recovery.job.id, id);
    store
        .fail_job(recovery.job, "invalid_model_output")
        .await
        .unwrap();
    assert!(store.claim_job().await.unwrap().is_none());
    let notifications = store.maintenance_notifications(s.clone()).await.unwrap();
    assert_eq!(notifications["notifications"].as_array().unwrap().len(), 1);
    assert_eq!(notifications["notifications"][0]["status"], "review");
    assert_eq!(
        store
            .maintenance_notifications(scope("other", "uclaw", "A"))
            .await
            .unwrap()["notifications"],
        serde_json::json!([])
    );
    assert!(store
        .retry_job(s.clone(), "memory".into(), "bad".into())
        .await
        .is_err());
    store
        .resolve_dead_job(
            s.clone(),
            agent_session_service::store::ReviewDecision {
                job_id: id,
                action: agent_session_service::store::ReviewAction::Discard,
                note: "operator reviewed no durable fact".into(),
                expected_revision: None,
                private_texts: vec![],
                replace_ids: vec![],
                shared: vec![],
            },
        )
        .await
        .unwrap();
    assert_eq!(
        store.maintenance_notifications(s).await.unwrap()["notifications"],
        serde_json::json!([])
    );
    assert!(store.claim_job().await.unwrap().is_none());
}
#[tokio::test]
async fn dead_replay_cannot_overwrite_newer_state_and_manual_review_is_revision_checked() {
    let store = Store::open(":memory:").await.unwrap();
    let s = scope("owner", "uclaw", "A");
    let id = exhaust(&store, &s).await;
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
    let recovery = store.claim_job().await.unwrap().unwrap();
    assert!(store
        .finish_job(
            recovery.clone(),
            MaintenanceUpdate {
                private: Some(MemorySnapshot {
                    entries: vec![memory(&s, "stale")],
                    ..recovery.private.clone()
                }),
                ..Default::default()
            }
        )
        .await
        .is_err());
    store
        .fail_job(recovery.job, "maintenance_failed")
        .await
        .unwrap();
    let decision = |revision| agent_session_service::store::ReviewDecision {
        job_id: id,
        action: agent_session_service::store::ReviewAction::Manual,
        note: "operator checked original dialogue".into(),
        expected_revision: Some(revision),
        private_texts: vec!["旅行凭证保存在文件柜中".into()],
        replace_ids: vec![],
        shared: vec![],
    };
    assert!(store
        .resolve_dead_job(s.clone(), decision(0))
        .await
        .is_err());
    let state = store.private(s.clone()).await.unwrap();
    assert_eq!(state.entries[0].id, "new-fact");
    store
        .resolve_dead_job(s.clone(), decision(state.revision))
        .await
        .unwrap();
    let state = store.private(s.clone()).await.unwrap();
    assert_eq!(state.entries.len(), 2);
    assert!(state.entries.iter().all(|m| m.tier == MemoryTier::Active));
    assert_eq!(
        store.inspect_dead_job(s, id).await.unwrap()["status"],
        "resolved"
    );
}
#[tokio::test]
async fn deleted_public_thread_keeps_categories_and_other_owners() {
    let store = Store::open(":memory:").await.unwrap();
    let s = scope("owner", MASTER_AGENT, "A");
    user(&store, &s, "one").await;
    let job = store.claim_job().await.unwrap().unwrap();
    store
        .finish_job(
            job,
            MaintenanceUpdate {
                shared: vec![SharedUpdate {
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
        .shared(scope("owner", MASTER_AGENT, "B"))
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(before).unwrap(),
        serde_json::to_value(after).unwrap()
    );
    assert!(store
        .shared(scope("other", MASTER_AGENT, "B"))
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn dead_notification_survives_restart_and_another_thread_deletion() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db.sqlite");
    let store = Store::open(&path).await.unwrap();
    let s = scope("owner", "uclaw", "A");
    let id = exhaust(&store, &s).await;
    let recovery = store.claim_job().await.unwrap().unwrap();
    store
        .fail_job(recovery.job, "maintenance_failed")
        .await
        .unwrap();
    store
        .delete_thread(scope("owner", MASTER_AGENT, "unrelated"))
        .await
        .unwrap();
    drop(store);
    let store = Store::open(&path).await.unwrap();
    assert!(store.claim_job().await.unwrap().is_none());
    assert_eq!(
        store.maintenance_notifications(s.clone()).await.unwrap()["notifications"][0]["job_id"],
        id
    );
    store
        .resolve_dead_job(
            s.clone(),
            agent_session_service::store::ReviewDecision {
                job_id: id,
                action: agent_session_service::store::ReviewAction::Retry,
                note: "operator requested retry after model repair".into(),
                expected_revision: None,
                private_texts: vec![],
                replace_ids: vec![],
                shared: vec![],
            },
        )
        .await
        .unwrap();
    let retried = store.claim_job().await.unwrap().unwrap();
    assert_eq!(retried.job.id, id);
    store
        .fail_job(retried.job, "maintenance_failed")
        .await
        .unwrap();
    let notifications = store.maintenance_notifications(s).await.unwrap();
    assert_eq!(notifications["notifications"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn partition_capacity_does_not_use_up_other_agents_reserved_admission() {
    let store = Store::open(":memory:").await.unwrap();
    let a = scope("owner", "uclaw", "A");
    for n in 0..128 {
        user(&store, &a, &format!("a{n}")).await;
    }
    let result = store
        .append(
            a,
            MessageInput {
                message_id: "overflow".into(),
                turn_id: "overflow".into(),
                ordinal: 0,
                role: Role::User,
                content: "事实".into(),
                final_message: false,
            },
        )
        .await;
    assert!(result.is_err());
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
