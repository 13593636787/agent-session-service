//! One source-bound change plan, with no second model reviewer.
use crate::{
    contract::*,
    error::{Error, Result},
    lifecycle::stable_id,
    shared::{Operation, Policy},
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Extraction {
    private: Vec<Change>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    operation: Operation,
    text: String,
    evidence: String,
    target_ids: Vec<String>,
}

pub fn labels(state: &JobSnapshot) -> BTreeMap<String, String> {
    state
        .private
        .entries
        .iter()
        .enumerate()
        .map(|(i, m)| (format!("c{i}"), m.id.clone()))
        .collect()
}
pub fn context(state: &JobSnapshot) -> Value {
    json!({"messages":state.turn.messages.iter().filter(|m|m.input.role!=Role::Tool).map(|m|json!({"role":m.input.role,"content":m.input.content,"memory_extracted":m.memory_extracted,"created_at_ms":m.created_at_ms})).collect::<Vec<_>>(),
        "memory":state.private.entries.iter().enumerate().map(|(i,m)|json!({"id":format!("c{i}"),"text":m.text,"updated_at_ms":m.updated_at_ms})).collect::<Vec<_>>(),
        "limits":{"memory_items":MEMORY_ITEMS,"memory_text_bytes":MEMORY_TEXT_BYTES,"evidence_bytes":2048,"changes":16,"target_ids":8}})
}
pub fn admit(state: &JobSnapshot, output: Value, policy: &Policy) -> Result<MaintenanceUpdate> {
    if state.job.scope.agent_id == MASTER_AGENT {
        return Err(Error::Invalid("private_memory_agent_required"));
    }
    let extracted: Extraction = serde_json::from_value(output)?;
    if extracted.private.len() > 16 {
        return Err(Error::ModelOutput);
    }
    let users = state
        .turn
        .messages
        .iter()
        .filter(|m| m.input.role == Role::User && !m.memory_extracted)
        .map(|m| m.input.content.as_str())
        .collect::<Vec<_>>();
    let sources = state
        .turn
        .messages
        .iter()
        .filter(|m| {
            m.input.role != Role::Tool && (m.input.role != Role::User || !m.memory_extracted)
        })
        .map(|m| m.input.content.as_str())
        .collect::<Vec<_>>();
    let mut private = state.private.clone();
    let mut touched = BTreeSet::new();
    let now = now_ms();
    for mut change in extracted.private {
        if change.evidence.is_empty()
            || change.evidence.len() > 2048
            || change.target_ids.len() > 8
            || change.target_ids.iter().any(|id| {
                !state.private.entries.iter().any(|m| &m.id == id) || !touched.insert(id.clone())
            })
        {
            return Err(Error::ModelOutput);
        }
        change.evidence = super::evidence::restore_private(&change.evidence, &sources)?;
        let user_asserted = users.iter().any(|m| m.contains(&change.evidence));
        if policy.contains_credentials(&change.evidence)
            || policy.contains_credentials(&change.text)
            || sources.iter().any(|source| {
                source.contains(&change.evidence) && policy.contains_credentials(source)
            })
        {
            continue;
        }
        if change.operation == Operation::Delete {
            if !change.text.is_empty() || change.target_ids.is_empty() {
                return Err(Error::ModelOutput);
            }
            // An unrequested destructive proposal is a no-op, not work that
            // should repeatedly poison the owner's queue.
            if !user_asserted || !policy.forget_is_asserted(&change.evidence, &users) {
                continue;
            }
            private
                .entries
                .retain(|m| !change.target_ids.contains(&m.id));
            continue;
        }
        if policy.from_forget_request(&change.evidence, &sources) {
            continue;
        }
        change.text = change.text.trim().to_owned();
        if change.text.is_empty()
            || change.text.len() > MEMORY_TEXT_BYTES
            || change.text.contains('\0')
        {
            return Err(Error::ModelOutput);
        }
        if !user_asserted && !change.target_ids.is_empty() {
            return Err(Error::Invalid("private_update_requires_user_evidence"));
        }
        if !crate::private_policy::rules()?.admits(&change.text) {
            continue;
        }
        let previous = state
            .private
            .entries
            .iter()
            .filter(|m| change.target_ids.contains(&m.id))
            .collect::<Vec<_>>();
        if previous.len() == 1 && previous[0].text == change.text {
            continue;
        }
        // Exact duplicates have no semantic effect and must not refresh popularity.
        if previous.is_empty() && private.entries.iter().any(|m| m.text == change.text) {
            continue;
        }
        let inherited = crate::memory::strongest(previous.iter().copied(), now);
        let existing = private
            .entries
            .iter()
            .find(|m| m.text == change.text && !change.target_ids.contains(&m.id))
            .cloned();
        private
            .entries
            .retain(|m| !change.target_ids.contains(&m.id));
        if let Some(existing) = existing {
            let best = crate::memory::strongest(
                previous.iter().copied().chain(std::iter::once(&existing)),
                now,
            )
            .ok_or(Error::ModelOutput)?;
            if let Some(retained) = private.entries.iter_mut().find(|m| m.id == existing.id) {
                retained.usage = best.usage.clone();
                retained.last_accessed_at_ms = best.last_accessed_at_ms;
            }
            continue;
        }
        let id = if previous.len() == 1 {
            previous[0].id.clone()
        } else {
            stable_id(&[
                &state.job.scope.owner_id,
                &state.job.scope.home_id,
                &state.job.scope.agent_id,
                &state.job.scope.thread_id,
                &state.job.turn_id,
                &change.text,
            ])
        };
        private.entries.push(MemoryEntry {
            id,
            text: change.text,
            kind: MemoryKind::Memory,
            created_at_ms: inherited.map_or(state.turn.completed_at_ms, |m| m.created_at_ms),
            updated_at_ms: state
                .turn
                .completed_at_ms
                .max(inherited.map_or(0, |m| m.updated_at_ms)),
            last_accessed_at_ms: inherited.map_or(now, |m| m.last_accessed_at_ms),
            usage: inherited.map_or_else(MemoryUsage::default, |m| m.usage.clone()),
            source_thread_id: state.job.scope.thread_id.clone(),
            source_turn_id: state.job.turn_id.clone(),
            evidence: change.evidence,
            user_asserted,
        });
    }
    crate::memory::enforce_capacity(&mut private);
    let changed = private.entries != state.private.entries;
    if changed {
        private.changes_since_review = private.changes_since_review.saturating_add(1);
    }
    Ok(MaintenanceUpdate {
        private: changed.then_some(private),
        memory_extracted: changed,
        ..Default::default()
    })
}
