pub mod dream;
use crate::{
    error::{Error, Result},
    model::Model,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::LazyLock;
use tokio::time::{timeout_at, Instant};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct StagePolicy {
    pub memory_text_bytes: usize,
    pub dream_dialogue_bytes: usize,
    pub dream_dialogue_messages: usize,
    pub stage_timeout_ms: u64,
    pub note_compress_timeout_ms: u64,
    pub note_target_bytes: usize,
}
static POLICY: LazyLock<Result<StagePolicy>> = LazyLock::new(|| {
    let p: StagePolicy = toml::from_str(include_str!("../../config/maintenance_policy.toml"))
        .map_err(|_| Error::Invalid("maintenance_policy"))?;
    if p.memory_text_bytes != crate::contract::MEMORY_TEXT_BYTES
        || !(4096..=65536).contains(&p.dream_dialogue_bytes)
        || !(1..=128).contains(&p.dream_dialogue_messages)
        || !(100..=60000).contains(&p.stage_timeout_ms)
        || !(15000..=120000).contains(&p.note_compress_timeout_ms)
        || !(512..=3072).contains(&p.note_target_bytes)
    {
        return Err(Error::Invalid("maintenance_policy_limits"));
    }
    Ok(p)
});
pub fn policy() -> Result<&'static StagePolicy> {
    POLICY
        .as_ref()
        .map_err(|_| Error::Invalid("maintenance_policy"))
}
pub async fn call(model: &dyn Model, task: &str, input: Value, deadline: Instant) -> Result<Value> {
    let timeout_ms = if task == "note_compress" {
        policy()?.note_compress_timeout_ms
    } else {
        policy()?.stage_timeout_ms
    };
    let end = deadline.min(Instant::now() + std::time::Duration::from_millis(timeout_ms));
    let started = Instant::now();
    let budget = end.saturating_duration_since(Instant::now());
    let outer_end = if model.recall_circuit_breaker().is_some() {
        end + std::time::Duration::from_millis(250)
    } else {
        end
    };
    let result = timeout_at(outer_end, model.complete(task, input, budget))
        .await
        .map_err(|_| Error::Deadline)?;
    tracing::info!(
        stage = task,
        status = if result.is_ok() { "ok" } else { "failed" },
        elapsed_ms = started.elapsed().as_millis() as u64
    );
    result
}
