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

#[derive(Default, Deserialize)]
pub(crate) struct Extraction {
    #[serde(default)]
    private: Vec<Change>,
}
#[derive(Default, Deserialize)]
struct Change {
    #[serde(default)]
    operation: Operation,
    #[serde(default)]
    text: String,
    #[serde(default)]
    evidence: String,
    #[serde(default)]
    target_ids: Vec<String>,
    #[serde(default)]
    recall_triggers: Vec<String>,
    #[serde(default, alias = "validity_days")]
    validity_date: String,
}

fn changed_memory_entries(before: &[MemoryEntry], after: &[MemoryEntry]) -> u32 {
    let before = before
        .iter()
        .map(|entry| (entry.id.as_str(), entry))
        .collect::<BTreeMap<_, _>>();
    let after = after
        .iter()
        .map(|entry| (entry.id.as_str(), entry))
        .collect::<BTreeMap<_, _>>();
    let changed = before.keys().filter(|id| !after.contains_key(**id)).count()
        + after
            .keys()
            .filter(|id| before.get(**id).is_none_or(|old| **old != *after[**id]))
            .count();
    u32::try_from(changed).unwrap_or(u32::MAX)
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
    json!({"messages":state.turn.messages.iter().filter(|m|m.input.role!=Role::Tool).map(|m|json!({"role":m.input.role,"content":m.input.content,"lang":m.input.lang,"memory_extracted":m.memory_extracted,"created_at_ms":m.created_at_ms})).collect::<Vec<_>>(),
        "memory":state.private.entries.iter().enumerate().map(|(i,m)|json!({"id":format!("c{i}"),"text":m.text,"recall_triggers":m.recall_triggers,"validity_date":m.validity_date,"create_time":m.create_time,"updated_at_ms":m.updated_at_ms})).collect::<Vec<_>>(),
        "limits":{"memory_items":MEMORY_ITEMS,"memory_text_bytes":MEMORY_TEXT_BYTES,"evidence_bytes":2048,"changes":16,"target_ids":8,"recall_trigger_items":RECALL_TRIGGER_ITEMS,"recall_trigger_bytes":RECALL_TRIGGER_BYTES,"recall_trigger_text_bytes":RECALL_TRIGGER_TEXT_BYTES}})
}
pub fn admit(
    state: &JobSnapshot,
    output: Value,
    policy: &Policy,
    public_writer: bool,
) -> Result<MaintenanceUpdate> {
    if public_writer {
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
        // An explicit insert must never overwrite an existing memory merely
        // because the model also supplied stale target IDs. Update carries the
        // target set; legacy upsert retains its historical target-set meaning.
        if change.operation == Operation::Insert {
            change.target_ids.clear();
        }
        if change.target_ids.len() > 8
            || change.target_ids.iter().any(|id| {
                !state.private.entries.iter().any(|m| &m.id == id) || !touched.insert(id.clone())
            })
        {
            return Err(Error::ModelOutput);
        }
        change.evidence = change.evidence.replace('\0', "").trim().to_owned();
        if change.evidence.is_empty() && users.len() == 1 {
            change.evidence = users[0].to_owned();
        }
        if !change.evidence.is_empty() {
            if let Ok(restored) = super::evidence::restore_private(&change.evidence, &sources) {
                change.evidence = restored;
            }
        }
        if change.evidence.len() > 16384 {
            let mut end = 16384;
            while end > 0 && !change.evidence.is_char_boundary(end) {
                end -= 1;
            }
            change.evidence.truncate(end);
        }
        let exact_user_asserted =
            !change.evidence.is_empty() && users.iter().any(|m| m.contains(&change.evidence));
        let assistant_only = !exact_user_asserted
            && !change.evidence.is_empty()
            && sources
                .iter()
                .any(|s| !users.contains(s) && s.contains(&change.evidence));
        let user_asserted = exact_user_asserted || (!assistant_only && !users.is_empty());
        if policy.contains_credentials(&change.evidence)
            || policy.contains_credentials(&change.text)
            || sources.iter().any(|source| {
                !change.evidence.is_empty()
                    && source.contains(&change.evidence)
                    && policy.contains_credentials(source)
            })
        {
            continue;
        }
        if change.operation == Operation::Delete {
            if change.target_ids.is_empty() {
                return Err(Error::ModelOutput);
            }
            // Ignore any non-empty `text` on delete as long as target_ids are valid.
            // An unrequested destructive proposal is a no-op, not work that
            // should repeatedly poison the owner's queue.
            let forget_asserted = (!change.evidence.is_empty()
                && policy.forget_is_asserted(&change.evidence, &users))
                || users.iter().any(|u| policy.forget_is_asserted(u, &users));
            if !user_asserted || !forget_asserted {
                continue;
            }
            private
                .entries
                .retain(|m| !change.target_ids.contains(&m.id));
            continue;
        }
        if !change.evidence.is_empty() && policy.from_forget_request(&change.evidence, &sources) {
            continue;
        }
        change.text = change.text.trim().to_owned();
        if change.text.is_empty() || change.text.contains('\0') {
            return Err(Error::ModelOutput);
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
        let mut triggers =
            crate::retrieval::sanitize_triggers(&change.text, &change.recall_triggers);
        if triggers.is_empty() && previous.len() == 1 {
            triggers =
                crate::retrieval::sanitize_triggers(&change.text, &previous[0].recall_triggers);
        }
        let validity_date =
            crate::dates::resolve_validity_date(&change.validity_date).unwrap_or_default();
        if previous.len() == 1
            && previous[0].text == change.text
            && previous[0].recall_triggers == triggers
            && previous[0].validity_date == validity_date
        {
            continue;
        }
        // Exact text duplicates are consolidated without refreshing popularity;
        // a new, evidence-backed trigger is still a real metadata improvement.
        if previous.is_empty() {
            if let Some(existing_index) = private.entries.iter().position(|m| m.text == change.text)
            {
                let existing = private.entries[existing_index].clone();
                let merged = crate::retrieval::sanitize_triggers(
                    &existing.text,
                    &existing
                        .recall_triggers
                        .iter()
                        .chain(triggers.iter())
                        .cloned()
                        .collect::<Vec<_>>(),
                );
                if merged != existing.recall_triggers {
                    private.entries[existing_index].recall_triggers = merged;
                }
                private.entries[existing_index].validity_date = validity_date;
                continue;
            }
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
                retained.recall_triggers = triggers;
                retained.validity_date = validity_date;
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
            create_time: inherited
                .map(|m| m.create_time.clone())
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| date_string_from_ms(state.turn.completed_at_ms)),
            validity_date,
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
            recall_triggers: triggers,
        });
    }
    crate::memory::enforce_capacity(&mut private);
    let changed_count = changed_memory_entries(&state.private.entries, &private.entries);
    let changed = changed_count > 0;
    if changed {
        private.changes_since_review = private.changes_since_review.saturating_add(changed_count);
    }
    Ok(MaintenanceUpdate {
        private: changed.then_some(private),
        memory_extracted: changed && !users.is_empty(),
        ..Default::default()
    })
}
