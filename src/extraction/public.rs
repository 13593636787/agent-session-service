use super::ValidationFailure;
use crate::{
    contract::*,
    error::Error,
    shared::{restore_evidence, Operation, Policy, PublicProposal},
};
use regex::Regex;
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::OnceLock,
};

pub const MAX_PUBLIC_CONTEXT_ITEMS: usize = 24;
const MAX_PUBLIC_MULTI_CATEGORY_ITEMS: usize = 8;
const MAX_PUBLIC_MULTI_FALLBACK_ITEMS: usize = 3;
const MAX_PUBLIC_CROSS_CATEGORY_ITEMS: usize = 4;

fn is_singleton_category(category: &str) -> bool {
    matches!(
        category,
        "media_preferences" | "volume_preference" | "locale_preference"
    )
}

fn collect_searchable_strings(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::String(s) => {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                out.push(trimmed.to_owned());
            }
        }
        Value::Array(arr) => {
            for item in arr {
                collect_searchable_strings(item, out);
            }
        }
        Value::Object(map) => {
            for (k, v) in map {
                if k == "id" || k == "create_time" {
                    continue;
                }
                collect_searchable_strings(v, out);
            }
        }
        _ => {}
    }
}

fn public_item_search_text(category: &str, value: &Value) -> String {
    let mut parts = Vec::new();
    collect_searchable_strings(value, &mut parts);
    if category == "locale_preference" {
        if let Some(code) = value.get("locale").and_then(Value::as_str) {
            parts.push(code.to_owned());
        }
    }
    parts.join(" ")
}

fn public_item_exact_hit(category: &str, value: &Value, query_folded: &str) -> bool {
    if query_folded.is_empty() {
        return false;
    }
    let mut keys = Vec::new();
    match category {
        "device_aliases" => {
            for k in ["alias", "map"] {
                if let Some(s) = value.get(k).and_then(Value::as_str) {
                    keys.push(s);
                }
            }
        }
        "clarification_defaults" => {
            for k in ["command", "clarify"] {
                if let Some(s) = value.get(k).and_then(Value::as_str) {
                    keys.push(s);
                }
            }
        }
        "reply_preferences" => {
            if let Some(s) = value.get("text").and_then(Value::as_str) {
                keys.push(s);
            }
        }
        "media_preferences" => {
            for k in ["music_like", "music_dislike", "video_like", "video_dislike"] {
                if let Some(arr) = value.get(k).and_then(Value::as_array) {
                    for item in arr {
                        if let Some(s) = item.as_str() {
                            keys.push(s);
                        }
                    }
                }
            }
        }
        _ => {}
    }
    keys.into_iter().any(|raw| {
        let folded = crate::text_norm::fold_for_search(raw.trim());
        folded.chars().count() >= 2 && query_folded.contains(&folded)
    })
}

pub fn select_existing_shared_for_prompt(
    shared: &[SharedCategory],
    eligible_shared: &[&str],
    user_messages: &[&str],
    lang: Option<crate::lang::Lang>,
    public_forget_asserted: bool,
) -> (Value, usize, usize) {
    let mut flat: Vec<(&str, String, Value, String)> = Vec::new();
    for category in shared {
        if let Some(values) = category.value.as_array() {
            for (index, value) in values.iter().enumerate() {
                let id = value
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("c{index}"));
                let mut clean = value.clone();
                strip_id(&mut clean);
                let search_text = public_item_search_text(&category.category, &clean);
                flat.push((category.category.as_str(), id, clean, search_text));
            }
        }
    }
    let total = flat.len();
    if total == 0 {
        return (Value::Array(Vec::new()), 0, 0);
    }
    let query = user_messages.join("\n");
    let query_folded = crate::text_norm::fold_for_search(&query);
    let texts = flat.iter().map(|(_, _, _, t)| t.clone()).collect::<Vec<_>>();
    let scores = crate::retrieval::bm25_scores_for_texts_lang(&query, &texts, lang);
    let exact_hits = flat
        .iter()
        .map(|(cat, _, val, _)| public_item_exact_hit(cat, val, &query_folded))
        .collect::<Vec<_>>();

    let rank_indices = |indices: &mut Vec<usize>| {
        indices.sort_by(|&a, &b| {
            exact_hits[b]
                .cmp(&exact_hits[a])
                .then_with(|| scores[b].total_cmp(&scores[a]))
                .then_with(|| a.cmp(&b))
        });
    };

    let mut chosen = Vec::new();
    let mut seen = BTreeSet::new();
    let mut push_idx = |idx: usize| {
        if chosen.len() < MAX_PUBLIC_CONTEXT_ITEMS && seen.insert(idx) {
            chosen.push(idx);
        }
    };

    if !eligible_shared.is_empty() {
        for &eligible_cat in eligible_shared {
            let mut cat_indices = flat
                .iter()
                .enumerate()
                .filter(|(_, (cat, _, _, _))| *cat == eligible_cat)
                .map(|(idx, _)| idx)
                .collect::<Vec<_>>();
            if cat_indices.is_empty() {
                continue;
            }
            if is_singleton_category(eligible_cat) {
                for idx in cat_indices {
                    push_idx(idx);
                }
                continue;
            }
            rank_indices(&mut cat_indices);
            if cat_indices.len() <= 4 {
                for idx in cat_indices {
                    push_idx(idx);
                }
            } else {
                let lexical = cat_indices
                    .iter()
                    .copied()
                    .filter(|&idx| exact_hits[idx] || scores[idx] > 0.0)
                    .take(MAX_PUBLIC_MULTI_CATEGORY_ITEMS)
                    .collect::<Vec<_>>();
                if !lexical.is_empty() {
                    for idx in lexical {
                        push_idx(idx);
                    }
                } else {
                    for idx in cat_indices
                        .into_iter()
                        .take(MAX_PUBLIC_MULTI_FALLBACK_ITEMS)
                    {
                        push_idx(idx);
                    }
                }
            }
        }
        let mut cross_indices = flat
            .iter()
            .enumerate()
            .filter(|(idx, (cat, _, _, _))| {
                !eligible_shared.contains(cat)
                    && (exact_hits[*idx] || (public_forget_asserted && scores[*idx] > 0.0))
            })
            .map(|(idx, _)| idx)
            .collect::<Vec<_>>();
        rank_indices(&mut cross_indices);
        for idx in cross_indices.into_iter().take(MAX_PUBLIC_CROSS_CATEGORY_ITEMS) {
            push_idx(idx);
        }
    } else {
        let mut all_indices = (0..total).collect::<Vec<_>>();
        rank_indices(&mut all_indices);
        let lexical = all_indices
            .iter()
            .copied()
            .filter(|&idx| exact_hits[idx] || scores[idx] > 0.0)
            .take(MAX_PUBLIC_CONTEXT_ITEMS)
            .collect::<Vec<_>>();
        if !lexical.is_empty() {
            for idx in lexical {
                push_idx(idx);
            }
        } else {
            let mut per_cat = BTreeMap::<&str, usize>::new();
            let mut fallback_added = 0usize;
            for idx in all_indices {
                if fallback_added >= 8 {
                    break;
                }
                let count = per_cat.entry(flat[idx].0).or_insert(0);
                if *count < 2 {
                    *count += 1;
                    fallback_added += 1;
                    push_idx(idx);
                }
            }
        }
    }

    let sent = chosen.len();
    let items = chosen
        .into_iter()
        .map(|idx| {
            let (cat, id, clean, _) = &flat[idx];
            json!({"id": id, "category": cat, "value": clean})
        })
        .collect::<Vec<_>>();
    (Value::Array(items), total, sent)
}

