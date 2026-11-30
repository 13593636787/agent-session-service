use crate::shared::{merge_proposal, PublicProposal};
use crate::{
    contract::*,
    error::{Error, Result},
    shared::{restore_evidence, Operation, Policy},
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Extraction {
    shared: Vec<PublicProposal>,
}
pub fn admit(state: &JobSnapshot, output: Value, policy: &Policy) -> Result<MaintenanceUpdate> {
    if state.job.scope.agent_id != MASTER_AGENT {
        return Err(Error::Invalid("public_memory_agent_required"));
    }
    let extracted: Extraction = serde_json::from_value(output)?;
    if extracted.shared.len() > 16 {
        return Err(Error::ModelOutput);
    }
    let users: Vec<&str> = state
        .turn
        .messages
        .iter()
        .filter(|m| m.input.role == Role::User && !m.memory_extracted)
        .map(|m| m.input.content.as_str())
        .collect();
    let marked_users = state
        .turn
        .messages
        .iter()
        .filter(|m| m.input.role == Role::User && m.memory_extracted)
        .map(|m| m.input.content.as_str())
        .collect::<Vec<_>>();
    let mut merged: BTreeMap<String, SharedCategory> = state
        .shared
        .iter()
        .map(|m| (m.category.clone(), m.clone()))
        .collect();
    let mut changed = BTreeSet::new();
    for mut candidate in extracted.shared {
        policy.canonicalize_proposal(&mut candidate)?;
        if marked_users
            .iter()
            .any(|text| text.contains(&candidate.evidence))
            && !users.iter().any(|text| text.contains(&candidate.evidence))
        {
            continue;
        }
        candidate.evidence = restore_evidence(&candidate.evidence, &users)?;
        if candidate.operation == Operation::Upsert
            && policy.from_forget_request(&candidate.evidence, &users)
        {
            continue;
        }
        if !policy.admits(&candidate, &users) {
            if policy.blocked_context(&candidate.evidence, &users) {
                continue;
            }
            return Err(Error::Invalid("public_memory_requires_explicit_category"));
        }
        // A full snapshot may repeat already trusted values. Remove only exact
        // unchanged values before validating the new delta against this message.
        if candidate.operation == Operation::Upsert {
            if let Some(existing) = merged.get(&candidate.category) {
                remove_unchanged(&mut candidate.value, &existing.value);
            }
        }
        if !policy.consistent_assertion(&candidate, &users) {
            return Err(Error::Invalid("memory_assertion_mismatch"));
        }
        // Reply preferences retain the user's precise wording; the model cannot
        // strengthen "简洁" into a broader, fabricated instruction.
        if candidate.category == "reply_preferences" && candidate.operation == Operation::Upsert {
            candidate.value = json!([{"text":candidate.evidence}]);
        }
        let old = merged.get(&candidate.category);
        let value = merge_proposal(old, &candidate)?;
        if old.is_none_or(|old| old.value != value) {
            changed.insert(candidate.category.clone());
            merged.insert(
                candidate.category.clone(),
                SharedCategory {
                    category: candidate.category.clone(),
                    value,
                    revision: old.map_or(0, |m| m.revision),
                    updated_at_ms: now_ms(),
                },
            );
        }
    }
    let shared: Vec<SharedUpdate> = changed
        .into_iter()
        .filter_map(|key| merged.remove(&key))
        .map(|m| SharedUpdate {
            category: m.category,
            value: m.value,
            expected_revision: m.revision,
        })
        .collect();
    Ok(MaintenanceUpdate {
        memory_extracted: !shared.is_empty(),
        shared,
        ..Default::default()
    })
}

fn remove_unchanged(delta: &mut Value, existing: &Value) {
    match (delta, existing) {
        (Value::Array(items), Value::Array(old)) => items.retain(|item| !old.contains(item)),
        (Value::Object(fields), Value::Object(old)) => {
            for (key, value) in fields {
                if let (Value::Array(items), Some(Value::Array(previous))) = (value, old.get(key)) {
                    items.retain(|item| !previous.contains(item));
                }
            }
        }
        _ => {}
    }
}
