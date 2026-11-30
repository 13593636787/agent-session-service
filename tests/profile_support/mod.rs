//! Scripted model responses test admission, not real-model semantic accuracy.
use agent_session_service::{contract::*, error::Result, model::Model};
use async_trait::async_trait;
use serde_json::{json, Value};
use std::time::Duration;
struct Script {
    proposal: Value,
    approve: bool,
}
#[async_trait]
impl Model for Script {
    async fn complete(&self, task: &str, input: Value, _: Duration) -> Result<Value> {
        match task {
            "profile_stability" => Ok(
                json!({"classifications":input["candidates"].as_array().unwrap().iter().map(|v|json!({"id":v["id"],"subject":"owner","persistence":"intrinsic"})).collect::<Vec<_>>()}),
            ),
            "profile_maintain" => Ok(self.proposal.clone()),
            "profile_verify" => Ok(
                json!({"accepted_ids":if self.approve {input["changes"].as_array().unwrap().iter().map(|c|c["id"].clone()).collect::<Vec<_>>()}else{vec![]}}),
            ),
            _ => panic!("unexpected task {task}"),
        }
    }
}
pub fn run(
    state: &JobSnapshot,
    memory: &mut MemorySnapshot,
    proposal: Value,
    approve: bool,
) -> Result<()> {
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                tokio::runtime::Builder::new_current_thread()
                    .enable_time()
                    .build()
                    .unwrap()
                    .block_on(agent_session_service::memory_stages::profile::maintain(
                        &Script { proposal, approve },
                        state,
                        memory,
                        tokio::time::Instant::now() + Duration::from_secs(2),
                    ))
            })
            .join()
            .unwrap()
    })
}
