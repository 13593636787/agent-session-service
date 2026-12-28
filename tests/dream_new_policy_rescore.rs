//! Re-score a captured Dream run under the current production normalize/apply policy.
use agent_session_service::{
    contract::*,
    error::{Error, Result},
    memory_stages::dream,
    model::Model,
};
use async_trait::async_trait;
use serde_json::{json, Value};
use std::{path::PathBuf, sync::Mutex, time::Duration};

struct ReplayModel {
    replies: Mutex<Vec<Value>>,
}

#[async_trait]
impl Model for ReplayModel {
    async fn complete(&self, task: &str, _: Value, _: Duration) -> Result<Value> {
        if task != "dream_consolidate" {
            return Err(Error::Invalid("unexpected_task"));
        }
        let mut replies = self.replies.lock().unwrap();
        if replies.is_empty() {
            Err(Error::ModelOutput)
        } else {
            Ok(replies.remove(0))
        }
    }
}

fn memory_entry(value: &Value) -> MemoryEntry {
    let text = value["text"].as_str().unwrap_or_default().to_owned();
    MemoryEntry {
        id: value["id"].as_str().unwrap_or_default().into(),
        text: text.clone(),
        kind: MemoryKind::Memory,
        created_at_ms: 1,
        create_time: value["create_time"]
            .as_str()
            .filter(|value| !value.is_empty())
            .unwrap_or("2026/01/01")
            .into(),
        validity_date: value["validity_date"].as_str().unwrap_or_default().into(),
        updated_at_ms: 2,
        last_accessed_at_ms: 3,
        source_thread_id: "seed-thread".into(),
        source_turn_id: "seed-turn".into(),
        user_asserted: true,
        evidence: text,
        recall_triggers: value["recall_triggers"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect(),
        usage: MemoryUsage::default(),
        namespace: String::new(),
        memory_key: String::new(),
        row_revision: 1,
    }
}

fn snapshot(case: &Value) -> JobSnapshot {
    let id = case["id"].as_str().unwrap();
    let messages = case["dialogue"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|message| DreamDialogueMessage {
            seq: message["seq"].as_i64().unwrap(),
            thread_id: message["thread_id"].as_str().unwrap().into(),
            turn_id: message["turn_id"].as_str().unwrap().into(),
            role: if message["role"] == "user" {
                Role::User
            } else {
                Role::Assistant
            },
            content: message["content"].as_str().unwrap().into(),
            created_at_ms: 0,
        })
        .collect::<Vec<_>>();
    let end_seq = messages.last().map_or(0, |message| message.seq);
    JobSnapshot {
        job: Job {
            id: 1,
            message_seq: end_seq,
            scope: Scope {
                owner_id: "owner".into(),
                home_id: "home".into(),
                thread_id: format!("thread-{id}"),
                agent_id: "planner".into(),
            },
            turn_id: format!("turn-{id}"),
            kind: "dream".into(),
            generation: 0,
            attempts: 1,
        },
        turn: Turn {
            turn_id: format!("turn-{id}"),
            messages: vec![],
            completed_at_ms: 10,
        },
        recent_turns: vec![],
        summary: Summary::default(),
        shared: vec![],
        private: MemorySnapshot {
            revision: 1,
            changes_since_review: DREAM_CHANGE_THRESHOLD,
            entries: case["before"]
                .as_array()
                .into_iter()
                .flatten()
                .map(memory_entry)
                .collect(),
            ..Default::default()
        },
        dream: DreamDialoguePage {
            after_seq: 0,
            end_seq,
            through_seq: end_seq,
            messages,
            last_dream_at_ms: 0,
        },
    }
}

#[tokio::test]
#[ignore = "offline rescore of an explicitly captured real-model Dream report"]
async fn rescore_captured_dream_under_current_policy() {
    let input = PathBuf::from(
        std::env::var("DREAM_RESCORE_INPUT")
            .expect("set DREAM_RESCORE_INPUT to private-dream-e2e-live-final.json"),
    );
    let output = PathBuf::from(
        std::env::var("DREAM_RESCORE_OUTPUT")
            .expect("set DREAM_RESCORE_OUTPUT to a JSON destination"),
    );
    let report: Value = serde_json::from_slice(&std::fs::read(input).unwrap()).unwrap();
    let mut rows = Vec::new();
    for case in report["dream"]["cases"].as_array().unwrap() {
        let state = snapshot(case);
        let replies = case["model"]["attempts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|attempt| attempt["parsed"].clone())
            .collect::<Vec<_>>();
        let model = ReplayModel {
            replies: Mutex::new(replies),
        };
        let outcome = dream::maintain(
            &model,
            &state,
            tokio::time::Instant::now() + Duration::from_secs(1),
        )
        .await;
        let memory = match outcome {
            Ok(update) => update.private.unwrap_or(state.private).entries,
            Err(_) => state.private.entries,
        };
        rows.push(json!({
            "id": case["id"],
            "applied": serde_json::to_value(memory).unwrap(),
        }));
    }
    std::fs::write(
        output,
        serde_json::to_vec_pretty(&json!({"cases": rows})).unwrap(),
    )
    .unwrap();
}
