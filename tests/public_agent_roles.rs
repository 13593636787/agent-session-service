use agent_session_service::{
    contract::{MemoryEntry, MemoryKind, MemorySnapshot, MessageInput, Role, Scope},
    store::Store,
};
use serde_json::json;

fn scope(agent: &str, thread: &str) -> Scope {
    Scope {
        owner_id: "owner".into(),
        home_id: "home".into(),
        thread_id: thread.into(),
        agent_id: agent.into(),
    }
}

fn message(turn: &str, ordinal: u32, role: Role, content: &str) -> MessageInput {
    MessageInput {
        message_id: format!("{turn}-{ordinal}"),
        turn_id: turn.into(),
        role,
        content: content.into(),
        lang: "zh-Hans".into(),
    }
}

async fn complete(store: &Store, scope: Scope, turn: &str, user: &str) {
    store
        .append(scope.clone(), message(turn, 0, Role::User, user))
        .await
        .unwrap();
    store
        .append(scope.clone(), message(turn, 1, Role::Assistant, "好的"))
        .await
        .unwrap();
}

#[tokio::test]
async fn configured_public_writer_isolated_from_master_and_reusable_for_new_agents() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open_with_public_agent(directory.path().join("roles.sqlite"), "ha_agent")
        .await
        .unwrap();
    complete(
        &store,
        scope("ha_agent", "public-thread"),
        "ha-turn",
        "HA 公共原话",
    )
    .await;
    complete(
        &store,
        scope("master-agent", "master-thread"),
        "master-turn",
        "Master 私有原话",
    )
    .await;
    complete(
        &store,
        scope("future-agent", "future-thread"),
        "future-turn",
        "未来 Agent 私有原话",
    )
    .await;

    let (_, public_turns) = store
        .public_context(scope("uclaw", "public-thread"))
        .await
        .unwrap();
    let public_text = json!(public_turns);
    assert!(public_text.to_string().contains("HA 公共原话"));
    assert!(!public_text.to_string().contains("Master 私有原话"));
    assert!(!public_text.to_string().contains("未来 Agent 私有原话"));

    let master_private = store
        .recent(scope("master-agent", "master-thread"), false, 10)
        .await
        .unwrap();
    assert_eq!(master_private.len(), 1);
    let future_private = store
        .recent(scope("future-agent", "future-thread"), false, 10)
        .await
        .unwrap();
    assert_eq!(future_private.len(), 1);
}

#[tokio::test]
async fn configured_public_writer_can_commit_shared_memory() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open_with_public_agent(directory.path().join("roles.sqlite"), "ha_agent")
        .await
        .unwrap();
    complete(
        &store,
        scope("ha_agent", "thread"),
        "turn",
        "宝宝房就是次卧",
    )
    .await;
    let job = store.claim_job_kind("memory").await.unwrap().unwrap();
    assert_eq!(job.job.scope.agent_id, "ha_agent");
    assert!(job.private.entries.is_empty());
    store
        .finish_job(
            job,
            agent_session_service::contract::MaintenanceUpdate {
                shared: vec![agent_session_service::contract::SharedUpdate {
                    operation: agent_session_service::shared::Operation::Upsert,
                    category: "device_aliases".into(),
                    id: String::new(),
                    value: json!({"alias":"宝宝房","map":"次卧"}),
                    expected_revision: 0,
                }],
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let shared = store.shared(scope("ha_agent", "thread")).await.unwrap();
    assert_eq!(shared.len(), 1);
    assert_eq!(shared[0].category, "device_aliases");
}

#[tokio::test]
async fn master_agent_is_an_independent_private_memory_partition() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open_with_public_agent(directory.path().join("roles.sqlite"), "ha_agent")
        .await
        .unwrap();
    complete(
        &store,
        scope("master-agent", "thread"),
        "turn",
        "我是 Master Agent",
    )
    .await;
    let job = store.claim_job_kind("memory").await.unwrap().unwrap();
    assert_eq!(job.job.scope.agent_id, "master-agent");
    assert!(job.shared.is_empty());
    let now = agent_session_service::contract::now_ms();
    let entry = MemoryEntry {
        id: "master-memory".into(),
        text: "用户正在使用 Master Agent".into(),
        kind: MemoryKind::Memory,
        created_at_ms: now,
        create_time: "2026/12/03".into(),
        validity_date: String::new(),
        updated_at_ms: now,
        last_accessed_at_ms: now,
        source_thread_id: "thread".into(),
        source_turn_id: "turn".into(),
        user_asserted: true,
        evidence: "我是 Master Agent".into(),
        recall_triggers: vec!["助手身份".into()],
        usage: Default::default(),
        namespace: String::new(),
        memory_key: String::new(),
        row_revision: 1,
        ..Default::default()
    };
    store
        .finish_job(
            job,
            agent_session_service::contract::MaintenanceUpdate {
                private: Some(MemorySnapshot {
                    revision: 0,
                    changes_since_review: 0,
                    entries: vec![entry],
                    ..Default::default()
                }),
                memory_extracted: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let state = store
        .private(scope("master-agent", "thread"))
        .await
        .unwrap();
    assert_eq!(state.entries.len(), 1);
    assert_eq!(state.entries[0].id, "master-memory");
}
