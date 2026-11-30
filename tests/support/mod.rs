use agent_session_service::{
    contract::*,
    error::Result,
    memory_stages::merge::{self, Merge},
    model::Model,
};
use async_trait::async_trait;
use serde_json::{json, Value};
use std::time::Duration;
pub struct Verify {
    pub approve: bool,
}
#[async_trait]
impl Model for Verify {
    async fn complete(&self, task: &str, input: Value, _budget: Duration) -> Result<Value> {
        assert_eq!(task, "note_verify");
        Ok(
            json!({"accepted_ids":if self.approve {input["pairs"].as_array().unwrap().iter().map(|p|p["id"].clone()).collect::<Vec<_>>()}else{vec![]}}),
        )
    }
}
pub fn compact(
    state: &MemorySnapshot,
    ids: &[&str],
    text: &str,
    approve: bool,
) -> Result<MemorySnapshot> {
    let mut next = state.clone();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    rt.block_on(merge::apply(
        &Verify { approve },
        &mut next,
        vec![Merge {
            source_ids: ids.iter().map(|s| (*s).into()).collect(),
            text: text.into(),
        }],
        tokio::time::Instant::now() + Duration::from_secs(1),
    ))?;
    Ok(next)
}
