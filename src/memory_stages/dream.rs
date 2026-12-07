//! One independent consolidation proposal over existing memory and cursor-bounded dialogue.
use super::*;
use crate::{contract::*, model};
use serde_json::{json, Value};
use std::collections::BTreeSet;

#[derive(Default, Deserialize)]
struct Proposal {
    #[serde(default)]
    triggers: Vec<TriggerUpdate>,
    #[serde(default)]
    merges: Vec<Merge>,
    #[serde(default)]
    deletes: Vec<Deletion>,
}
#[derive(Default, Deserialize)]
struct TriggerUpdate {
    #[serde(default)]
    id: String,
    #[serde(default)]
    recall_triggers: Vec<String>,
}
#[derive(Default, Deserialize)]
struct Merge {
    #[serde(default)]
    source_ids: Vec<String>,
    #[serde(default)]
    text: String,
    #[serde(default)]
    recall_triggers: Vec<String>,
}
#[derive(Default, Deserialize)]
struct Deletion {
    #[serde(default)]
    id: String,
    #[serde(default)]
    evidence_seqs: Vec<i64>,
    #[serde(default)]
    replacement_id: Option<String>,
}
fn index(id: &str, len: usize) -> Result<usize> {
    id.strip_prefix('c')
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|i| *i < len && id == format!("c{i}"))
        .ok_or(Error::ModelOutput)
}
pub fn input(state: &JobSnapshot) -> Value {
    json!({"lang":turn_lang(&state.turn),"dialogue":state.dream.messages,"memory":state.private.entries.iter().enumerate().map(|(i,m)|json!({"id":format!("c{i}"),"text":m.text,"recall_triggers":m.recall_triggers,"validity_date":m.validity_date,"create_time":m.create_time,"updated_at_ms":m.updated_at_ms})).collect::<Vec<_>>(),
        "limits":{"memory_text_bytes":MEMORY_TEXT_BYTES,"recall_trigger_items":RECALL_TRIGGER_ITEMS,"recall_trigger_bytes":RECALL_TRIGGER_BYTES,"recall_trigger_text_bytes":RECALL_TRIGGER_TEXT_BYTES,"triggers":32,"merges":16,"deletes":32,"sources_per_merge":8},"cursor":{"after_seq":state.dream.after_seq,"through_seq":state.dream.end_seq}})
}
pub async fn maintain(
    model: &dyn Model,
    state: &JobSnapshot,
    deadline: Instant,
) -> Result<MaintenanceUpdate> {
    maintain_with_role(
        model,
        state,
        deadline,
        state.job.scope.agent_id == DEFAULT_PUBLIC_AGENT,
    )
    .await
}
pub async fn maintain_with_role(
    model: &dyn Model,
    state: &JobSnapshot,
    deadline: Instant,
    public_writer: bool,
) -> Result<MaintenanceUpdate> {
    if public_writer || state.job.kind != "dream" {
        return Err(Error::Invalid("private_dream_required"));
    }
    let mut private = state.private.clone();
    if !private.entries.is_empty() && !state.dream.messages.is_empty() {
        let original_input = input(state);
        let mut conversation = model::start_conversation(&original_input);
        let mut applied = None;
        let mut latest_rejection: Option<Value> = None;
        let mut last_error = None;
        for attempt in 0..=2 {
            let mut request = original_input.clone();
            if attempt > 0 {
                request["latest_rejection"] = latest_rejection.clone().unwrap_or(Value::Null);
                request["correction"] = json!("上次 dream 输出未通过整理校验。结合此前完整对话修正 JSON 结构与 ID，只输出一个包含 triggers、merges、deletes 的对象；不得编造证据或删除未支持的记忆。");
                request = model::with_conversation(request, &conversation);
            }
            let output = match call(model, "dream_consolidate", request, deadline).await {
                Ok(output) => output,
                Err(error) => return Err(error),
            };
            let normalized = model::normalize_output("dream_consolidate", output.clone());
            match apply(state, normalized, now_ms()) {
                Ok(result) => {
                    applied = Some(result);
                    break;
                }
                Err(error) => {
                    let diagnostic = json!({
                        "original_error": error.to_string(),
                        "original_output": output,
                        "attempt": attempt,
                        "repair_hint": "将错放于 triggers、merges、deletes 数组中的根结构移至顶层；ID 和 evidence_seqs 必须来自输入。",
                    });
                    latest_rejection = Some(diagnostic.clone());
                    model::append_correction(&mut conversation, &output, &diagnostic)?;
                    last_error = Some(error);
                }
            }
        }
        private = applied.ok_or_else(|| last_error.unwrap_or(Error::ModelOutput))?;
    }
    if state.dream.end_seq == state.dream.through_seq {
        // A paged Dream has not finished reviewing the cursor window yet.
        // Keep the gate closed until its final page commits.
        private.changes_since_review = 0;
    }
    Ok(MaintenanceUpdate {
        private: (private.entries != state.private.entries
            || state.private.changes_since_review != 0)
            .then_some(private),
        dream_cursor: Some(state.dream.end_seq),
        ..Default::default()
    })
}
pub fn apply(state: &JobSnapshot, output: Value, now: i64) -> Result<MemorySnapshot> {
    let plan: Proposal = serde_json::from_value(output)?;
    if plan.triggers.len() > 32 || plan.merges.len() > 16 || plan.deletes.len() > 32 {
        return Err(Error::ModelOutput);
    }
    let entries = &state.private.entries;
    let mut touched = BTreeSet::new();
    let mut reserved = BTreeSet::new();
    let mut deleted = BTreeSet::new();
    let mut replacements = Vec::new();
    let mut required_survivors = BTreeSet::new();
    let policy = crate::shared::Policy::defaults()?;
    let mut trigger_updates = Vec::with_capacity(plan.triggers.len());
    for update in plan.triggers {
        let i = index(&update.id, entries.len())?;
        if update.recall_triggers.len() > RECALL_TRIGGER_ITEMS || !reserved.insert(i) {
            return Err(Error::ModelOutput);
        }
        trigger_updates.push((entries[i].id.clone(), update.recall_triggers));
    }
    for deletion in plan.deletes {
        let i = index(&deletion.id, entries.len())?;
        if reserved.contains(&i) || deletion.evidence_seqs.len() > 8 {
            return Err(Error::ModelOutput);
        }
        let mut seqs = BTreeSet::new();
        let mut valid_evidence = true;
        for seq in &deletion.evidence_seqs {
            if !seqs.insert(seq)
                || !state
                    .dream
                    .messages
                    .iter()
                    .any(|m| m.seq == *seq && m.role == Role::User)
            {
                valid_evidence = false;
                break;
            }
        }
        if !valid_evidence {
            tracing::debug!(
                stage = "dream_delete_skipped",
                reason = "invalid_evidence_seqs",
                id = %deletion.id
            );
            continue;
        }
        let replacement = deletion
            .replacement_id
            .as_ref()
            .map(|other| index(other, entries.len()))
            .transpose()?;
        if replacement == Some(i) {
            return Err(Error::ModelOutput);
        }
        let anchored = |text: &str| crate::retrieval::has_partition_anchor(text, entries, i);
        let evidence_support = state.dream.messages.iter().any(|m| {
            deletion.evidence_seqs.contains(&m.seq)
                && !(m.thread_id == entries[i].source_thread_id
                    && m.turn_id == entries[i].source_turn_id)
                && anchored(&m.content)
        });
        let replacement_support = replacement.is_some_and(|r| anchored(&entries[r].text));
        // Unsupported destructive suggestions (including missing evidence_seqs/replacement_id) are no-ops.
        if !evidence_support && !replacement_support {
            continue;
        }
        reserved.insert(i);
        touched.insert(i);
        deleted.insert(i);
        if let Some(r) = replacement {
            required_survivors.insert(r);
        }
    }
    for merge in plan.merges {
        if merge.source_ids.len() == 1 {
            // A model sometimes represents an update as a one-source merge.
            // There is nothing to consolidate, so ignore this compatible no-op.
            continue;
        }
        if !(2..=8).contains(&merge.source_ids.len()) {
            return Err(Error::ModelOutput);
        }
        let source_indices = merge
            .source_ids
            .iter()
            .map(|id| index(id, entries.len()))
            .collect::<Result<Vec<_>>>()?;
        if source_indices.iter().any(|index| deleted.contains(index)) {
            // Deletion is authoritative. Ignore the whole conflicting merge item;
            // deleting only one source from a multi-source consolidation would
            // otherwise persist a half-produced summary.
            continue;
        }
        if merge.text.trim().is_empty()
            || merge.text.contains('\0')
            || policy.contains_credentials(&merge.text)
        {
            return Err(Error::ModelOutput);
        }
        let mut unique_sources = BTreeSet::new();
        if source_indices
            .iter()
            .any(|i| !unique_sources.insert(*i) || reserved.contains(i) || touched.contains(i))
        {
            return Err(Error::ModelOutput);
        }
        let sources: Vec<&MemoryEntry> = source_indices.iter().map(|&i| &entries[i]).collect();
        if merge.text.len() >= sources.iter().map(|m| m.text.len() + 1).sum::<usize>() {
            tracing::debug!(
                stage = "dream_merge_skipped",
                reason = "not_concise",
                merged_bytes = merge.text.len()
            );
            continue;
        }
        for &i in &source_indices {
            reserved.insert(i);
            touched.insert(i);
        }
        let best =
            crate::memory::strongest(sources.iter().copied(), now).ok_or(Error::ModelOutput)?;
        // Copy count AND access time from the same winning source, never independently maximize them.
        let mut item = best.clone();
        let mut ids = sources.iter().map(|m| m.id.as_str()).collect::<Vec<_>>();
        ids.sort();
        item.id = crate::lifecycle::stable_id(&["merge", &ids.join(":"), &merge.text]);
        item.text = merge.text.trim().into();
        item.validity_date = sources
            .iter()
            .map(|m| m.validity_date.as_str())
            .max()
            .unwrap_or_default()
            .to_owned();
        let mut proposed = merge.recall_triggers;
        for source in &sources {
            proposed.extend(source.recall_triggers.iter().cloned());
        }
        item.recall_triggers = crate::retrieval::sanitize_triggers(&item.text, &proposed);
        item.evidence = sources
            .iter()
            .map(|m| format!("{}\n{}", m.text, m.evidence))
            .collect::<Vec<_>>()
            .join("\n");
        // Keep the selected source's creation time too: legacy never-accessed
        // rows use it as the effective access baseline in score().
        item.updated_at_ms = sources
            .iter()
            .map(|m| m.updated_at_ms)
            .max()
            .ok_or(Error::ModelOutput)?;
        replacements.push(item);
    }
    if !required_survivors.is_disjoint(&touched) {
        return Err(Error::Invalid("dream_replacement_removed"));
    }
    let mut result = state.private.clone();
    result.entries = entries
        .iter()
        .enumerate()
        .filter(|(i, _)| !touched.contains(i))
        .map(|(_, m)| m.clone())
        .collect();
    result.entries.extend(replacements);
    for (id, proposed) in trigger_updates {
        let entry = result
            .entries
            .iter_mut()
            .find(|entry| entry.id == id)
            .ok_or(Error::ModelOutput)?;
        // An explicit empty list clears stale trigger metadata. Non-empty
        // proposals must be new relative to the final text and are bounded for
        // size, duplicates and control characters.
        entry.recall_triggers = crate::retrieval::sanitize_triggers(&entry.text, &proposed);
    }
    for entry in &mut result.entries {
        entry.recall_triggers =
            crate::retrieval::sanitize_triggers(&entry.text, &entry.recall_triggers);
    }
    crate::memory::enforce_at(&mut result, now);
    Ok(result)
}
