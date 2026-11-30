//! Opt-in seeded semantic test. Uses the production profile stage and local
//! model transport; it does not claim natural extraction or recall performance.
use agent_session_service::{
    contract::*,
    memory_stages::profile,
    model::{ModelConfig, QwenModel},
};
use agent_session_service::{error::Result, model::Model};
use async_trait::async_trait;
use serde_json::{json, Value};
use std::{path::PathBuf, sync::Mutex, time::Duration};
struct Captured {
    model: QwenModel,
    calls: Mutex<Vec<Value>>,
}
#[async_trait]
impl Model for Captured {
    async fn complete(&self, task: &str, input: Value, budget: Duration) -> Result<Value> {
        let output = self.model.complete(task, input.clone(), budget).await;
        self.calls.lock().unwrap().push(json!({"task":task,"input":input,"output":output.as_ref().ok(),"error":output.as_ref().err().map(|e|e.to_string())}));
        output
    }
}
#[tokio::test]
#[ignore = "requires SESSION_PROFILE_MODEL_READY and SESSION_PROFILE_REPORT; synthetic NAS inference"]
async fn real_profile_stability_and_explicit_changes() {
    let ready = PathBuf::from(
        std::env::var("SESSION_PROFILE_MODEL_READY").expect("model-ready configuration required"),
    );
    let output =
        PathBuf::from(std::env::var("SESSION_PROFILE_REPORT").expect("report path required"));
    let config: ModelConfig = serde_json::from_slice(&std::fs::read(ready).unwrap()).unwrap();
    let model = Captured {
        model: QwenModel::with_maintenance_workers(config, 1).unwrap(),
        calls: Mutex::new(vec![]),
    };
    let cases = include_str!("../evaluation/profile_stability.jsonl")
        .lines()
        .map(|s| serde_json::from_str::<Value>(s).unwrap())
        .collect::<Vec<_>>();
    let mut rows = Vec::new();
    for case in cases {
        let entries = [
            ("profile", MemoryTier::Profile),
            ("active", MemoryTier::Active),
        ]
        .into_iter()
        .flat_map(|(key, tier)| {
            case[key]
                .as_array()
                .unwrap()
                .iter()
                .enumerate()
                .map(move |(i, text)| MemoryEntry {
                    id: format!("{key}-{i}"),
                    text: text.as_str().unwrap().into(),
                    tier: tier.clone(),
                    created_at_ms: 1,
                    updated_at_ms: 1,
                    last_accessed_at_ms: 1,
                    source_thread_id: "prior".into(),
                    source_turn_id: "prior".into(),
                    user_asserted: true,
                    evidence: text.as_str().unwrap().into(),
                    superseded_by: None,
                    usage: MemoryUsage::default(),
                })
        })
        .collect();
        let mut memory = MemorySnapshot {
            entries,
            ..Default::default()
        };
        let state = JobSnapshot {
            job: Job {
                id: 1,
                scope: Scope {
                    owner_id: format!("synthetic-{}", case["id"].as_str().unwrap()),
                    home_id: "synthetic-home".into(),
                    agent_id: "uclaw".into(),
                    thread_id: "test".into(),
                },
                turn_id: "test".into(),
                kind: "memory".into(),
                generation: 0,
                attempts: 1,
                message_seq: 1,
            },
            turn: Turn {
                turn_id: "test".into(),
                completed_at_ms: 1,
                messages: vec![Message {
                    seq: 1,
                    created_at_ms: 1,
                    memory_extracted: false,
                    input: MessageInput {
                        message_id: "test".into(),
                        turn_id: "test".into(),
                        ordinal: 0,
                        role: Role::User,
                        content: case["message"].as_str().unwrap().into(),
                        final_message: false,
                    },
                }],
            },
            private: memory.clone(),
            shared: vec![],
            recent_turns: vec![],
            summary: Summary::default(),
            dream: DreamDialoguePage::default(),
        };
        model.calls.lock().unwrap().clear();
        let start = std::time::Instant::now();
        let result = profile::maintain(
            &model,
            &state,
            &mut memory,
            tokio::time::Instant::now() + std::time::Duration::from_secs(45),
        )
        .await;
        let profiles = memory
            .entries
            .iter()
            .filter(|m| m.tier == MemoryTier::Profile)
            .map(|m| m.text.as_str())
            .collect::<Vec<_>>();
        let contains = case["expected_profile"]
            .as_array()
            .unwrap()
            .iter()
            .all(|terms| {
                profiles.iter().any(|text| {
                    terms
                        .as_array()
                        .unwrap()
                        .iter()
                        .all(|t| text.contains(t.as_str().unwrap()))
                })
            });
        let excludes = case["forbidden_profile"]
            .as_array()
            .unwrap()
            .iter()
            .all(|term| {
                profiles
                    .iter()
                    .all(|text| !text.contains(term.as_str().unwrap()))
            });
        let active = memory
            .entries
            .iter()
            .filter(|m| m.tier == MemoryTier::Active)
            .map(|m| m.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let retained = case
            .get("active_contains")
            .and_then(Value::as_array)
            .is_none_or(|terms| terms.iter().all(|v| active.contains(v.as_str().unwrap())));
        let removed = case
            .get("removed_texts")
            .and_then(Value::as_array)
            .is_none_or(|terms| {
                terms
                    .iter()
                    .all(|v| memory.entries.iter().all(|m| m.text != v.as_str().unwrap()))
            });
        let passed = result.is_ok()
            && profiles.len() == case["expected_profile"].as_array().unwrap().len()
            && contains
            && excludes
            && retained
            && removed;
        let row = json!({"id":case["id"],"passed":passed,"error":result.err().map(|e|e.to_string()),"elapsed_ms":start.elapsed().as_millis(),"profile":profiles,"active":active,"model_calls":model.calls.lock().unwrap().clone()});
        println!(
            "{}",
            json!({"id":row["id"],"passed":passed,"elapsed_ms":row["elapsed_ms"],"error":row["error"]})
        );
        rows.push(row);
        std::fs::write(&output,serde_json::to_vec_pretty(&json!({"scope":"seeded profile maintenance using real model; not extraction, recall or production SLA","concurrency":1,"cases":rows})).unwrap()).unwrap();
    }
    assert!(
        rows.iter().all(|r| r["passed"] == true),
        "semantic failures retained in report"
    );
}
