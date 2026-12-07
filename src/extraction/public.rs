use crate::{
    contract::*,
    error::{Error, Result},
    shared::{restore_evidence, Operation, Policy, PublicProposal},
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default, Deserialize)]
pub(crate) struct Extraction {
    #[serde(default)]
    shared: Vec<PublicProposal>,
}

/// Admit public-memory changes as item-level operations. A proposal never
/// represents a category snapshot: omitted items are left untouched.
pub fn admit(
    state: &JobSnapshot,
    output: Value,
    policy: &Policy,
    public_writer: bool,
) -> Result<MaintenanceUpdate> {
    if !public_writer {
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
    let mut existing: BTreeMap<String, SharedCategory> = state
        .shared
        .iter()
        .map(|m| (m.category.clone(), m.clone()))
        .collect();
    let mut updates = Vec::new();

    for mut candidate in extracted.shared {
        if candidate.operation == Operation::Insert && !candidate.id.is_empty() {
            candidate.operation = Operation::Update;
        }
        if matches!(
            candidate.operation,
            Operation::Insert | Operation::Update | Operation::Upsert
        ) {
            let items = existing
                .get(&candidate.category)
                .map(|category| category_items(&category.value))
                .unwrap_or_default();
            if candidate.id.is_empty() {
                if let Some(id) = infer_update_id(&candidate.category, &candidate.value, &items) {
                    candidate.id = id;
                    candidate.operation = Operation::Update;
                    if candidate.category == "media_preferences" {
                        if let Some(existing) = items
                            .iter()
                            .find(|(item_id, _)| item_id == &candidate.id)
                            .map(|(_, value)| value)
                        {
                            merge_media_values(&mut candidate.value, existing);
                        }
                    }
                }
            }
            if candidate.operation == Operation::Update && candidate.id.is_empty() {
                // A semantic update with no existing target is safest as a new
                // item. This preserves the user's intent while avoiding a
                // fabricated ID or an overwrite of an unrelated entry.
                candidate.operation = Operation::Insert;
            }
        }
        if marked_users
            .iter()
            .any(|text| text.contains(&candidate.evidence))
            && !users.iter().any(|text| text.contains(&candidate.evidence))
        {
            continue;
        }
        // A complete single-message turn is an unambiguous evidence source.
        // Recover only the omitted presentation field; category/value admission
        // still checks that the same user message supports the proposal.
        if candidate.evidence.trim().is_empty() && users.len() == 1 {
            candidate.evidence = users[0].to_owned();
        }
        if candidate.operation != Operation::Delete
            && candidate.value.is_object()
            && single_assertion(&candidate.evidence)
            && policy.forgets(&candidate.evidence)
            && policy.forget_is_asserted(&candidate.evidence, &users)
        {
            candidate.operation = Operation::Delete;
            candidate.value = json!({});
        }
        candidate.evidence = restore_evidence(&candidate.evidence, &users)?;
        if !policy.admits(&candidate, &users) {
            if policy.blocked_context(&candidate.evidence, &users)
                || !policy
                    .eligible_upserts(&[candidate.evidence.as_str()])
                    .contains(&candidate.category.as_str())
            {
                continue;
            }
            return Err(Error::Invalid("public_memory_requires_explicit_category"));
        }
        policy.canonicalize_proposal(&mut candidate)?;
        let category = candidate.category.clone();
        let previous = existing.get(&category).map(|entry| &entry.value);
        if candidate.operation != Operation::Delete
            && !policy.consistent_assertion(&candidate, &users, previous)
        {
            return Err(Error::Invalid("memory_assertion_mismatch"));
        }
        let old = existing
            .entry(category.clone())
            .or_insert_with(|| SharedCategory {
                category: category.clone(),
                value: json!([]),
                revision: 0,
                updated_at_ms: now_ms(),
            });
        let mut items = category_items(&old.value);
        let revision = old.revision;
        match candidate.operation {
            Operation::Insert | Operation::Update | Operation::Upsert => {
                if candidate.value.is_array() {
                    // Compatibility path for pre-item model outputs. It is
                    // deliberately isolated and never used by the new prompt.
                    crate::shared::validate_category(&candidate.category, &candidate.value)?;
                    old.value = candidate.value.clone();
                    old.updated_at_ms = now_ms();
                    updates.push(SharedUpdate {
                        operation: Operation::Upsert,
                        category: category.clone(),
                        id: String::new(),
                        value: candidate.value.clone(),
                        expected_revision: revision,
                    });
                    continue;
                }
                let mut item = candidate.value.clone();
                strip_id(&mut item);
                crate::shared::canonicalize_item_value(&mut candidate.category, &mut item)?;
                let id = if candidate.id.is_empty() {
                    allocate_id(&items)
                } else {
                    candidate.id.clone()
                };
                let position = items.iter().position(|(item_id, _)| item_id == &id);
                if !candidate.id.is_empty() && position.is_none() {
                    return Err(Error::Invalid("unknown_shared_memory_id"));
                }
                if let Some(index) = position {
                    items[index] = (id.clone(), item.clone());
                } else {
                    items.push((id.clone(), item.clone()));
                }
                updates.push(SharedUpdate {
                    operation: Operation::Upsert,
                    category: category.clone(),
                    id,
                    value: item,
                    expected_revision: revision,
                });
            }
            Operation::Delete => {
                if candidate.id.is_empty() {
                    return Err(Error::Invalid("delete_requires_id"));
                }
                let Some(index) = items
                    .iter()
                    .position(|(item_id, _)| item_id == &candidate.id)
                else {
                    return Err(Error::Invalid("unknown_shared_memory_id"));
                };
                items.remove(index);
                updates.push(SharedUpdate {
                    operation: Operation::Delete,
                    category: category.clone(),
                    id: candidate.id.clone(),
                    value: json!({}),
                    expected_revision: revision,
                });
            }
        }
        old.value = items_to_value(&items);
        old.updated_at_ms = now_ms();
    }
    if updates.is_empty() {
        return Ok(MaintenanceUpdate::default());
    }
    Ok(MaintenanceUpdate {
        memory_extracted: true,
        shared: updates,
        ..Default::default()
    })
}

fn merge_media_values(target: &mut Value, existing: &Value) {
    let (Some(target), Some(existing)) = (target.as_object_mut(), existing.as_object()) else {
        return;
    };
    for key in ["music_like", "music_dislike", "video_like", "video_dislike"] {
        let mut merged = Vec::new();
        let mut seen = BTreeSet::new();
        for value in existing
            .get(key)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .chain(
                target
                    .get(key)
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten(),
            )
        {
            let Some(text) = value.as_str() else {
                continue;
            };
            if seen.insert(text.to_owned()) {
                merged.push(Value::String(text.to_owned()));
            }
        }
        target.insert(key.to_owned(), Value::Array(merged));
    }
}

fn single_assertion(text: &str) -> bool {
    let text = text.trim_end_matches(['。', '.', '！', '!', '？', '?', '；', ';']);
    !text.contains(['；', ';', '。', '.', '！', '!', '？', '?', '\n'])
}

fn infer_update_id(category: &str, value: &Value, items: &[(String, Value)]) -> Option<String> {
    let identity = match category {
        "device_aliases" => value.get("alias").and_then(Value::as_str),
        "clarification_defaults" => value.get("command").and_then(Value::as_str),
        "volume_preference" if value.get("defaultVolumeCap").is_some() => {
            return (items.len() == 1).then(|| items[0].0.clone());
        }
        "locale_preference" if value.get("locale").is_some() => {
            return (items.len() == 1).then(|| items[0].0.clone());
        }
        "media_preferences" => return (items.len() == 1).then(|| items[0].0.clone()),
        _ => None,
    }?;
    let field = if category == "device_aliases" {
        "alias"
    } else {
        "command"
    };
    let matches = items
        .iter()
        .filter(|(_, item)| {
            item.get(field)
                .and_then(Value::as_str)
                .is_some_and(|existing| existing.trim() == identity.trim())
        })
        .map(|(id, _)| id.clone())
        .collect::<Vec<_>>();
    (matches.len() == 1).then(|| matches[0].clone())
}

fn category_items(value: &Value) -> Vec<(String, Value)> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
        .map(|(index, item)| {
            let id = item
                .get("id")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .unwrap_or_else(|| format!("c{index}"));
            let mut value = item.clone();
            strip_id(&mut value);
            (id, value)
        })
        .collect()
}

fn items_to_value(items: &[(String, Value)]) -> Value {
    Value::Array(
        items
            .iter()
            .map(|(id, value)| {
                let mut item = value.clone();
                if let Some(object) = item.as_object_mut() {
                    object.insert("id".to_owned(), Value::String(id.clone()));
                }
                item
            })
            .collect(),
    )
}

fn strip_id(value: &mut Value) {
    if let Some(object) = value.as_object_mut() {
        object.remove("id");
        object.remove("create_time");
    }
}

fn allocate_id(items: &[(String, Value)]) -> String {
    let used: BTreeSet<&str> = items.iter().map(|(id, _)| id.as_str()).collect();
    for index in 0..10_000 {
        let candidate = format!("c{index}");
        if !used.contains(candidate.as_str()) {
            return candidate;
        }
    }
    "c-overflow".to_owned()
}
