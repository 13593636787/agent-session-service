//! Cursor-based public dialogue warming changes global frequency, never access age.
use super::*;
use serde::Deserialize;
use std::collections::BTreeSet;
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    ids: Vec<String>,
}
pub async fn maintain(
    model: &dyn Model,
    state: &JobSnapshot,
    memory: &mut MemorySnapshot,
    blocked: &BTreeSet<String>,
    deadline: Instant,
) -> Result<()> {
    if state.dream.messages.is_empty() {
        return Ok(());
    }
    let context = state
        .dream
        .messages
        .iter()
        .map(|m| {
            let role = match m.role {
                Role::User => "user",
                Role::Assistant => "assistant",
                Role::Tool => "tool",
            };
            format!(
                "[seq={} thread={} turn={}]\n{role}: {}",
                m.seq, m.thread_id, m.turn_id, m.content
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let cold = memory
        .entries
        .iter()
        .filter(|m| {
            m.tier == MemoryTier::Outdated && m.superseded_by.is_none() && !blocked.contains(&m.id)
        })
        .cloned()
        .collect::<Vec<_>>();
    let query = state
        .dream
        .messages
        .iter()
        .map(|m| m.content.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let ranked = crate::retrieval::rank(&query, &cold, false, now_ms(), policy()?.candidate_items);
    let mut bytes = 0;
    let list = ranked
        .iter()
        .filter(|m| {
            bytes += m.text.len() + 1;
            bytes <= policy().map_or(3072, |p| p.candidate_bytes)
        })
        .collect::<Vec<_>>();
    if list.is_empty() {
        return Ok(());
    }
    let input = json!({"context":context,"candidates":candidates(&list)});
    let ids = list.iter().map(|m| m.id.clone()).collect::<Vec<_>>();
    let proposal = call(model, "context_relevance", input, deadline).await?;
    // Failure prevents checkpoint advancement; the same public page is retried.
    apply(memory, &ids, proposal, now_ms())
}
pub fn apply(memory: &mut MemorySnapshot, ids: &[String], proposal: Value, now: i64) -> Result<()> {
    let selected: Selection = serde_json::from_value(proposal)?;
    let mut seen = BTreeSet::new();
    let mut real = Vec::new();
    if selected.ids.len() > 5 {
        return Err(Error::ModelOutput);
    }
    for id in selected.ids {
        let i = id
            .strip_prefix('c')
            .and_then(|s| s.parse::<usize>().ok())
            .filter(|i| id == format!("c{i}") && *i < ids.len())
            .ok_or(Error::ModelOutput)?;
        if !seen.insert(i) {
            return Err(Error::ModelOutput);
        }
        real.push(&ids[i]);
    }
    let before = memory.clone();
    for m in &mut memory.entries {
        if real.contains(&&m.id) && m.superseded_by.is_none() && m.tier != MemoryTier::Profile {
            m.usage.access_count = m.usage.access_count.max(1).saturating_add(1);
            m.usage.context_hits = m.usage.context_hits.saturating_add(1);
            m.usage.last_context_hit_at_ms = Some(now);
            if m.tier == MemoryTier::Outdated && m.text.len() < ACTIVE_MEMORY_BYTES {
                m.tier = MemoryTier::Active;
                m.usage.last_promoted_at_ms = Some(now);
                m.usage.promotion_count = m.usage.promotion_count.saturating_add(1);
                m.usage.cold_since_ms = None;
            }
        }
    }
    crate::tiering::enforce_at(memory, now);
    crate::tiering::reconcile_promotions(&before, memory);
    Ok(())
}
