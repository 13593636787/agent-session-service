//! Independently bounded stages. No model is allowed to repartition a whole store.
pub mod cold_conflicts;
pub mod dream;
pub mod merge;
pub mod profile;
pub mod thermal;
pub(crate) mod verify;
use crate::{
    contract::*,
    error::{Error, Result},
    model::Model,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::LazyLock;
use tokio::time::{timeout_at, Instant};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct StagePolicy {
    pub candidate_items: usize,
    pub memory_text_bytes: usize,
    pub candidate_bytes: usize,
    pub context_bytes: usize,
    pub dream_dialogue_bytes: usize,
    pub dream_dialogue_messages: usize,
    pub stage_timeout_ms: u64,
    pub profile_correction_retries: u8,
    pub note_target_bytes: usize,
    pub note_guarded_qualifiers: Vec<String>,
}
static POLICY: LazyLock<Result<StagePolicy>> = LazyLock::new(|| {
    let p: StagePolicy = toml::from_str(include_str!("../../config/maintenance_policy.toml"))
        .map_err(|_| Error::Invalid("maintenance_policy"))?;
    if !(128..=1024).contains(&p.memory_text_bytes)
        || !(1..=32).contains(&p.candidate_items)
        || !(512..=8192).contains(&p.candidate_bytes)
        || !(256..=4096).contains(&p.context_bytes)
        || !(16384..=65536).contains(&p.dream_dialogue_bytes)
        || !(1..=128).contains(&p.dream_dialogue_messages)
        || p.profile_correction_retries > 1
        || !(100..=60000).contains(&p.stage_timeout_ms)
        || !(512..=3072).contains(&p.note_target_bytes)
        || p.note_guarded_qualifiers.is_empty()
        || p.note_guarded_qualifiers.len() > 64
        || p.note_guarded_qualifiers
            .iter()
            .any(|s| s.trim().is_empty() || s.len() > 64 || s.chars().any(char::is_control))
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
    let end =
        deadline.min(Instant::now() + std::time::Duration::from_millis(policy()?.stage_timeout_ms));
    let started = Instant::now();
    let result = timeout_at(
        end,
        model.complete(task, input, end.saturating_duration_since(Instant::now())),
    )
    .await
    .map_err(|_| Error::Deadline)?;
    tracing::info!(
        stage = task,
        status = if result.is_ok() { "ok" } else { "failed" },
        elapsed_ms = started.elapsed().as_millis() as u64
    );
    result
}
pub fn bounded_context(state: &JobSnapshot) -> Result<String> {
    let mut lines = Vec::new();
    let mut budget = policy()?.context_bytes;
    // Current turn first, then latest preceding turns. Never reconstruct memories from this context.
    for turn in std::iter::once(&state.turn).chain(
        state
            .recent_turns
            .iter()
            .rev()
            .filter(|t| t.turn_id != state.turn.turn_id),
    ) {
        for message in turn.messages.iter().filter(|m| m.input.role == Role::User) {
            for clause in message.input.content.split_inclusive(['。', '；', '\n']) {
                if clause.len() < budget {
                    budget -= clause.len() + 1;
                    lines.push(clause);
                }
            }
        }
    }
    Ok(lines.join("\n"))
}
pub fn overlap(a: &str, b: &str) -> usize {
    use std::collections::BTreeSet;
    let grams = |text: &str| {
        text.to_lowercase()
            .chars()
            .collect::<Vec<_>>()
            .windows(2)
            .filter(|w| w.iter().all(|c| c.is_alphanumeric()))
            .map(|w| w.iter().collect::<String>())
            .collect::<BTreeSet<_>>()
    };
    grams(a).intersection(&grams(b)).count()
}
pub fn shortlist<'a>(
    text: &str,
    entries: impl Iterator<Item = &'a MemoryEntry>,
) -> Result<Vec<&'a MemoryEntry>> {
    let p = policy()?;
    let mut ranked = entries
        .map(|m| (overlap(text, &m.text), m))
        .filter(|(n, _)| *n > 0)
        .collect::<Vec<_>>();
    ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.id.cmp(&b.1.id)));
    let mut bytes = 0;
    Ok(ranked
        .into_iter()
        .filter_map(|(_, m)| {
            let size = m.text.len() + 1;
            if bytes + size > p.candidate_bytes {
                None
            } else {
                bytes += size;
                Some(m)
            }
        })
        .take(p.candidate_items)
        .collect())
}
pub fn candidates(entries: &[&MemoryEntry]) -> Value {
    json!(entries
        .iter()
        .enumerate()
        .map(|(i, m)| json!({"id":format!("c{i}"),"text":m.text}))
        .collect::<Vec<_>>())
}
pub async fn maintain(
    model: &dyn Model,
    state: &JobSnapshot,
    memory: &mut MemorySnapshot,
    deadline: Instant,
) -> Result<()> {
    if !state.dream.extraction_done {
        profile::maintain(model, state, memory, deadline).await?;
        dream::maintain(model, state, memory, deadline).await?;
    }
    crate::tiering::enforce_capacity(memory);
    let blocked = cold_conflicts::maintain(model, memory, deadline).await?;
    thermal::maintain(model, state, memory, &blocked, deadline).await?;
    crate::tiering::enforce_capacity(memory);
    memory.changes_since_review = 0;
    Ok(())
}
