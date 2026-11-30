//! Structural admission tests explicitly choose the factual review outcome.
//! Semantic rejection is tested with approve=false and with Maintenance mocks.
use agent_session_service::{contract::*, error::Result, model::Model, shared::Policy};
use async_trait::async_trait;
use serde_json::{json, Value};
use std::time::Duration;
struct Review {
    approve: bool,
}
#[async_trait]
impl Model for Review {
    async fn complete(&self, task: &str, input: Value, _: Duration) -> Result<Value> {
        assert_eq!(task, "private_change_verify");
        Ok(
            json!({"accepted_ids":if self.approve { input["changes"].as_array().unwrap().iter().map(|c|c["id"].clone()).collect::<Vec<_>>() } else { vec![] }}),
        )
    }
}
pub fn admit_extraction(
    state: &JobSnapshot,
    output: Value,
    policy: &Policy,
) -> Result<MaintenanceUpdate> {
    admit_extraction_with_decision(state, output, policy, true)
}
pub fn admit_extraction_with_decision(
    state: &JobSnapshot,
    output: Value,
    policy: &Policy,
    approve: bool,
) -> Result<MaintenanceUpdate> {
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_time()
                    .build()
                    .unwrap();
                rt.block_on(agent_session_service::lifecycle::admit_extraction(
                    state,
                    output,
                    policy,
                    &Review { approve },
                    tokio::time::Instant::now() + Duration::from_secs(2),
                ))
            })
            .join()
            .unwrap()
    })
}