#[derive(Default, Deserialize)]
pub(crate) struct Extraction {
    #[serde(default)]
    shared: Vec<PublicProposal>,
}

pub(crate) fn admit_detailed(
    state: &JobSnapshot,
    output: Value,
    policy: &Policy,
    public_writer: bool,
    salvage: bool,
) -> std::result::Result<MaintenanceUpdate, ValidationFailure> {
    if !public_writer {
        return Err(ValidationFailure::new(
            Error::Invalid("public_memory_agent_required"),
            "public_memory_agent_required",
            "scope",
            "public memory writes require the public writer agent",
            "Do not write shared memory from a private agent.",
            vec![],
        ));
    }
    let mut extracted: Extraction = serde_json::from_value(output).map_err(|e| {
        ValidationFailure::new(
            Error::ModelOutput,
            "invalid_schema",
            "shared",
            format!("failed to deserialize shared extraction output: {e}"),
            "Return {\"shared\": [...]} where each item has operation, category, value, id, and evidence.",
            vec![],
        )
    })?;
    if extracted.shared.len() > 16 {
        extracted.shared.truncate(16);
    }
    let users: Vec<&str> = {
        let matched: Vec<&str> = if state.job.message_seq > 0 {
            state
                .turn
                .messages
                .iter()
                .filter(|m| m.input.role == Role::User && m.seq == state.job.message_seq)
                .map(|m| m.input.content.as_str())
                .collect()
        } else {
            Vec::new()
        };
        if !matched.is_empty() {
            matched
        } else {
            state
                .turn
                .messages
                .iter()
                .filter(|m| m.input.role == Role::User)
                .map(|m| m.input.content.as_str())
                .collect()
        }
    };
    if users.is_empty() {
        return Ok(MaintenanceUpdate::default());
    }
    let mut existing: BTreeMap<String, SharedCategory> = state
        .shared
        .iter()
        .map(|m| (m.category.clone(), m.clone()))
        .collect();
    let initial_ids: BTreeMap<String, BTreeSet<String>> = state
        .shared
        .iter()
        .map(|m| {
            let ids = category_items(&m.value)
                .into_iter()
                .map(|(id, _)| id)
                .collect();
            (m.category.clone(), ids)
        })
        .collect();
    let mut reserved_ids = initial_ids.clone();
    let mut updates = Vec::new();

    for (cand_idx, mut candidate) in extracted.shared.into_iter().enumerate() {
        candidate.id = candidate.id.trim().to_owned();
        if candidate.category.trim().is_empty() && !candidate.id.is_empty() {
            if let Some(inferred_cat) = infer_category_by_id(&candidate.id, &existing) {
                candidate.category = inferred_cat;
            }
        }
        if !crate::shared::CATEGORIES.contains(&candidate.category.as_str()) {
            if candidate.operation == Operation::Delete {
                return Err(ValidationFailure::new(
                    Error::Invalid("unknown_memory_category"),
                    "unknown_memory_category",
                    format!("shared[{cand_idx}].category"),
                    format!("'{}' is not one of the 6 allowed shared categories", candidate.category),
                    "Use one of: device_aliases, clarification_defaults, media_preferences, volume_preference, locale_preference, reply_preferences, or return {\"shared\":[]} if none applies.",
                    vec![],
                ));
            }
            continue;
        }
        if candidate.evidence.trim().is_empty() && users.len() == 1 {
            candidate.evidence = users[0].to_owned();
        }
        if candidate.operation == Operation::Insert && !candidate.id.is_empty() {
            candidate.operation = Operation::Update;
        }
        let existing_items = existing
            .get(&candidate.category)
            .map(|category| category_items(&category.value))
            .unwrap_or_default();
        if matches!(candidate.operation, Operation::Update | Operation::Upsert)
            && !candidate.id.is_empty()
        {
            if let Some((_, old_val)) = existing_items
                .iter()
                .find(|(item_id, _)| item_id == &candidate.id)
            {
                if let (Some(new_obj), Some(old_obj)) =
                    (candidate.value.as_object_mut(), old_val.as_object())
                {
                    let inherit_key = match candidate.category.as_str() {
                        "device_aliases"
                            if !is_empty_json_field(new_obj.get("map"))
                                && is_empty_json_field(new_obj.get("alias")) =>
                        {
                            Some("alias")
                        }
                        "clarification_defaults"
                            if !is_empty_json_field(new_obj.get("clarify"))
                                && is_empty_json_field(new_obj.get("command")) =>
                        {
                            Some("command")
                        }
                        _ => None,
                    };
                    if let Some(key) = inherit_key {
                        if let Some(old_k) = old_obj.get(key) {
                            new_obj.insert(key.to_owned(), old_k.clone());
                        }
                    }
                }
            }
        }
        if candidate.category == "device_aliases"
            && matches!(
                candidate.operation,
                Operation::Insert | Operation::Update | Operation::Upsert
            )
        {
            fix_device_alias_direction(
                &mut candidate.value,
                &candidate.evidence,
                &users,
                &existing_items,
            );
        }
        let valid_cat_ids = existing_items
            .iter()
            .map(|(id, _)| id.clone())
            .collect::<Vec<_>>();
        let required_empty = candidate.value.is_object()
            && is_required_public_value_empty(&candidate.category, &candidate.value);
        if matches!(
            candidate.operation,
            Operation::Update | Operation::Upsert | Operation::Delete
        ) && candidate.id.is_empty()
        {
            if let Some(id) = infer_target_id(
                &candidate.category,
                &candidate.value,
                &candidate.evidence,
                &existing_items,
                candidate.operation == Operation::Delete || required_empty,
            ) {
                candidate.id = id;
            }
        }
        if matches!(candidate.operation, Operation::Update | Operation::Upsert) && required_empty {
            if !candidate.id.is_empty() && existing_items.iter().any(|(id, _)| id == &candidate.id)
            {
                candidate.operation = Operation::Delete;
                candidate.value = json!({});
            } else if existing_items.is_empty() {
                continue;
            } else if candidate.id.is_empty() {
                return Err(ValidationFailure::new(
                    Error::Invalid("delete_requires_id"),
                    "empty_update_requires_id",
                    format!("shared[{cand_idx}]"),
                    format!(
                        "category '{}' has empty/missing required value field and could not infer which existing item to delete",
                        candidate.category
                    ),
                    "Set operation='delete' with the matching id from existing_shared, or provide the full required value fields for update/insert.",
                    valid_cat_ids,
                ));
            }
        }
        if matches!(
            candidate.operation,
            Operation::Insert | Operation::Update | Operation::Upsert
        ) {
            if candidate.id.is_empty() {
                if let Some(id) = infer_update_id(&candidate.category, &candidate.value, &existing_items)
                {
                    candidate.id = id;
                    candidate.operation = Operation::Update;
                    if candidate.category == "media_preferences" {
                        if let Some(existing_val) = existing_items
                            .iter()
                            .find(|(item_id, _)| item_id == &candidate.id)
                            .map(|(_, value)| value)
                        {
                            merge_media_values(&mut candidate.value, existing_val, true);
                        }
                    }
                } else if candidate.category == "media_preferences" && !existing_items.is_empty() {
                    let combined = combine_media_items(&existing_items);
                    merge_media_values(&mut candidate.value, &combined, false);
                }
            } else if !existing_items.iter().any(|(item_id, _)| item_id == &candidate.id) {
                if let Some(id) = infer_update_id(&candidate.category, &candidate.value, &existing_items)
                {
                    candidate.id = id;
                } else {
                    candidate.id.clear();
                    candidate.operation = Operation::Insert;
                }
                if candidate.category == "media_preferences" && !existing_items.is_empty() {
                    let combined = combine_media_items(&existing_items);
                    merge_media_values(&mut candidate.value, &combined, false);
                }
            } else if candidate.category == "media_preferences" {
                let combined = combine_media_items(&existing_items);
                merge_media_values(&mut candidate.value, &combined, false);
            }
            if candidate.operation == Operation::Update && candidate.id.is_empty() {
                candidate.operation = Operation::Insert;
            }
        }
        let introduces_new_value = !is_required_public_value_empty(&candidate.category, &candidate.value)
            && existing_items
                .iter()
                .find(|(item_id, _)| item_id == &candidate.id)
                .is_none_or(|(_, old_val)| old_val != &candidate.value);
        if candidate.operation != Operation::Delete
            && candidate.value.is_object()
            && !introduces_new_value
            && single_assertion(&candidate.evidence)
            && policy.forgets(&candidate.evidence)
            && policy.forget_is_asserted(&candidate.evidence, &users)
        {
            if candidate.id.is_empty() {
                if let Some(id) = infer_target_id(
                    &candidate.category,
                    &candidate.value,
                    &candidate.evidence,
                    &existing_items,
                    true,
                ) {
                    candidate.id = id;
                }
            }
            candidate.operation = Operation::Delete;
            candidate.value = json!({});
        }
        if candidate.operation == Operation::Delete {
            if !candidate.evidence.is_empty() {
                if let Ok(restored) = restore_evidence(&candidate.evidence, &users) {
                    candidate.evidence = restored;
                }
            }
            if !policy.user_allows_delete(&users) {
                continue;
            }
            if existing_items.is_empty() {
                continue;
            }
            if candidate.id.is_empty() {
                let explicit_key_absent = match candidate.category.as_str() {
                    "device_aliases" => candidate
                        .value
                        .get("alias")
                        .and_then(Value::as_str)
                        .is_some_and(|s| !s.trim().is_empty()),
                    "clarification_defaults" => candidate
                        .value
                        .get("command")
                        .and_then(Value::as_str)
                        .is_some_and(|s| !s.trim().is_empty()),
                    _ => false,
                };
                if explicit_key_absent || salvage {
                    continue;
                }
                return Err(ValidationFailure::new(
                    Error::Invalid("delete_requires_id"),
                    "delete_requires_id",
                    format!("shared[{cand_idx}].id"),
                    format!(
                        "delete for '{}' requires an exact existing id from existing_shared",
                        candidate.category
                    ),
                    "Set id to one of the valid existing ids listed in valid_ids, or return {\"shared\":[]} if nothing matches.",
                    valid_cat_ids,
                ));
            }
            if !existing_items.iter().any(|(item_id, _)| item_id == &candidate.id) {
                if is_singleton_category(&candidate.category) && existing_items.len() == 1 {
                    candidate.id = existing_items[0].0.clone();
                } else if salvage {
                    continue;
                } else {
                    return Err(ValidationFailure::new(
                        Error::Invalid("unknown_shared_memory_id"),
                        "unknown_shared_memory_id",
                        format!("shared[{cand_idx}].id"),
                        format!(
                            "id '{}' does not exist in category '{}'",
                            candidate.id, candidate.category
                        ),
                        "Replace id with one of valid_ids from existing_shared for this category.",
                        valid_cat_ids,
                    ));
                }
            }
        } else {
            candidate.evidence = match restore_evidence(&candidate.evidence, &users) {
                Ok(restored) => restored,
                Err(_)
                    if users.len() == 1
                        && !policy.blocked_context(users[0], &users)
                        && !policy.has_any_blocked_sentence(users[0]) =>
                {
                    users[0].to_owned()
                }
                Err(error) => {
                    return Err(ValidationFailure::new(
                        error,
                        "evidence_not_verbatim",
                        format!("shared[{cand_idx}].evidence"),
                        "evidence does not match any user message text",
                        "Copy the exact supporting clause verbatim from messages[0].content.",
                        valid_cat_ids,
                    ));
                }
            };
            if !policy.admits(&candidate, &users) {
                if policy.blocked_context(&candidate.evidence, &users)
                    || !policy
                        .eligible_upserts(&[candidate.evidence.as_str()])
                        .contains(&candidate.category.as_str())
                {
                    continue;
                }
                return Err(ValidationFailure::new(
                    Error::Invalid("public_memory_requires_explicit_category"),
                    "public_memory_requires_explicit_category",
                    format!("shared[{cand_idx}]"),
                    format!(
                        "proposal for '{}' was not explicitly supported by evidence",
                        candidate.category
                    ),
                    "Ensure category and value match the user's explicit statement, or return {\"shared\":[]} if no durable shared setting was stated.",
                    valid_cat_ids,
                ));
            }
        }
        if let Err(error) = policy.canonicalize_proposal(&mut candidate) {
            return Err(ValidationFailure::new(
                error,
                "memory_schema_invalid",
                format!("shared[{cand_idx}].value"),
                format!(
                    "value failed schema validation for category '{}': {}",
                    candidate.category, candidate.value
                ),
                public_schema_fix_hint(&candidate.category),
                valid_cat_ids,
            ));
        }
        let category = candidate.category.clone();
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
                if let Some(arr) = candidate.value.as_array() {
                    crate::shared::validate_category(&candidate.category, &candidate.value)
                        .map_err(|error| {
                            ValidationFailure::new(
                                error,
                                "memory_schema_invalid",
                                format!("shared[{cand_idx}].value"),
                                format!("invalid array value for category '{}'", candidate.category),
                                public_schema_fix_hint(&candidate.category),
                                valid_cat_ids.clone(),
                            )
                        })?;
                    if arr.is_empty() {
                        continue;
                    }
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
                crate::shared::canonicalize_item_value(&mut candidate.category, &mut item)
                    .map_err(|error| {
                        ValidationFailure::new(
                            error,
                            "memory_schema_invalid",
                            format!("shared[{cand_idx}].value"),
                            format!("invalid object value for category '{}'", candidate.category),
                            public_schema_fix_hint(&candidate.category),
                            valid_cat_ids.clone(),
                        )
                    })?;
                let id = if candidate.id.is_empty() {
                    let allocated = allocate_id_excluding(&items, reserved_ids.get(&category));
                    reserved_ids
                        .entry(category.clone())
                        .or_default()
                        .insert(allocated.clone());
                    allocated
                } else {
                    reserved_ids
                        .entry(category.clone())
                        .or_default()
                        .insert(candidate.id.clone());
                    candidate.id.clone()
                };
                let position = items.iter().position(|(item_id, _)| item_id == &id);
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
                let Some(index) = items
                    .iter()
                    .position(|(item_id, _)| item_id == &candidate.id)
                else {
                    continue;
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
    let mut coalesced: Vec<SharedUpdate> = Vec::with_capacity(updates.len());
    for upd in updates {
        let existed_initially = !upd.id.is_empty()
            && initial_ids
                .get(&upd.category)
                .is_some_and(|set| set.contains(&upd.id));
        if let Some(pos) = coalesced
            .iter()
            .position(|prev| prev.category == upd.category && prev.id == upd.id)
        {
            if upd.operation == Operation::Delete && !existed_initially {
                coalesced.remove(pos);
            } else {
                coalesced[pos] = upd;
            }
        } else if upd.operation == Operation::Delete && !existed_initially {
            continue;
        } else {
            coalesced.push(upd);
        }
    }
    if coalesced.is_empty() {
        return Ok(MaintenanceUpdate::default());
    }
    Ok(MaintenanceUpdate {
        memory_extracted: true,
        shared: coalesced,
        ..Default::default()
    })
}

fn public_schema_fix_hint(category: &str) -> &'static str {
    match category {
        "device_aliases" => "Provide {\"alias\":\"...\",\"map\":\"...\"} with both non-empty, or use operation='delete' with existing id.",
        "clarification_defaults" => "Provide {\"command\":\"...\",\"clarify\":\"...\"} with both non-empty, or use operation='delete' with existing id.",
        "media_preferences" => "Provide {\"music_like\":[],\"music_dislike\":[],\"video_like\":[],\"video_dislike\":[]} with no item in both like and dislike.",
        "volume_preference" => "Provide {\"defaultVolumeCap\":\"0..100\"}, or use operation='delete' with existing id.",
        "locale_preference" => "Provide {\"locale\":\"zh-Hans|en|de|it|fr|es\"}, or use operation='delete' with existing id.",
        "reply_preferences" => "Provide {\"text\":\"...\"} non-empty, or use operation='delete' with existing id.",
        _ => "Use one of the 6 valid shared categories and match its exact value object fields.",
    }
}

fn is_empty_json_field(val: Option<&Value>) -> bool {
    match val {
        None | Some(Value::Null) => true,
        Some(Value::String(s)) => s.trim().is_empty(),
        Some(Value::Array(arr)) => arr.is_empty(),
        Some(Value::Object(obj)) => obj.is_empty(),
        _ => false,
    }
}

fn is_required_public_value_empty(category: &str, value: &Value) -> bool {
    let Some(obj) = value.as_object() else {
        return false;
    };
    match category {
        "clarification_defaults" => is_empty_json_field(obj.get("clarify")),
        "device_aliases" => is_empty_json_field(obj.get("map")),
        "volume_preference" => is_empty_json_field(obj.get("defaultVolumeCap")),
        "locale_preference" => is_empty_json_field(obj.get("locale")),
        "reply_preferences" => is_empty_json_field(obj.get("text")),
        "media_preferences" => ["music_like", "music_dislike", "video_like", "video_dislike"]
            .iter()
            .all(|k| is_empty_json_field(obj.get(*k))),
        _ => false,
    }
}

fn infer_category_by_id(id: &str, existing: &BTreeMap<String, SharedCategory>) -> Option<String> {
    let matches = existing
        .iter()
        .filter(|(_, cat)| category_items(&cat.value).iter().any(|(item_id, _)| item_id == id))
        .map(|(cat_name, _)| cat_name.clone())
        .collect::<Vec<_>>();
    (matches.len() == 1).then(|| matches[0].clone())
}

fn infer_target_id(
    category: &str,
    value: &Value,
    evidence: &str,
    items: &[(String, Value)],
    allow_singleton_fallback: bool,
) -> Option<String> {
    if let Some(id) = infer_update_id(category, value, items) {
        return Some(id);
    }
    if items.is_empty() {
        return None;
    }
    let key_field = match category {
        "device_aliases" => Some("alias"),
        "clarification_defaults" => Some("command"),
        "reply_preferences" => Some("text"),
        _ => None,
    };
    if let Some(field) = key_field {
        let ev_folded = crate::text_norm::fold_for_search(evidence);
        if !ev_folded.is_empty() {
            let matches = items
                .iter()
                .filter(|(_, item)| {
                    item.get(field)
                        .and_then(Value::as_str)
                        .map(|s| crate::text_norm::fold_for_search(s.trim()))
                        .is_some_and(|k| !k.is_empty() && ev_folded.contains(&k))
                })
                .map(|(id, _)| id.clone())
                .collect::<Vec<_>>();
            if matches.len() == 1 {
                return Some(matches[0].clone());
            }
        }
    }
    if allow_singleton_fallback && is_singleton_category(category) && items.len() == 1 {
        return Some(items[0].0.clone());
    }
    None
}

fn combine_media_items(items: &[(String, Value)]) -> Value {
    let mut combined =
        json!({"music_like":[],"music_dislike":[],"video_like":[],"video_dislike":[]});
    for (_, item) in items {
        for key in ["music_like", "music_dislike", "video_like", "video_dislike"] {
            if let Some(vals) = item.get(key).and_then(Value::as_array) {
                if let Some(dest) = combined.get_mut(key).and_then(Value::as_array_mut) {
                    for v in vals {
                        if !dest.contains(v) {
                            dest.push(v.clone());
                        }
                    }
                }
            }
        }
    }
    combined
}

fn merge_media_values(target: &mut Value, existing: &Value, additive: bool) {
    let (Some(target), Some(existing)) = (target.as_object_mut(), existing.as_object()) else {
        return;
    };
    let collect_norm = |obj: &serde_json::Map<String, Value>, key: &str| -> BTreeSet<String> {
        obj.get(key)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(|s| s.trim().to_lowercase())
            .filter(|s| !s.is_empty())
            .collect()
    };
    for (like_key, dislike_key) in [
        ("music_like", "music_dislike"),
        ("video_like", "video_dislike"),
    ] {
        let existing_like_set = collect_norm(existing, like_key);
        let existing_dislike_set = collect_norm(existing, dislike_key);
        let target_like_raw = target
            .get(like_key)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let target_dislike_raw = target
            .get(dislike_key)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let target_like_set = collect_norm(target, like_key);
        let target_dislike_set = collect_norm(target, dislike_key);

        let mut clean_target_like = Vec::new();
        let mut clean_target_dislike = Vec::new();
        for val in &target_like_raw {
            let Some(s) = val.as_str() else {
                continue;
            };
            let norm = s.trim().to_lowercase();
            let flipped_to_dislike = target_dislike_set.contains(&norm)
                && existing_like_set.contains(&norm)
                && !existing_dislike_set.contains(&norm);
            if !flipped_to_dislike {
                clean_target_like.push(Value::String(s.to_owned()));
            }
        }
        for val in &target_dislike_raw {
            let Some(s) = val.as_str() else {
                continue;
            };
            let norm = s.trim().to_lowercase();
            let flipped_to_like = target_like_set.contains(&norm)
                && existing_dislike_set.contains(&norm)
                && !existing_like_set.contains(&norm);
            if !flipped_to_like {
                clean_target_dislike.push(Value::String(s.to_owned()));
            }
        }

        let clean_like_norms: BTreeSet<String> = clean_target_like
            .iter()
            .filter_map(Value::as_str)
            .map(|s| s.trim().to_lowercase())
            .collect();
        let clean_dislike_norms: BTreeSet<String> = clean_target_dislike
            .iter()
            .filter_map(Value::as_str)
            .map(|s| s.trim().to_lowercase())
            .collect();

        for (key, clean_target, opposite_norms) in [
            (like_key, clean_target_like, &clean_dislike_norms),
            (dislike_key, clean_target_dislike, &clean_like_norms),
        ] {
            let mut merged = Vec::new();
            let mut seen = BTreeSet::new();
            if additive {
                for value in existing
                    .get(key)
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    let Some(text) = value.as_str() else {
                        continue;
                    };
                    let norm = text.trim().to_lowercase();
                    if opposite_norms.contains(&norm) {
                        continue;
                    }
                    if seen.insert(norm) {
                        merged.push(Value::String(text.to_owned()));
                    }
                }
            }
            for value in clean_target {
                let Some(text) = value.as_str() else {
                    continue;
                };
                let norm = text.trim().to_lowercase();
                if seen.insert(norm) {
                    merged.push(Value::String(text.to_owned()));
                }
            }
            target.insert(key.to_owned(), Value::Array(merged));
        }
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
    let identity_folded = crate::text_norm::fold_for_search(identity.trim());
    let matches = items
        .iter()
        .filter(|(_, item)| {
            item.get(field)
                .and_then(Value::as_str)
                .is_some_and(|existing| {
                    existing.trim() == identity.trim()
                        || (!identity_folded.is_empty()
                            && crate::text_norm::fold_for_search(existing.trim()) == identity_folded)
                })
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

fn allocate_id_excluding(
    items: &[(String, Value)],
    reserved: Option<&BTreeSet<String>>,
) -> String {
    let used: BTreeSet<&str> = items
        .iter()
        .map(|(id, _)| id.as_str())
        .chain(reserved.into_iter().flat_map(|s| s.iter().map(String::as_str)))
        .collect();
    for index in 0..10_000 {
        let candidate = format!("c{index}");
        if !used.contains(candidate.as_str()) {
            return candidate;
        }
    }
    "c-overflow".to_owned()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AliasSyntaxDirection {
    LeftIsAlias,
    RightIsAlias,
}

struct AliasDirectionRules {
    forward_between: Regex,
    forward_prefix: Regex,
    reverse_between: Regex,
    reverse_bare_jiao: Regex,
    reverse_prefix: Regex,
    spanish_llama_prefix: Regex,
    spanish_target_between: Regex,
}

fn alias_direction_rules() -> &'static AliasDirectionRules {
    static RULES: OnceLock<AliasDirectionRules> = OnceLock::new();
    RULES.get_or_init(|| AliasDirectionRules {
        forward_between: Regex::new(concat!(
            r"(?:",
            r"其实就是|指的就是|就是|指的是|是指|指代|指向|改指|更改代表为|改为代表|代表|映射到|映射成|映射为|映射的是|映射是|对应为|对应到|对应的是",
            r"|\b(?:means|refers?\s+to|stands?\s+for|maps?\s+to|is\s+mapped\s+to)\b",
            r"|\b(?:bedeutet|meint|bezeichnet|steht\s+fur|verweist\s+auf)\b",
            r"|\b(?:significa|vuol\s+dire|indica|corrisponde\s+a(?:l|llo|lla|ll['’]|i|gli|lle)?|si\s+riferisce\s+a(?:l|llo|lla|ll['’]|i|gli|lle)?|mappa\s+su)\b",
            r"|\b(?:signifie|veut\s+dire|designe|correspond\s+(?:a|au|aux)|mappe\s+sur)\b",
            r"|\b(?:quiere\s+decir|se\s+refiere\s+al?|corresponde\s+al?)\b",
            r")",
        ))
        .expect("valid forward_between regex"),
        forward_prefix: Regex::new(
            r"\b(?:bezeichnet|bedeutet|meint)\s+(?:der\s+|die\s+|das\s+)?$",
        )
        .expect("valid forward_prefix regex"),
        reverse_between: Regex::new(concat!(
            r"(?:",
            r"叫做|叫作|叫成|起个?别名叫|起个?简称叫|别名叫|简称叫|改叫|改名叫|命名为|称作|称为|就叫|也叫",
            r"|\b(?:is\s+called|known\s+as|is\s+named)\b",
            r"|\bheisst\b",
            r"|\bsi\s+chiama\b",
            r"|\bs['’]appelle\b",
            r"|\bse\s+llama\b",
            r")",
        ))
        .expect("valid reverse_between regex"),
        reverse_bare_jiao: Regex::new(r"^(?:以后|现在|全|都|统一|直接){0,2}叫$")
            .expect("valid reverse_bare_jiao regex"),
        reverse_prefix: Regex::new(concat!(
            r"(?:",
            r"\b(?:call|name)\s+(?:the\s+|that\s+|this\s+|our\s+|my\s+)?$",
            r"|\b(?:nenne|nenn|nennen\s+wir)\s+(?:bitte\s+|ab\s+sofort\s+|ab\s+jetzt\s+|kunftig\s+)?(?:das\s+|die\s+|den\s+|unser(?:e|en|es)?\s+|mein(?:e|en|es)?\s+)?$",
            r"|\b(?:chiama|chiamiamo)\s+(?:d['’]ora\s+in\s+poi\s+|da\s+oggi\s+|ora\s+)?(?:lo\s+|la\s+|il\s+|i\s+|gli\s+|le\s+|l['’]\s*)?$",
            r"|\b(?:appelle|appelons)\s+(?:desormais\s+|maintenant\s+|dorenavant\s+)?(?:le\s+|la\s+|les\s+|l['’]\s*|ce\s+|cette\s+|notre\s+|mon\s+|ma\s+)?$",
            r"|\b(?:llama|llamemos)\s+(?:a\s+partir\s+de\s+ahora\s+|desde\s+ahora\s+|ahora\s+)?(?:al\s+|a\s+la\s+|a\s+los\s+|a\s+las\s+|a\s+el\s+|a\s+)?$",
            r")",
        ))
        .expect("valid reverse_prefix regex"),
        spanish_llama_prefix: Regex::new(
            r"\b(?:llama|llamemos)\s+(?:a\s+partir\s+de\s+ahora\s+|desde\s+ahora\s+|ahora\s+)?(?:el\s+|la\s+|los\s+|las\s+)?$",
        )
        .expect("valid spanish_llama_prefix regex"),
        spanish_target_between: Regex::new(r"^(?:al|a\s+(?:el|la|los|las))$")
            .expect("valid spanish_target_between regex"),
    })
}

fn find_term_positions(haystack: &str, needle: &str) -> Vec<usize> {
    if needle.is_empty() {
        return Vec::new();
    }
    let cjk = crate::text_norm::contains_cjk(needle);
    haystack
        .match_indices(needle)
        .filter(|&(index, _)| {
            if cjk {
                return true;
            }
            let before = haystack[..index].chars().next_back();
            let after = haystack[index + needle.len()..].chars().next();
            !before.is_some_and(char::is_alphanumeric)
                && !after.is_some_and(char::is_alphanumeric)
        })
        .map(|(index, _)| index)
        .collect()
}

fn closest_non_overlapping_pair(haystack: &str, a: &str, b: &str) -> Option<(usize, usize)> {
    let a_positions = find_term_positions(haystack, a);
    let b_positions = find_term_positions(haystack, b);
    let mut best: Option<(usize, usize, usize)> = None;
    for &pa in &a_positions {
        let a_end = pa + a.len();
        for &pb in &b_positions {
            let b_end = pb + b.len();
            let gap = if a_end <= pb {
                pb - a_end
            } else if b_end <= pa {
                pa - b_end
            } else {
                continue;
            };
            if best.is_none_or(|(best_gap, _, _)| gap < best_gap) {
                best = Some((gap, pa, pb));
            }
        }
    }
    best.map(|(_, pa, pb)| (pa, pb))
}

fn detect_alias_pair_direction(
    haystack: &str,
    left_start: usize,
    left_len: usize,
    right_start: usize,
) -> Option<AliasSyntaxDirection> {
    let left_end = left_start + left_len;
    if left_end > right_start || right_start > haystack.len() {
        return None;
    }
    let prefix = &haystack[..left_start];
    let between = &haystack[left_end..right_start];
    if between.chars().count() > 32
        || between.contains(['。', '.', '!', '！', '?', '？', ';', '；', '\n'])
    {
        return None;
    }
    let rules = alias_direction_rules();
    let between_unquoted = between.trim_matches(|c: char| {
        c.is_whitespace() || matches!(c, '"' | '\'' | '“' | '”' | '‘' | '’' | '「' | '」' | '『' | '』')
    });
    if rules.reverse_between.is_match(between) || rules.reverse_bare_jiao.is_match(between_unquoted)
    {
        return Some(AliasSyntaxDirection::RightIsAlias);
    }
    let prefix_unquoted = prefix.trim_end_matches(['"', '\'', '“', '‘', '「', '『']);
    if rules.forward_between.is_match(between)
        || rules.forward_prefix.is_match(prefix_unquoted)
        || (between_unquoted.ends_with("对应")
            && !between_unquoted.contains("别名")
            && !between_unquoted.contains("简称"))
    {
        return Some(AliasSyntaxDirection::LeftIsAlias);
    }
    if rules.spanish_llama_prefix.is_match(prefix_unquoted)
        && rules.spanish_target_between.is_match(between_unquoted)
    {
        return Some(AliasSyntaxDirection::LeftIsAlias);
    }
    if !between.contains([',', '，'])
        && between.chars().count() <= 24
        && rules.reverse_prefix.is_match(prefix_unquoted)
    {
        return Some(AliasSyntaxDirection::RightIsAlias);
    }
    None
}

fn swap_alias_and_map(obj: &mut serde_json::Map<String, Value>) {
    let old_alias = obj.get("alias").cloned();
    let old_map = obj.get("map").cloned();
    if let (Some(a), Some(m)) = (old_alias, old_map) {
        obj.insert("alias".to_owned(), m);
        obj.insert("map".to_owned(), a);
    }
}

fn fix_device_alias_object(
    obj: &mut serde_json::Map<String, Value>,
    evidence: &str,
    users: &[&str],
    existing_items: &[(String, Value)],
) {
    let (Some(alias_raw), Some(map_raw)) = (
        obj.get("alias").and_then(Value::as_str).map(str::trim),
        obj.get("map").and_then(Value::as_str).map(str::trim),
    ) else {
        return;
    };
    if alias_raw.is_empty() || map_raw.is_empty() {
        return;
    }
    let alias_folded = crate::text_norm::fold_for_search(alias_raw);
    let map_folded = crate::text_norm::fold_for_search(map_raw);
    if alias_folded.is_empty() || map_folded.is_empty() || alias_folded == map_folded {
        return;
    }

    let mut syntax_dir: Option<(bool, AliasSyntaxDirection)> = None;
    let sources = std::iter::once(evidence)
        .filter(|s| !s.trim().is_empty())
        .chain(users.iter().copied());
    for source in sources {
        let hay = crate::text_norm::fold_for_search(source);
        if let Some((pos_alias, pos_map)) =
            closest_non_overlapping_pair(&hay, &alias_folded, &map_folded)
        {
            let alias_is_left = pos_alias < pos_map;
            let (left_start, left_len, right_start) = if alias_is_left {
                (pos_alias, alias_folded.len(), pos_map)
            } else {
                (pos_map, map_folded.len(), pos_alias)
            };
            if let Some(dir) = detect_alias_pair_direction(&hay, left_start, left_len, right_start)
            {
                syntax_dir = Some((alias_is_left, dir));
                break;
            }
        }
    }

    let existing_aliases: Vec<String> = existing_items
        .iter()
        .filter_map(|(_, item)| item.get("alias").and_then(Value::as_str))
        .map(|s| crate::text_norm::fold_for_search(s.trim()))
        .filter(|s| !s.is_empty())
        .collect();
    let alias_is_existing = existing_aliases.iter().any(|a| a == &alias_folded);
    let map_is_existing = existing_aliases.iter().any(|a| a == &map_folded);

    if alias_is_existing && !map_is_existing {
        return;
    }
    if map_is_existing && !alias_is_existing {
        if syntax_dir != Some((false, AliasSyntaxDirection::RightIsAlias)) {
            swap_alias_and_map(obj);
        }
        return;
    }

    if let Some((alias_is_left, dir)) = syntax_dir {
        let should_swap = matches!(
            (alias_is_left, dir),
            (false, AliasSyntaxDirection::LeftIsAlias)
                | (true, AliasSyntaxDirection::RightIsAlias)
        );
        if should_swap {
            swap_alias_and_map(obj);
        }
    }
}

fn fix_device_alias_direction(
    value: &mut Value,
    evidence: &str,
    users: &[&str],
    existing_items: &[(String, Value)],
) {
    match value {
        Value::Object(obj) => fix_device_alias_object(obj, evidence, users, existing_items),
        Value::Array(items) => {
            for item in items {
                if let Some(obj) = item.as_object_mut() {
                    fix_device_alias_object(obj, evidence, users, existing_items);
                }
            }
        }
        _ => {}
    }
}
