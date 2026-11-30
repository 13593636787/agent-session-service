//! One private change plan: summarize, deduplicate and update current memory.
use crate::{
    contract::*,
    error::{Error, Result},
    lifecycle::{forget_private_component, stable_id},
    model::Model,
    shared::{restore_evidence, Operation, Policy},
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use tokio::time::Instant;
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
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Review {
    accepted_ids: Vec<String>,
    #[serde(default)]
    rejections: Vec<Rejection>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rejection {
    id: String,
    reason: RejectionReason,
}
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum RejectionReason {
    ChangedSubject,
    UnsupportedFact,
    LostConstraint,
    WrongTarget,
    UnclearForgetScope,
}
impl RejectionReason {
    fn code(&self) -> &'static str {
        match self {
            Self::ChangedSubject => "private_change_changed_subject",
            Self::UnsupportedFact => "private_change_unsupported_fact",
            Self::LostConstraint => "private_change_lost_constraint",
            Self::WrongTarget => "private_change_wrong_target",
            Self::UnclearForgetScope => "private_change_unclear_forget_scope",
        }
    }
}
/// Keep fragments of one source assertion together without copying its original
/// paragraph into memory. Only the model's concise texts are joined, in source
/// order; profile fields and destructive updates remain independent changes.
fn coherent_changes(
    changes: Vec<Change>,
    messages: &[&str],
    policy: &Policy,
) -> Result<Vec<Change>> {
    let mut separate = Vec::new();
    let mut groups: BTreeMap<(usize, String), Vec<(usize, Change)>> = BTreeMap::new();
    for mut change in changes {
        change.evidence = restore_evidence(&change.evidence, messages)?;
        if change.operation != Operation::Upsert || !change.target_ids.is_empty() {
            separate.push(change);
            continue;
        }
        let source = messages
            .iter()
            .enumerate()
            .find_map(|(i, source)| source.find(&change.evidence).map(|position| (i, position)));
        if let (Some((i, position)), Ok(assertion)) =
            (source, policy.private_text(&change.evidence, messages))
        {
            groups
                .entry((i, assertion))
                .or_default()
                .push((position, change));
        } else {
            separate.push(change);
        }
    }
    for ((_, evidence), mut group) in groups {
        group.sort_by_key(|(position, _)| *position);
        if group.len() == 1 {
            if let Some((_, change)) = group.pop() {
                separate.push(change);
            }
            continue;
        }
        let mut texts = Vec::new();
        for (_, change) in group {
            let text = change
                .text
                .trim()
                .trim_end_matches(['。', '.', '；', ';'])
                .to_owned();
            if !texts.contains(&text) {
                texts.push(text);
            }
        }
        let text = texts.join("；");
        if text.len() > crate::memory_stages::policy()?.memory_text_bytes {
            return Err(Error::Invalid("private_assertion_requires_concise_summary"));
        }
        separate.push(Change {
            operation: Operation::Upsert,
            target_ids: vec![],
            text,
            evidence,
        });
    }
    Ok(separate)
}

fn include_cold(state: &JobSnapshot, policy: &Policy) -> bool {
    state.turn.messages.iter().any(|m| {
        m.input.role == Role::User
            && !m.memory_extracted
            && policy.forget_is_asserted(&m.input.content, &[&m.input.content])
    })
}
pub fn labels(state: &JobSnapshot, policy: &Policy) -> BTreeMap<String, String> {
    let cold = include_cold(state, policy);
    // Keep labels contiguous within the same arrays presented to the model.
    // Their resolution still uses this exact snapshot, never array offsets
    // guessed from a persisted ID or from model output.
    [
        MemoryTier::Profile,
        MemoryTier::Active,
        MemoryTier::Outdated,
    ]
    .into_iter()
    .flat_map(|tier| state.private.entries.iter().filter(move |m| m.tier == tier))
    .filter(|m| cold || m.superseded_by.is_none() && m.tier != MemoryTier::Outdated)
    .enumerate()
    .map(|(i, m)| (format!("c{i}"), m.id.clone()))
    .collect()
}
pub fn context(state: &JobSnapshot, policy: &Policy) -> Value {
    let ids = labels(state, policy)
        .into_iter()
        .map(|(label, id)| (id, label))
        .collect::<BTreeMap<_, _>>();
    let tier = |tier| {
        state
            .private
            .entries
            .iter()
            .filter(|m| m.tier == tier)
            .filter_map(|m| ids.get(&m.id).map(|id| json!({"id":id,"text":m.text})))
            .collect::<Vec<_>>()
    };
    let messages = state.turn.messages.iter().filter(|m|m.input.role != Role::Tool)
        .map(|m|json!({"role":m.input.role,"content":m.input.content,"memory_extracted":m.memory_extracted,"created_at_ms":m.created_at_ms})).collect::<Vec<_>>();
    json!({"messages":messages,"profile":tier(MemoryTier::Profile),"active":tier(MemoryTier::Active),"outdated":tier(MemoryTier::Outdated),"limits":{"memory_text_bytes":crate::memory_stages::policy().map_or(512, |p| p.memory_text_bytes),"evidence_bytes":2048,"changes":16,"target_ids":8}})
}
/// A model-selected verbatim new assertion has one unambiguous source. Recover
/// only this omitted field; paraphrases, updates and supplied invalid evidence
/// still require the model's explicit source and the ordinary strict schema.
fn recover_verbatim_evidence(state: &JobSnapshot, output: &mut Value) -> Result<()> {
    let Some(changes) = output.get_mut("private").and_then(Value::as_array_mut) else {
        return Ok(());
    };
    let limit = crate::memory_stages::policy()?.memory_text_bytes;
    for change in changes {
        if change.get("evidence").is_some()
            || change.get("operation").and_then(Value::as_str) != Some("upsert")
            || !change
                .get("target_ids")
                .and_then(Value::as_array)
                .is_some_and(Vec::is_empty)
        {
            continue;
        }
        let Some(text) = change.get("text").and_then(Value::as_str) else {
            continue;
        };
        if !text.is_empty()
            && text.len() <= limit
            && state.turn.messages.iter().any(|m| {
                m.input.role == Role::User && !m.memory_extracted && m.input.content == text
            })
        {
            change["evidence"] = Value::String(text.to_owned());
        }
    }
    Ok(())
}

pub async fn admit(
    state: &JobSnapshot,
    mut output: Value,
    policy: &Policy,
    model: &dyn Model,
    deadline: Instant,
) -> Result<MaintenanceUpdate> {
    if state.job.scope.agent_id == MASTER_AGENT {
        return Err(Error::Invalid("private_memory_agent_required"));
    }
    recover_verbatim_evidence(state, &mut output)?;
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
    let all = state
        .turn
        .messages
        .iter()
        .filter(|m| m.input.role != Role::Tool)
        .map(|m| m.input.content.as_str())
        .collect::<Vec<_>>();
    let marked = state
        .turn
        .messages
        .iter()
        .filter(|m| m.input.role == Role::User && m.memory_extracted)
        .map(|m| m.input.content.as_str())
        .collect::<Vec<_>>();
    let allowed = labels(state, policy).into_values().collect::<BTreeSet<_>>();
    let rules = crate::private_policy::rules()?;
    let mut changes = Vec::new();
    let mut reviews = Vec::new();
    let mut touched = BTreeSet::new();
    for mut change in coherent_changes(extracted.private, &all, policy)? {
        if change.evidence.is_empty()
            || change.evidence.len() > 2048
            || change.target_ids.len() > 8
            || change
                .target_ids
                .iter()
                .any(|id| !allowed.contains(id) || !touched.insert(id.clone()))
        {
            return Err(Error::ModelOutput);
        }
        if marked.iter().any(|text| text.contains(&change.evidence))
            && !users.iter().any(|text| text.contains(&change.evidence))
        {
            continue;
        }
        change.evidence = restore_evidence(&change.evidence, &all)?;
        if !policy.private_evidence(&change.evidence, &all) {
            continue;
        }
        let user_asserted = users.iter().any(|text| text.contains(&change.evidence));
        // Profile is owned by Dream. New assertions first enter active; a
        // mistaken extractor target must not retire a stable user identity.
        if change.operation == Operation::Upsert {
            change.target_ids.retain(|id| {
                !state
                    .private
                    .entries
                    .iter()
                    .any(|m| &m.id == id && m.tier == MemoryTier::Profile)
            });
        }
        // Destructive replacement requires positive support: explicit correction,
        // a recognized subject/field key, or retention of the old text in a
        // supplement. Otherwise admit the new assertion independently, preserving
        // unrelated facts even when both the proposer and reviewer confuse them.
        if change.operation == Operation::Upsert
            && !policy.explicitly_corrects(&change.evidence, &users)
        {
            let normalize = |text: &str| {
                text.chars()
                    .filter(|c| c.is_alphanumeric())
                    .collect::<String>()
            };
            change.target_ids.retain(|id| {
                let Some(old) = state.private.entries.iter().find(|m| &m.id == id) else {
                    return true;
                };
                if old.tier == MemoryTier::Profile
                    || rules
                        .fact_key(&old.text)
                        .zip(rules.fact_key(&change.text))
                        .is_some_and(|(a, b)| a == b)
                {
                    return true;
                }
                normalize(&change.text).contains(&normalize(&old.text))
            });
        }
        let previous = if change.operation == Operation::Delete {
            let mut retained = state.private.entries.clone();
            forget_private_component(&mut retained, &change.target_ids);
            state
                .private
                .entries
                .iter()
                .filter(|m| !retained.iter().any(|kept| kept.id == m.id))
                .collect::<Vec<_>>()
        } else {
            state
                .private
                .entries
                .iter()
                .filter(|m| change.target_ids.contains(&m.id))
                .collect::<Vec<_>>()
        };
        match change.operation {
            Operation::Delete => {
                if !change.text.is_empty()
                    || change.target_ids.is_empty()
                    || !user_asserted
                    || !policy.forget_is_asserted(&change.evidence, &users)
                {
                    return Err(Error::ModelOutput);
                }
            }
            Operation::Upsert => {
                if policy.from_forget_request(&change.evidence, &all) {
                    continue;
                }
                change.text = change.text.trim().to_owned();
                if change.text.is_empty()
                    || change.text.len() > crate::memory_stages::policy()?.memory_text_bytes
                    || change.text.contains('\0')
                {
                    return Err(Error::ModelOutput);
                }
                if !rules.admits(&change.text) {
                    continue;
                }
                if !user_asserted && !previous.is_empty() {
                    return Err(Error::ModelOutput);
                }
                if state.private.entries.iter().any(|m| {
                    m.superseded_by.is_none()
                        && m.tier != MemoryTier::Outdated
                        && m.text == change.text
                        && change.target_ids.iter().all(|id| id == &m.id)
                }) {
                    continue;
                }
            }
        }
        let exact = change.operation == Operation::Upsert
            && previous.is_empty()
            && policy
                .private_text(&change.evidence, &all)
                .is_ok_and(|source| {
                    source.trim_end_matches(['。', '.'])
                        == change.text.trim_end_matches(['。', '.'])
                });
        if !exact {
            reviews.push(json!({"id":format!("p{}",changes.len()),"operation":change.operation,"text":change.text,"evidence":change.evidence,"previous":previous.iter().map(|m|json!({"text":m.text,"tier":m.tier})).collect::<Vec<_>>()}));
        }
        changes.push((change, user_asserted));
    }
    if !reviews.is_empty() {
        let output = crate::memory_stages::call(
            model,
            "private_change_verify",
            json!({"messages":context(state,policy)["messages"],"changes":reviews}),
            deadline,
        )
        .await?;
        let review: Review = serde_json::from_value(output)?;
        let actual = review
            .accepted_ids
            .iter()
            .map(String::as_str)
            .collect::<BTreeSet<_>>();
        let expected = reviews
            .iter()
            .filter_map(|v| v["id"].as_str())
            .collect::<BTreeSet<_>>();
        let mut rejected = BTreeSet::new();
        if review.rejections.len() > expected.len()
            || actual.len() != review.accepted_ids.len()
            || !actual.is_subset(&expected)
            || review.rejections.iter().any(|r| {
                !expected.contains(r.id.as_str())
                    || actual.contains(r.id.as_str())
                    || !rejected.insert(r.id.as_str())
            })
        {
            return Err(Error::ModelOutput);
        }
        if actual != expected {
            return Err(Error::Invalid(
                review
                    .rejections
                    .first()
                    .map_or("private_change_not_supported", |r| r.reason.code()),
            ));
        }
    }
    let mut private = state.private.clone();
    for (change, user_asserted) in changes {
        if change.operation == Operation::Delete {
            forget_private_component(&mut private.entries, &change.target_ids);
            continue;
        }
        let existing_id = private
            .entries
            .iter()
            .find(|m| {
                m.superseded_by.is_none() && m.tier != MemoryTier::Outdated && m.text == change.text
            })
            .map(|m| m.id.clone());
        let id = existing_id.clone().unwrap_or_else(|| {
            stable_id(&[
                &state.job.scope.owner_id,
                &state.job.scope.home_id,
                &state.job.scope.agent_id,
                &state.job.scope.thread_id,
                &state.job.turn_id,
                &change.text,
            ])
        });
        let previous = private
            .entries
            .iter()
            .filter(|m| change.target_ids.contains(&m.id))
            .cloned()
            .collect::<Vec<_>>();
        let mut usage = MemoryUsage::default();
        if !previous.is_empty() {
            usage.access_count = previous
                .iter()
                .map(|m| m.usage.access_count)
                .max()
                .unwrap_or(1);
            usage.recall_count = previous
                .iter()
                .map(|m| m.usage.recall_count)
                .max()
                .unwrap_or(0);
            usage.last_recalled_at_ms = previous
                .iter()
                .filter_map(|m| m.usage.last_recalled_at_ms)
                .max();
        }
        for old in &mut private.entries {
            if old.id != id && change.target_ids.contains(&old.id) {
                old.tier = MemoryTier::Outdated;
                old.superseded_by = Some(id.clone());
                old.usage.cold_since_ms.get_or_insert(now_ms());
            }
        }
        if let Some(existing) = private
            .entries
            .iter_mut()
            .find(|m| Some(&m.id) == existing_id.as_ref())
        {
            existing.usage.access_count = existing.usage.access_count.max(usage.access_count);
            existing.usage.recall_count = existing.usage.recall_count.max(usage.recall_count);
            existing.usage.last_recalled_at_ms = existing
                .usage
                .last_recalled_at_ms
                .max(usage.last_recalled_at_ms);
            existing.last_accessed_at_ms = now_ms();
            continue;
        }
        private.entries.push(MemoryEntry {
            id,
            text: change.text,
            evidence: change.evidence,
            tier: MemoryTier::Active,
            created_at_ms: state.turn.completed_at_ms,
            updated_at_ms: state.turn.completed_at_ms,
            last_accessed_at_ms: now_ms(),
            source_thread_id: state.job.scope.thread_id.clone(),
            source_turn_id: state.job.turn_id.clone(),
            user_asserted,
            superseded_by: None,
            usage,
        });
    }
    let changed = private.entries != state.private.entries;
    if changed {
        private.changes_since_review = private.changes_since_review.saturating_add(1);
    }
    Ok(MaintenanceUpdate {
        dream_cursor: None,
        memory_extracted: changed,
        private: changed.then_some(private),
        shared: vec![],
        summary: None,
    })
}
