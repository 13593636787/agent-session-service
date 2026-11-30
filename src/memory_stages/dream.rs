//! One independent consolidation proposal over existing memory and cursor-bounded dialogue.
use super::*;
use crate::contract::*;
use serde_json::json;
use std::collections::BTreeSet;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Proposal {
    merges: Vec<Merge>,
    deletes: Vec<Deletion>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Merge {
    source_ids: Vec<String>,
    text: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Deletion {
    id: String,
    evidence_seqs: Vec<i64>,
    replacement_id: Option<String>,
}
fn index(id: &str, len: usize) -> Result<usize> {
    id.strip_prefix('c')
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|i| *i < len && id == format!("c{i}"))
        .ok_or(Error::ModelOutput)
}
pub fn input(state: &JobSnapshot) -> Value {
    json!({"dialogue":state.dream.messages,"memory":state.private.entries.iter().enumerate().map(|(i,m)|json!({"id":format!("c{i}"),"text":m.text,"updated_at_ms":m.updated_at_ms})).collect::<Vec<_>>(),
        "limits":{"memory_text_bytes":MEMORY_TEXT_BYTES,"merges":16,"deletes":32,"sources_per_merge":8},"cursor":{"after_seq":state.dream.after_seq,"through_seq":state.dream.end_seq}})
}
pub async fn maintain(
    model: &dyn Model,
    state: &JobSnapshot,
    deadline: Instant,
) -> Result<MaintenanceUpdate> {
    if state.job.scope.agent_id == MASTER_AGENT || state.job.kind != "dream" {
        return Err(Error::Invalid("private_dream_required"));
    }
    let mut private = state.private.clone();
    if !private.entries.is_empty() && !state.dream.messages.is_empty() {
        let output = call(model, "dream_consolidate", input(state), deadline).await?;
        private = apply(state, output, now_ms())?;
    }
    private.changes_since_review = 0;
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
    if plan.merges.len() > 16 || plan.deletes.len() > 32 {
        return Err(Error::ModelOutput);
    }
    let entries = &state.private.entries;
    let mut touched = BTreeSet::new();
    let mut reserved = BTreeSet::new();
    let mut replacements = Vec::new();
    let mut required_survivors = BTreeSet::new();
    let policy = crate::shared::Policy::defaults()?;
    for deletion in plan.deletes {
        let i = index(&deletion.id, entries.len())?;
        if !reserved.insert(i) || deletion.evidence_seqs.len() > 8 {
            return Err(Error::ModelOutput);
        }
        let mut seqs = BTreeSet::new();
        for seq in &deletion.evidence_seqs {
            if !seqs.insert(seq)
                || !state
                    .dream
                    .messages
                    .iter()
                    .any(|m| m.seq == *seq && m.role == Role::User)
            {
                return Err(Error::Invalid("dream_delete_evidence"));
            }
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
        if deletion.evidence_seqs.is_empty() && deletion.replacement_id.is_none() {
            return Err(Error::Invalid("dream_delete_requires_evidence"));
        }
        // A valid seq is not sufficient authorization to erase an unrelated or
        // just-updated fact. Unsupported destructive suggestions are no-ops.
        if !evidence_support && !replacement_support {
            continue;
        }
        touched.insert(i);
        if let Some(r) = replacement {
            required_survivors.insert(r);
        }
    }
    for merge in plan.merges {
        if !(2..=8).contains(&merge.source_ids.len())
            || merge.text.trim().is_empty()
            || merge.text.len() > MEMORY_TEXT_BYTES
            || merge.text.contains('\0')
            || policy.contains_credentials(&merge.text)
        {
            return Err(Error::ModelOutput);
        }
        let mut sources = Vec::new();
        for id in &merge.source_ids {
            let i = index(id, entries.len())?;
            if !reserved.insert(i) || !touched.insert(i) {
                return Err(Error::ModelOutput);
            }
            sources.push(&entries[i]);
        }
        if merge.text.len() >= sources.iter().map(|m| m.text.len() + 1).sum::<usize>() {
            return Err(Error::Invalid("dream_merge_not_concise"));
        }
        let best =
            crate::memory::strongest(sources.iter().copied(), now).ok_or(Error::ModelOutput)?;
        // Copy count AND access time from the same winning source, never independently maximize them.
        let mut item = best.clone();
        let mut ids = sources.iter().map(|m| m.id.as_str()).collect::<Vec<_>>();
        ids.sort();
        item.id = crate::lifecycle::stable_id(&["merge", &ids.join(":"), &merge.text]);
        item.text = merge.text.trim().into();
        item.evidence = sources
            .iter()
            .map(|m| m.text.as_str())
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
    crate::memory::enforce_at(&mut result, now);
    Ok(result)
}
