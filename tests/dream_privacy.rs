use agent_session_service::{
    contract::*,
    error::{Error, Result},
    lifecycle::{Maintenance, MaintenanceConfig},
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
use tokio::sync::Notify;

struct InspectStages {
    requests: Mutex<Vec<Value>>,
}

#[async_trait]
impl Model for InspectStages {
    async fn complete(&self, task: &str, input: Value, _budget: Duration) -> Result<Value> {
        match task {
            "profile_stability" => Ok(
                json!({"classifications":input["candidates"].as_array().unwrap().iter().map(|v|json!({"id":v["id"],"subject":"unknown","persistence":"unknown"})).collect::<Vec<_>>()}),
            ),
            "profile_maintain" => Ok(json!({"promote_ids":[],"remove_ids":[],"demote_ids":[]})),
            "extract_private_memory" => {
                assert!(input.get("private").is_none());
                assert!(input["messages"].is_array());
                assert!(!input.to_string().contains("此前已遗忘"));
                Ok(json!({"private": [{
                    "operation": "upsert", "text": "我每周三游泳", "evidence": "我每周三游泳", "target_ids": []
                }]}))
            }
            "cold_conflicts" => Ok(json!({"conflicts":[]})),
            "context_relevance" => {
                self.requests.lock().unwrap().push(input.clone());
                Ok(json!({"ids":["c0"]}))
            }
            _ => Err(Error::Model),
        }
    }
}

fn turn(id: &str, text: &str, seq: i64) -> Turn {
    Turn {
        turn_id: id.into(),
        messages: vec![Message {
            memory_extracted: false,
            seq,
            input: MessageInput {
                message_id: format!("message-{id}"),
                turn_id: id.into(),
                ordinal: 0,
                role: Role::User,
                content: text.into(),
                final_message: false,
            },
            created_at_ms: seq,
        }],
        completed_at_ms: seq + 1,
    }
}

#[tokio::test]
async fn extraction_excludes_history_and_context_review_cannot_recreate_forgotten_facts() {
    let model = Arc::new(InspectStages {
        requests: Mutex::new(Vec::new()),
    });
    let maintenance = Maintenance {
        store: Store::open(":memory:").await.unwrap(),
        model: model.clone(),
        policy: Arc::new(Policy::defaults().unwrap()),
        config: MaintenanceConfig::default(),
        wake: Arc::new(Notify::new()),
    };
    let forgotten_text = "此前已遗忘的古镇计划和预算仅留在原始对话";
    let state = JobSnapshot {
        dream: DreamDialoguePage {
            after_seq: 0,
            end_seq: 9,
            through_seq: 9,
            extraction_done: false,
            messages: vec![DreamDialogueMessage {
                seq: 9,
                thread_id: "public".into(),
                turn_id: "public-turn".into(),
                role: Role::User,
                content: "周三游泳需要准备什么饮料？".into(),
            }],
        },
        job: Job {
            message_seq: 10,
            id: 1,
            scope: Scope {
                owner_id: "owner".into(),
                home_id: "home".into(),
                thread_id: "thread".into(),
                agent_id: "personal_agent".into(),
            },
            turn_id: "current".into(),
            kind: "memory".into(),
            generation: 1,
            attempts: 1,
        },
        turn: turn("current", "我每周三游泳", 10),
        recent_turns: vec![turn("historical", forgotten_text, 1)],
        summary: Summary::default(),
        shared: vec![],
        private: MemorySnapshot {
            changes_since_review: 4,
            entries: vec![MemoryEntry {
                id: "retained".into(),
                text: "我每周三游泳时喝无糖咖啡".into(),
                tier: MemoryTier::Outdated,
                created_at_ms: 2,
                updated_at_ms: 3,
                last_accessed_at_ms: 4,
                source_thread_id: "other-thread".into(),
                source_turn_id: "retained-turn".into(),
                user_asserted: true,
                evidence: "我每周三游泳时喝无糖咖啡".into(),
                superseded_by: None,
                usage: Default::default(),
            }],
            ..Default::default()
        },
    };

    let update = maintenance.process(&state).await.unwrap();
    assert_eq!(update.private.unwrap().entries.len(), 2);
    let requests = model.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert!(request["context"].as_str().unwrap().len() <= 2048);
    let entries = request["candidates"].as_array().unwrap();
    assert!(entries.len() <= 12);
    assert!(entries.iter().all(|m| m["text"] != forgotten_text));
    assert!(entries
        .iter()
        .any(|m| m["text"] == "我每周三游泳时喝无糖咖啡"));
}
