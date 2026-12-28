use super::*;
use crate::{contract::*, extraction::ValidationFailure, model};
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
pub const DREAM_RECENT_CHANGED_CAP: usize = 10;
pub const DREAM_BM25_CANDIDATES: usize = 25;
pub const DREAM_SCORE_CANDIDATES: usize = 5;
pub const DREAM_MAX_CANDIDATES: usize = DREAM_BM25_CANDIDATES + DREAM_SCORE_CANDIDATES;
pub const DREAM_MEMORY_TOKEN_BUDGET: u32 = 1300;
pub const DREAM_DIALOGUE_TOKEN_BUDGET: u32 = 450;
const DREAM_KV_PREVIEW_BYTES: usize = 512;

fn truncate_kv_preview(text: &str) -> String {
    if text.len() <= DREAM_KV_PREVIEW_BYTES {
        return text.to_owned();
    }
    let mut end = DREAM_KV_PREVIEW_BYTES.saturating_sub(3);
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &text[..end])
}

fn active_memory_indices_as_of(entries: &[MemoryEntry], today: chrono::NaiveDate) -> Vec<usize> {
    entries
        .iter()
        .enumerate()
        .filter(|(_, m)| {
            crate::dates::validity_expired(&m.validity_date, today).is_ok_and(|expired| !expired)
        })
        .map(|(idx, _)| idx)
        .collect()
}

pub fn filter_dialogue_messages(messages: &[DreamDialogueMessage]) -> Vec<DreamDialogueMessage> {
    let private_policy = crate::private_policy::rules().ok();
    let shared_policy = crate::shared::Policy::default_cached().ok();
    messages
        .iter()
        .filter(|m| m.role == Role::User)
        .filter(|m| {
            !private_policy
                .as_ref()
                .is_some_and(|p| p.no_information(&m.content))
        })
        .filter(|m| {
            !shared_policy
                .as_ref()
                .is_some_and(|p| p.contains_credentials(&m.content))
        })
        .cloned()
        .collect()
}

fn changed_since_last_dream_indices(
    active_indices: &[usize],
    entries: &[MemoryEntry],
    last_dream_at_ms: i64,
    changes_since_review: u32,
) -> Vec<usize> {
    let mut changed = if last_dream_at_ms > 0 {
        active_indices
            .iter()
            .copied()
            .filter(|&idx| {
                let m = &entries[idx];
                (!m.is_kv_entry() || m.recall_triggers.len() < 2)
                    && (m.updated_at_ms > last_dream_at_ms || m.created_at_ms > last_dream_at_ms)
            })
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    let cap = if !changed.is_empty() {
        DREAM_RECENT_CHANGED_CAP
    } else {
        changed = active_indices
            .iter()
            .copied()
            .filter(|&idx| !entries[idx].is_kv_entry() || entries[idx].recall_triggers.len() < 2)
            .collect();
        if changed.is_empty() {
            changed = active_indices.to_vec();
        }
        (changes_since_review as usize).clamp(5, DREAM_RECENT_CHANGED_CAP.max(5))
    };
    changed.sort_by(|&a, &b| {
        let ta = entries[a].updated_at_ms.max(entries[a].created_at_ms);
        let tb = entries[b].updated_at_ms.max(entries[b].created_at_ms);
        entries[a]
            .is_kv_entry()
            .cmp(&entries[b].is_kv_entry())
            .then_with(|| tb.cmp(&ta))
            .then_with(|| b.cmp(&a))
    });
    changed.truncate(cap);
    changed
}

fn dream_memory_item_json(pos: usize, m: &MemoryEntry) -> Value {
    let mut obj = serde_json::Map::new();
    obj.insert("id".into(), Value::String(format!("c{pos}")));
    let display_text = if m.text.len() > MEMORY_TEXT_BYTES {
        truncate_kv_preview(&m.text)
    } else {
        m.text.clone()
    };
    obj.insert("text".into(), Value::String(display_text));
    obj.insert("recall_triggers".into(), json!(m.recall_triggers));
    if !m.validity_date.is_empty() {
        obj.insert("validity_date".into(), Value::String(m.validity_date.clone()));
    }
    if m.is_kv_entry() {
        obj.insert("read_only".into(), Value::Bool(true));
    }
    obj.insert("create_time".into(), Value::String(m.create_time.clone()));
    obj.insert("updated_at_ms".into(), json!(m.updated_at_ms));
    Value::Object(obj)
}

fn dream_dialogue_item_json(m: &DreamDialogueMessage) -> Value {
    json!({
        "seq": m.seq,
        "role": m.role,
        "content": m.content,
    })
}

fn dream_memory_item_tokens(pos: usize, m: &MemoryEntry) -> u32 {
    let serialized = serde_json::to_string(&dream_memory_item_json(pos, m)).unwrap_or_default();
    crate::model::estimate_tokens(&serialized).saturating_add(1)
}

fn cap_indices_by_token_budget(
    ordered: &[usize],
    entries: &[MemoryEntry],
    token_budget: u32,
    max_candidates: usize,
) -> (Vec<usize>, u32) {
    let mut kept = Vec::with_capacity(ordered.len().min(max_candidates));
    let mut used_tokens = 0u32;
    for &idx in ordered {
        if kept.len() >= max_candidates {
            break;
        }
        let item_tokens = dream_memory_item_tokens(kept.len(), &entries[idx]);
        if !kept.is_empty() && used_tokens.saturating_add(item_tokens) > token_budget {
            continue;
        }
        used_tokens = used_tokens.saturating_add(item_tokens);
        kept.push(idx);
    }
    (kept, used_tokens)
}

fn cap_dialogue_by_token_budget(
    messages: Vec<DreamDialogueMessage>,
    token_budget: u32,
) -> (Vec<DreamDialogueMessage>, u32, bool) {
    if messages.is_empty() {
        return (messages, 0, false);
    }
    let msg_tokens = |m: &DreamDialogueMessage| -> u32 {
        let serialized = serde_json::to_string(&dream_dialogue_item_json(m)).unwrap_or_default();
        crate::model::estimate_tokens(&serialized).saturating_add(1)
    };
    let total: u32 = messages.iter().map(msg_tokens).sum();
    if total <= token_budget {
        return (messages, total, false);
    }
    let mut kept = Vec::new();
    let mut used = 0u32;
    let mut truncated = false;
    for mut m in messages {
        let t = msg_tokens(&m);
        if kept.is_empty() && t > token_budget {
            let target_bytes =
                ((token_budget as usize).saturating_mul(2)).clamp(128, m.content.len());
            let mut end = target_bytes.min(m.content.len());
            while end > 0 && !m.content.is_char_boundary(end) {
                end -= 1;
            }
            m.content.truncate(end);
            let trimmed_t = msg_tokens(&m);
            used = used.saturating_add(trimmed_t);
            kept.push(m);
            continue;
        }
        if used.saturating_add(t) > token_budget {
            truncated = true;
            break;
        }
        used = used.saturating_add(t);
        kept.push(m);
    }
    (kept, used, truncated)
}

fn select_dream_indices_as_of(
    state: &JobSnapshot,
    today: chrono::NaiveDate,
    now: i64,
    filtered_dialogue: &[DreamDialogueMessage],
) -> (usize, Vec<usize>, Vec<usize>, u32) {
    let entries = &state.private.entries;
    let active_indices = active_memory_indices_as_of(entries, today);
    let active_total = active_indices.len();
    let effective_total = state.private.total_entries.max(active_total);
    let corpus_size = state.private.partial.then_some(effective_total);
    let changed_indices = changed_since_last_dream_indices(
        &active_indices,
        entries,
        state.dream.last_dream_at_ms,
        state.private.changes_since_review,
    );
    if effective_total <= DREAM_MAX_CANDIDATES {
        let direct_tokens: u32 = active_indices
            .iter()
            .enumerate()
            .map(|(pos, &idx)| dream_memory_item_tokens(pos, &entries[idx]))
            .sum();
        if direct_tokens <= DREAM_MEMORY_TOKEN_BUDGET {
            return (effective_total, changed_indices, active_indices, direct_tokens);
        }
    }
    let mut query_parts = Vec::new();
    for &idx in &changed_indices {
        let m = &entries[idx];
        query_parts.push(m.text.as_str());
        for trigger in &m.recall_triggers {
            query_parts.push(trigger.as_str());
        }
    }
    for msg in filtered_dialogue {
        query_parts.push(msg.content.as_str());
    }
    let query = query_parts.join("\n");
    let active_entries = active_indices
        .iter()
        .map(|&idx| entries[idx].clone())
        .collect::<Vec<_>>();
    let lang = crate::lang::Lang::parse(dream_lang(state));
    let bm25_scores = crate::retrieval::bm25f_scores_for_lang_with_corpus(
        &query,
        &active_entries,
        lang,
        corpus_size,
    );

    let mut ordered = Vec::with_capacity(DREAM_MAX_CANDIDATES);
    let mut seen = BTreeSet::new();
    for &idx in &changed_indices {
        if ordered.len() < DREAM_BM25_CANDIDATES && seen.insert(idx) {
            ordered.push(idx);
        }
    }
    let mut bm25_ranked = active_indices
        .iter()
        .enumerate()
        .filter(|&(pos, idx)| bm25_scores[pos] > 0.0 && !seen.contains(idx))
        .map(|(pos, &idx)| (idx, bm25_scores[pos]))
        .collect::<Vec<_>>();
    bm25_ranked.sort_by(|&(ia, sa), &(ib, sb)| {
        sb.total_cmp(&sa)
            .then_with(|| crate::memory::compare(&entries[ib], &entries[ia], now))
            .then_with(|| entries[ia].id.cmp(&entries[ib].id))
    });
    for (idx, _) in bm25_ranked {
        if ordered.len() >= DREAM_BM25_CANDIDATES {
            break;
        }
        if seen.insert(idx) {
            ordered.push(idx);
        }
    }
    let mut remaining = active_indices
        .iter()
        .copied()
        .filter(|&idx| {
            !seen.contains(&idx)
                && (!entries[idx].is_kv_entry()
                    || entries[idx].recall_triggers.len() < RECALL_TRIGGER_ITEMS)
        })
        .collect::<Vec<_>>();
    remaining.sort_by(|&a, &b| {
        entries[b]
            .recall_triggers
            .is_empty()
            .cmp(&entries[a].recall_triggers.is_empty())
            .then_with(|| {
                entries[a]
                    .usage
                    .last_reviewed_at_ms
                    .unwrap_or(0)
                    .cmp(&entries[b].usage.last_reviewed_at_ms.unwrap_or(0))
            })
            .then_with(|| entries[a].created_at_ms.cmp(&entries[b].created_at_ms))
            .then_with(|| entries[a].id.cmp(&entries[b].id))
    });
    let fill = DREAM_SCORE_CANDIDATES.min(remaining.len());
    ordered.extend(remaining.into_iter().take(fill));
    let (selected, used_tokens) =
        cap_indices_by_token_budget(&ordered, entries, DREAM_MEMORY_TOKEN_BUDGET, DREAM_MAX_CANDIDATES);
    (effective_total, changed_indices, selected, used_tokens)
}
fn valid_memory_labels(active_indices: &[usize]) -> Vec<String> {
    (0..active_indices.len()).map(|i| format!("c{i}")).collect()
}
fn index_with_diagnostic(
    id: &str,
    active_indices: &[usize],
    location: String,
    dialogue_seqs: &[i64],
) -> std::result::Result<usize, ValidationFailure> {
    let valid_ids = valid_memory_labels(active_indices);
    if let Some(pos) = id
        .strip_prefix('c')
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|i| *i < active_indices.len() && id == format!("c{i}"))
    {
        return Ok(active_indices[pos]);
    }
    let is_seq = id
        .trim()
        .parse::<i64>()
        .ok()
        .is_some_and(|n| dialogue_seqs.contains(&n));
    let problem = if is_seq {
        format!(
            "'{id}' is a dialogue seq number, not a memory id; memory ids are c0..c{}",
            active_indices.len().saturating_sub(1)
        )
    } else {
        format!(
            "'{id}' is not a valid memory id; valid ids are c0..c{}",
            active_indices.len().saturating_sub(1)
        )
    };
    let how_to_fix = if is_seq {
        "Never put dialogue seq integers in id, source_ids, or replacement_id. Use only memory IDs (c0..cN) from the memory list; put dialogue seq integers only inside deletes[*].evidence_seqs."
    } else {
        "Replace this ID with a valid memory ID from valid_ids (c0..cN), or remove the entry if no matching memory exists."
    };
    Err(ValidationFailure::new(
        Error::ModelOutput,
        if is_seq {
            "dialogue_seq_used_as_memory_id"
        } else {
            "invalid_memory_id"
        },
        location,
        problem,
        how_to_fix,
        valid_ids,
    ))
}
fn dream_lang(state: &JobSnapshot) -> &'static str {
    if let Some(m) = state
        .turn
        .messages
        .iter()
        .find(|m| m.input.role == Role::User)
    {
        if let Some(lang) = crate::lang::Lang::parse(&m.input.lang) {
            return lang.as_str();
        }
    }
    for m in state.dream.messages.iter().rev() {
        if m.role == Role::User {
            if let Some(lang) = crate::lang::detect_text_lang(&m.content) {
                return lang.as_str();
            }
        }
    }
    for entry in state.private.entries.iter().rev().take(5) {
        if let Some(lang) = crate::lang::detect_text_lang(&entry.text) {
            return lang.as_str();
        }
    }
    "zh-Hans"
}
struct DreamPreparedInput {
    active_indices: Vec<usize>,
    filtered_dialogue: Vec<DreamDialogueMessage>,
    active_total: usize,
    changed_count: usize,
    memory_est_tokens: u32,
    memory_budget_tokens: u32,
    dialogue_est_tokens: u32,
    dialogue_budget_tokens: u32,
    dialogue_truncated: bool,
    payload: Value,
}

fn input_with_stats_as_of(
    state: &JobSnapshot,
    today: chrono::NaiveDate,
    now: i64,
) -> DreamPreparedInput {
    let raw_filtered_dialogue = filter_dialogue_messages(&state.dream.messages);
    let (filtered_dialogue, dialogue_est_tokens, dialogue_truncated) =
        cap_dialogue_by_token_budget(raw_filtered_dialogue, DREAM_DIALOGUE_TOKEN_BUDGET);
    let (active_total, changed_indices, selected_indices, memory_est_tokens) =
        select_dream_indices_as_of(state, today, now, &filtered_dialogue);
    let changed_count = changed_indices.len();
    let payload = json!({
        "lang": dream_lang(state),
        "dialogue": filtered_dialogue
            .iter()
            .map(dream_dialogue_item_json)
            .collect::<Vec<_>>(),
        "memory": selected_indices
            .iter()
            .enumerate()
            .map(|(pos, &idx)| dream_memory_item_json(pos, &state.private.entries[idx]))
            .collect::<Vec<_>>(),
        "limits": {
            "memory_text_bytes": MEMORY_TEXT_SOFT_BYTES,
            "recall_trigger_items": RECALL_TRIGGER_ITEMS,
            "triggers": 32,
            "merges": 16,
            "deletes": 32,
            "sources_per_merge": 8
        }
    });
    DreamPreparedInput {
        active_indices: selected_indices,
        filtered_dialogue,
        active_total,
        changed_count,
        memory_est_tokens,
        memory_budget_tokens: DREAM_MEMORY_TOKEN_BUDGET,
        dialogue_est_tokens,
        dialogue_budget_tokens: DREAM_DIALOGUE_TOKEN_BUDGET,
        dialogue_truncated,
        payload,
    }
}
pub fn input_as_of(state: &JobSnapshot, today: chrono::NaiveDate) -> (Vec<usize>, Value) {
    let prepared = input_with_stats_as_of(state, today, now_ms());
    (prepared.active_indices, prepared.payload)
}
pub fn input(state: &JobSnapshot) -> Value {
    input_as_of(state, chrono::Local::now().date_naive()).1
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
    maintain_with_role_and_langfuse(
        model,
        state,
        deadline,
        public_writer,
        &crate::langfuse::LangfuseClient::disabled(),
    )
    .await
}

pub fn effective_page_end_seq(state: &JobSnapshot) -> i64 {
    let today = chrono::Local::now().date_naive();
    let prepared = input_with_stats_as_of(state, today, now_ms());
    if prepared.dialogue_truncated {
        prepared
            .filtered_dialogue
            .last()
            .map_or(state.dream.end_seq, |m| m.seq)
    } else {
        state.dream.end_seq
    }
}

pub async fn maintain_with_role_and_langfuse(
    model: &dyn Model,
    state: &JobSnapshot,
    deadline: Instant,
    _public_writer: bool,
    langfuse: &crate::langfuse::LangfuseClient,
) -> Result<MaintenanceUpdate> {
    if state.job.kind != "dream" {
        return Err(Error::Invalid("private_dream_required"));
    }
    let mut private = state.private.clone();
    let mut deleted_private_ids = Vec::new();
    let mut merged_private_sources = Vec::new();
    let today = chrono::Local::now().date_naive();
    let prepared = input_with_stats_as_of(state, today, now_ms());
    let active_indices = prepared.active_indices;
    let filtered_dialogue = prepared.filtered_dialogue;
    let active_total = prepared.active_total;
    let changed_count = prepared.changed_count;
    let memory_est_tokens = prepared.memory_est_tokens;
    let memory_budget_tokens = prepared.memory_budget_tokens;
    let dialogue_est_tokens = prepared.dialogue_est_tokens;
    let dialogue_budget_tokens = prepared.dialogue_budget_tokens;
    let effective_end_seq = if prepared.dialogue_truncated {
        filtered_dialogue
            .last()
            .map_or(state.dream.end_seq, |m| m.seq)
    } else {
        state.dream.end_seq
    };
    let is_final_page = effective_end_seq == state.dream.through_seq;
    let original_input = prepared.payload;
    let mut attempts_used = 0u32;
    let mut salvaged_flag = false;
    let mut rejection_codes: Vec<String> = Vec::new();
    let dream_start = chrono::Utc::now();
    if !active_indices.is_empty()
        && (!filtered_dialogue.is_empty()
            || (is_final_page
                && changed_count > 0
                && (!state.dream.messages.is_empty() || state.private.changes_since_review > 0)))
    {
        let mut conversation = model::start_conversation(&original_input);
        let mut applied = None;
        let mut latest_rejection: Option<Value> = None;
        let mut last_error = None;
        let is_zh = dream_lang(state) == "zh-Hans";
        for attempt in 0..=2 {
            attempts_used = attempt + 1;
            let mut request = original_input.clone();
            if attempt > 0 {
                request["latest_rejection"] = latest_rejection.clone().unwrap_or(Value::Null);
                request["correction"] = if is_zh {
                    json!("上次 dream 输出未通过整理校验。请按 latest_rejection 中的 location、problem 与 how_to_fix 修正错误，只输出包含 triggers、merges、deletes 三个顶层数组的合法 JSON 对象；memory ID 只能使用 c0..cN，对话 seq 只能放在 evidence_seqs。")
                } else {
                    json!("The previous dream output failed consolidation validation. Fix the exact issue reported in latest_rejection (location, problem, how_to_fix). Return only one JSON object with top-level arrays triggers, merges, and deletes; use c0..cN for memory IDs and dialogue seq integers only inside evidence_seqs.")
                };
                request = model::with_conversation(request, &conversation);
            }
            let output = match call(model, "dream_consolidate", request, deadline).await {
                Ok(output) => output,
                Err(error) => return Err(error),
            };
            let normalized = model::normalize_output("dream_consolidate", output.clone());
            match apply_with_diagnostics(state, normalized.clone(), now_ms(), &active_indices, false, is_final_page)
            {
                Ok(result) => {
                    applied = Some(result);
                    break;
                }
                Err(failure) => {
                    rejection_codes.push(failure.code().to_owned());
                    if attempt == 2 {
                        if let Ok(salvaged) =
                            apply_with_diagnostics(state, normalized, now_ms(), &active_indices, true, is_final_page)
                        {
                            tracing::warn!(
                                stage = "dream_consolidate",
                                job_id = state.job.id,
                                status = "salvaged_on_final_attempt",
                                original_code = failure.code()
                            );
                            salvaged_flag = true;
                            applied = Some(salvaged);
                            break;
                        }
                    }
                    let diagnostic = failure.to_diagnostic_json(attempt as usize, &output, None);
                    latest_rejection = Some(diagnostic.clone());
                    model::append_correction(&mut conversation, &output, &diagnostic)?;
                    last_error = Some(failure.error);
                }
            }
        }
        let outcome = match applied {
            Some(outcome) => outcome,
            None => {
                if let Some(ctx) = crate::langfuse::current_trace() {
                    if ctx.sampled && langfuse.is_enabled() {
                        langfuse.record_span(crate::langfuse::SpanRecord {
                            id: None,
                            trace_id: ctx.trace_id.clone(),
                            parent_observation_id: ctx.parent_observation_id,
                            name: "dream.apply".into(),
                            start_time: dream_start,
                            end_time: chrono::Utc::now(),
                            input: Some(json!({
                    "active_memories_total": active_total,
                    "selected_memories": active_indices.len(),
                    "changed_seed_memories": changed_count,
                    "dialogue_total": state.dream.messages.len(),
                    "dialogue_filtered": filtered_dialogue.len(),
                    "memory_est_tokens": memory_est_tokens,
                    "memory_budget_tokens": memory_budget_tokens,
                    "dialogue_est_tokens": dialogue_est_tokens,
                    "dialogue_budget_tokens": dialogue_budget_tokens,
                })),
                            output: Some(json!({"status": "rejected", "rejection_codes": rejection_codes})),
                            metadata: json!({"module": "dream", "attempts": attempts_used}),
                            level: "ERROR",
                            status_message: Some("dream_validation_exhausted".into()),
                        });
                        langfuse.record_score(crate::langfuse::ScoreRecord {
                            trace_id: ctx.trace_id,
                            observation_id: None,
                            name: "retry_count".into(),
                            value: f64::from(attempts_used.saturating_sub(1)),
                            comment: Some("dream_validation_exhausted".into()),
                        });
                    }
                }
                return Err(last_error.unwrap_or(Error::ModelOutput));
            }
        };
        private = outcome.snapshot;
        deleted_private_ids = outcome.deleted_ids;
        merged_private_sources = outcome.merged_sources;
    }
    if let Some(ctx) = crate::langfuse::current_trace() {
        if ctx.sampled && langfuse.is_enabled() {
            let level = if salvaged_flag || !rejection_codes.is_empty() {
                "WARNING"
            } else {
                "DEFAULT"
            };
            let status_message = if salvaged_flag {
                Some("salvaged_on_final_attempt".into())
            } else if !rejection_codes.is_empty() {
                Some(format!("recovered_after_{}_retries", rejection_codes.len()))
            } else {
                None
            };
            langfuse.record_span(crate::langfuse::SpanRecord {
                id: None,
                trace_id: ctx.trace_id.clone(),
                parent_observation_id: ctx.parent_observation_id,
                name: "dream.apply".into(),
                start_time: dream_start,
                end_time: chrono::Utc::now(),
                input: Some(json!({
                    "active_memories_total": active_total,
                    "selected_memories": active_indices.len(),
                    "changed_seed_memories": changed_count,
                    "dialogue_total": state.dream.messages.len(),
                    "dialogue_filtered": filtered_dialogue.len(),
                    "memory_est_tokens": memory_est_tokens,
                    "memory_budget_tokens": memory_budget_tokens,
                    "dialogue_est_tokens": dialogue_est_tokens,
                    "dialogue_budget_tokens": dialogue_budget_tokens,
                })),
                output: Some(json!({
                    "before_count": state.private.entries.len(),
                    "after_count": private.entries.len(),
                    "deleted_count": deleted_private_ids.len(),
                    "merged_source_count": merged_private_sources.len(),
                    "salvaged": salvaged_flag,
                    "rejection_codes": rejection_codes,
                })),
                metadata: json!({"module": "dream", "attempts": attempts_used, "salvaged": salvaged_flag}),
                level,
                status_message,
            });
            if salvaged_flag {
                langfuse.record_score(crate::langfuse::ScoreRecord {
                    trace_id: ctx.trace_id.clone(),
                    observation_id: None,
                    name: "salvaged".into(),
                    value: 1.0,
                    comment: Some("dream_salvaged_on_final_attempt".into()),
                });
            }
            if attempts_used > 1 {
                langfuse.record_score(crate::langfuse::ScoreRecord {
                    trace_id: ctx.trace_id,
                    observation_id: None,
                    name: "retry_count".into(),
                    value: f64::from(attempts_used - 1),
                    comment: Some("dream_semantic_retries".into()),
                });
            }
        }
    }
    if is_final_page {
        private.changes_since_review = 0;
    }
    let content_changed = private.entries != state.private.entries;
    let has_private_update =
        content_changed || (is_final_page && state.private.changes_since_review != 0);
    Ok(MaintenanceUpdate {
        private: has_private_update.then_some(private),
        deleted_private_ids: if content_changed {
            deleted_private_ids
        } else {
            vec![]
        },
        merged_private_sources: if content_changed {
            merged_private_sources
        } else {
            vec![]
        },
        dream_cursor: Some(effective_end_seq),
        ..Default::default()
    })
}
pub(crate) struct DreamApplied {
    pub snapshot: MemorySnapshot,
    pub deleted_ids: Vec<String>,
    pub merged_sources: Vec<(String, String)>,
}
pub fn apply(state: &JobSnapshot, output: Value, now: i64) -> Result<MemorySnapshot> {
    let filtered_dialogue = filter_dialogue_messages(&state.dream.messages);
    let (_, _, active_indices, _) = select_dream_indices_as_of(
        state,
        chrono::Local::now().date_naive(),
        now,
        &filtered_dialogue,
    );
    apply_with_diagnostics(state, output, now, &active_indices, false, state.dream.end_seq == state.dream.through_seq)
        .map(|applied| applied.snapshot)
        .map_err(|f| f.error)
}
pub(crate) fn apply_with_diagnostics(
    state: &JobSnapshot,
    output: Value,
    now: i64,
    active_indices: &[usize],
    salvage: bool,
    is_final_page: bool,
) -> std::result::Result<DreamApplied, ValidationFailure> {
    let valid_ids = valid_memory_labels(active_indices);
    let dialogue_seqs = state
        .dream
        .messages
        .iter()
        .map(|m| m.seq)
        .collect::<Vec<_>>();
    let mut plan: Proposal = serde_json::from_value(output).map_err(|e| {
        ValidationFailure::new(
            Error::ModelOutput,
            "invalid_schema",
            "root",
            format!("failed to parse dream plan: {e}"),
            "Return {\"triggers\":[],\"merges\":[],\"deletes\":[]} with valid array items.",
            valid_ids.clone(),
        )
    })?;
    if plan.triggers.len() > 32 {
        plan.triggers.truncate(32);
    }
    if plan.merges.len() > 16 {
        plan.merges.truncate(16);
    }
    if plan.deletes.len() > 32 {
        plan.deletes.truncate(32);
    }
    let entries = &state.private.entries;
    let mut touched = BTreeSet::new();
    let mut reserved = BTreeSet::new();
    let mut deleted = BTreeSet::new();
    let mut replacements = Vec::new();
    let mut merged_sources = Vec::new();
    let mut required_survivors = BTreeSet::new();
    let policy = crate::shared::Policy::default_cached().map_err(|error| {
        ValidationFailure::new(
            error,
            "policy_load_failed",
            "policy",
            "failed to load default policy",
            "Internal policy load failure.",
            vec![],
        )
    })?;
    let total_active = active_memory_indices_as_of(entries, chrono::Local::now().date_naive()).len();
    let mut trigger_updates = Vec::with_capacity(plan.triggers.len());
    if !salvage {
        for (idx, update) in plan.triggers.into_iter().enumerate() {
            let i = index_with_diagnostic(
                &update.id,
                active_indices,
                format!("triggers[{idx}].id"),
                &dialogue_seqs,
            )?;
            if !reserved.insert(i) {
                return Err(ValidationFailure::new(
                    Error::ModelOutput,
                    "duplicate_trigger_id",
                    format!("triggers[{idx}].id"),
                    format!("memory '{}' appears more than once in triggers", update.id),
                    "Keep at most one trigger update per memory ID.",
                    valid_ids.clone(),
                ));
            }
            trigger_updates.push((entries[i].id.clone(), update.recall_triggers));
        }
    } else {
        for update in plan.triggers {
            if let Ok(i) = index_with_diagnostic(
                &update.id,
                active_indices,
                "triggers".to_owned(),
                &dialogue_seqs,
            ) {
                if !trigger_updates
                    .iter()
                    .any(|(id, _): &(String, Vec<String>)| id == &entries[i].id)
                {
                    trigger_updates.push((entries[i].id.clone(), update.recall_triggers));
                }
            }
        }
    }
    for (idx, mut deletion) in plan.deletes.into_iter().enumerate() {
        let i = match index_with_diagnostic(
            &deletion.id,
            active_indices,
            format!("deletes[{idx}].id"),
            &dialogue_seqs,
        ) {
            Ok(i) => i,
            Err(_) if salvage => continue,
            Err(e) => return Err(e),
        };
        if !salvage && reserved.contains(&i) {
            return Err(ValidationFailure::new(
                Error::ModelOutput,
                "overlapping_delete_id",
                format!("deletes[{idx}].id"),
                format!(
                    "memory '{}' appears in both deletes and triggers (or is deleted twice)",
                    deletion.id
                ),
                "Each memory ID may appear in at most one of triggers, merges, or deletes. Remove it from triggers if deleting it.",
                valid_ids.clone(),
            ));
        }
        if salvage && deleted.contains(&i) {
            continue;
        }
        if deletion.evidence_seqs.len() > 8 {
            deletion.evidence_seqs.truncate(8);
        }
        let mut seqs = BTreeSet::new();
        let mut valid_evidence = true;
        if salvage {
            deletion.evidence_seqs.retain(|seq| {
                seqs.insert(*seq)
                    && state
                        .dream
                        .messages
                        .iter()
                        .any(|m| m.seq == *seq && m.role == Role::User)
            });
        } else {
            for seq in &deletion.evidence_seqs {
                if !seqs.insert(*seq)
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
        }
        if !valid_evidence {
            tracing::debug!(
                stage = "dream_delete_skipped",
                reason = "invalid_evidence_seqs",
                id = %deletion.id
            );
            continue;
        }
        let replacement = match deletion.replacement_id.as_ref() {
            Some(other) => match index_with_diagnostic(
                other,
                active_indices,
                format!("deletes[{idx}].replacement_id"),
                &dialogue_seqs,
            ) {
                Ok(r) => Some(r),
                Err(_) if salvage => None,
                Err(e) => return Err(e),
            },
            None => None,
        };
        if replacement == Some(i) {
            if salvage {
                continue;
            }
            return Err(ValidationFailure::new(
                Error::ModelOutput,
                "self_replacement_delete",
                format!("deletes[{idx}].replacement_id"),
                format!("memory '{}' cannot be its own replacement_id", deletion.id),
                "Set replacement_id to a different newer memory ID or null.",
                valid_ids.clone(),
            ));
        }
        if let Some(r) = replacement {
            if entries[r].updated_at_ms < entries[i].updated_at_ms {
                continue;
            }
        }
        let cited_negated_forget = state.dream.messages.iter().any(|m| {
            deletion.evidence_seqs.contains(&m.seq) && policy.negates_forget(&m.content)
        });
        if cited_negated_forget {
            continue;
        }
        let replacement_support = replacement.is_some();
        let evidence_support = state.dream.messages.iter().any(|m| {
            if !deletion.evidence_seqs.contains(&m.seq) {
                return false;
            }
            if m.thread_id == entries[i].source_thread_id && m.turn_id == entries[i].source_turn_id
            {
                return false;
            }
            if m.created_at_ms > 0
                && entries[i].updated_at_ms > 0
                && m.created_at_ms < entries[i].updated_at_ms
            {
                return false;
            }
            policy.user_allows_delete(&[m.content.as_str()])
        });
        if !evidence_support && !replacement_support {
            continue;
        }
        if entries[i].is_kv_entry() {
            continue;
        }
        reserved.insert(i);
        touched.insert(i);
        deleted.insert(i);
        if let Some(r) = replacement {
            required_survivors.insert(r);
        }
    }
    for (idx, mut merge) in plan.merges.into_iter().enumerate() {
        if merge.source_ids.len() > 8 {
            merge.source_ids.truncate(8);
        }
        if merge.source_ids.len() == 1 {
            continue;
        }
        if merge.source_ids.is_empty() {
            if salvage {
                continue;
            }
            return Err(ValidationFailure::new(
                Error::ModelOutput,
                "empty_merge_sources",
                format!("merges[{idx}].source_ids"),
                "merge has empty source_ids (requires 2..=8 memory IDs)",
                "Provide 2 to 8 memory IDs from valid_ids in source_ids, or remove this merge.",
                valid_ids.clone(),
            ));
        }
        let mut source_indices = Vec::with_capacity(merge.source_ids.len());
        let mut bad_merge = false;
        for (sid_idx, id) in merge.source_ids.iter().enumerate() {
            match index_with_diagnostic(
                id,
                active_indices,
                format!("merges[{idx}].source_ids[{sid_idx}]"),
                &dialogue_seqs,
            ) {
                Ok(i) => source_indices.push(i),
                Err(_) if salvage => {
                    bad_merge = true;
                }
                Err(e) => return Err(e),
            }
        }
        if salvage {
            if bad_merge {
                continue;
            }
            let mut dedup = BTreeSet::new();
            source_indices.retain(|i| dedup.insert(*i));
            if source_indices
                .iter()
                .any(|i| deleted.contains(i) || touched.contains(i))
                || source_indices.len() < 2
            {
                continue;
            }
        } else {
            if source_indices.iter().any(|index| deleted.contains(index)) {
                continue;
            }
        }
        let clean_text = merge.text.replace('\0', "").trim().to_owned();
        if clean_text.is_empty() || policy.contains_credentials(&clean_text) {
            if salvage {
                continue;
            }
            return Err(ValidationFailure::new(
                Error::ModelOutput,
                "invalid_merge_text",
                format!("merges[{idx}].text"),
                "merge text is empty or contains credentials",
                "Write a concise merged memory statement without credentials, or omit this merge.",
                valid_ids.clone(),
            ));
        }
        let mut unique_sources = BTreeSet::new();
        if let Some(&bad_i) = source_indices
            .iter()
            .find(|i| !unique_sources.insert(**i) || reserved.contains(*i) || touched.contains(*i))
        {
            if salvage {
                continue;
            }
            let bad_label = active_indices
                .iter()
                .position(|&x| x == bad_i)
                .map(|p| format!("c{p}"))
                .unwrap_or_else(|| "unknown".into());
            return Err(ValidationFailure::new(
                Error::ModelOutput,
                "overlapping_merge_id",
                format!("merges[{idx}].source_ids"),
                format!(
                    "memory '{bad_label}' is duplicated or already used in triggers/deletes/another merge"
                ),
                "Each memory ID may appear in at most one of triggers, merges, or deletes. Remove it from triggers when merging it.",
                valid_ids.clone(),
            ));
        }
        let sources: Vec<&MemoryEntry> = source_indices.iter().map(|&i| &entries[i]).collect();
        if sources.iter().any(|m| m.is_kv_entry()) {
            continue;
        }
        if clean_text.len() >= sources.iter().map(|m| m.text.len() + 1).sum::<usize>() + 24 {
            tracing::debug!(
                stage = "dream_merge_skipped",
                reason = "not_concise",
                merged_bytes = clean_text.len()
            );
            continue;
        }
        for &i in &source_indices {
            reserved.insert(i);
            touched.insert(i);
        }
        let best = crate::memory::strongest(sources.iter().copied(), now).ok_or_else(|| {
            ValidationFailure::new(
                Error::ModelOutput,
                "merge_source_empty",
                format!("merges[{idx}]"),
                "no source memories available for merge",
                "Provide 2..=8 valid memory IDs.",
                valid_ids.clone(),
            )
        })?;
        let mut item = best.clone();
        item.usage.last_confirmed_at_ms = sources
            .iter()
            .filter_map(|m| m.usage.last_confirmed_at_ms)
            .max();
        if total_active > active_indices.len() && is_final_page {
            item.usage.last_reviewed_at_ms = Some(now);
        }
        item.usage.retention_protected = sources
            .iter()
            .any(|m| crate::memory::is_protected_memory(m));
        let mut ids = sources.iter().map(|m| m.id.as_str()).collect::<Vec<_>>();
        ids.sort();
        item.id = crate::lifecycle::stable_id(&["merge", &ids.join(":"), &clean_text]);
        item.namespace.clear();
        item.memory_key.clear();
        item.row_revision = 1;
        item.text = clean_text;
        item.validity_date = if sources.iter().any(|m| m.validity_date.is_empty()) {
            String::new()
        } else {
            sources
                .iter()
                .map(|m| m.validity_date.as_str())
                .max()
                .unwrap_or_default()
                .to_owned()
        };
        let mut merged_triggers = Vec::new();
        for source in &sources {
            merged_triggers.extend(source.recall_triggers.iter().cloned());
        }
        merged_triggers.extend(merge.recall_triggers);
        item.recall_triggers = crate::retrieval::sanitize_triggers(&item.text, &merged_triggers);
        let mut evidence = sources
            .iter()
            .map(|m| format!("{}\n{}", m.text, m.evidence))
            .collect::<Vec<_>>()
            .join("\n");
        if evidence.len() > 16384 {
            let mut end = 16384;
            while end > 0 && !evidence.is_char_boundary(end) {
                end -= 1;
            }
            evidence.truncate(end);
        }
        item.evidence = evidence;
        item.updated_at_ms = sources
            .iter()
            .map(|m| m.updated_at_ms)
            .max()
            .unwrap_or(now);
        for source in &sources {
            merged_sources.push((source.id.clone(), item.id.clone()));
        }
        replacements.push((source_indices, item));
    }
    if !required_survivors.is_disjoint(&touched) {
        if salvage {
            let conflicted: BTreeSet<usize> = required_survivors
                .intersection(&touched)
                .copied()
                .collect();
            let mut rolled_back_merged_ids = BTreeSet::new();
            replacements.retain(|(src_indices, item)| {
                if src_indices.iter().any(|idx| conflicted.contains(idx)) {
                    for &idx in src_indices {
                        touched.remove(&idx);
                    }
                    rolled_back_merged_ids.insert(item.id.clone());
                    false
                } else {
                    true
                }
            });
            if !rolled_back_merged_ids.is_empty() {
                merged_sources.retain(|(_, dst_id)| !rolled_back_merged_ids.contains(dst_id));
            }
            for c in conflicted {
                deleted.remove(&c);
                touched.remove(&c);
            }
        } else {
            return Err(ValidationFailure::new(
                Error::Invalid("dream_replacement_removed"),
                "dream_replacement_removed",
                "deletes",
                "a memory referenced as replacement_id was also deleted or merged",
                "A replacement_id must remain untouched (do not delete or merge it in the same Dream pass).",
                valid_ids,
            ));
        }
    }
    let deleted_ids = deleted
        .iter()
        .map(|&i| entries[i].id.clone())
        .collect::<Vec<_>>();
    let mark_reviewed = total_active > active_indices.len() && is_final_page;
    let reviewed_ids: BTreeSet<String> = if mark_reviewed {
        active_indices
            .iter()
            .filter_map(|&i| entries.get(i).map(|m| m.id.clone()))
            .collect()
    } else {
        BTreeSet::new()
    };
    let mut result = state.private.clone();
    result.entries = entries
        .iter()
        .enumerate()
        .filter(|(i, _)| !touched.contains(i))
        .map(|(_, m)| m.clone())
        .collect();
    result
        .entries
        .extend(replacements.into_iter().map(|(_, item)| item));
    if mark_reviewed {
        for entry in &mut result.entries {
            if reviewed_ids.contains(&entry.id) {
                entry.usage.last_reviewed_at_ms = Some(
                    entry
                        .usage
                        .last_reviewed_at_ms
                        .map_or(now, |old| old.max(now)),
                );
            }
        }
    }
    for (id, proposed) in trigger_updates {
        if let Some(entry) = result.entries.iter_mut().find(|entry| entry.id == id) {
            let cleaned = crate::retrieval::sanitize_triggers(&entry.text, &proposed);
            if !cleaned.is_empty() {
                if entry.is_kv_entry() {
                    let mut out = Vec::new();
                    let mut seen_t = BTreeSet::new();
                    let mut used_bytes = 0usize;
                    for existing_t in &entry.recall_triggers {
                        let t = existing_t.trim();
                        if t.is_empty() {
                            continue;
                        }
                        let k = crate::text_norm::fold_for_search(t);
                        if seen_t.insert(k) {
                            used_bytes += t.len() + 1;
                            out.push(t.to_owned());
                        }
                    }
                    for t in cleaned {
                        if out.len() >= RECALL_TRIGGER_ITEMS {
                            break;
                        }
                        let k = crate::text_norm::fold_for_search(&t);
                        if seen_t.contains(&k) {
                            continue;
                        }
                        if used_bytes + t.len() + 1 > RECALL_TRIGGER_BYTES {
                            continue;
                        }
                        seen_t.insert(k);
                        used_bytes += t.len() + 1;
                        out.push(t);
                    }
                    entry.recall_triggers = out;
                } else {
                    let merged = cleaned
                        .into_iter()
                        .chain(entry.recall_triggers.iter().cloned())
                        .collect::<Vec<_>>();
                    entry.recall_triggers = crate::retrieval::sanitize_triggers(&entry.text, &merged);
                }
            }
        } else if !salvage {
            return Err(ValidationFailure::new(
                Error::ModelOutput,
                "trigger_target_missing",
                "triggers",
                "trigger update target memory was removed",
                "Do not update triggers for a memory that is deleted or merged.",
                valid_memory_labels(active_indices),
            ));
        }
    }
    for entry in &mut result.entries {
        if !entry.is_kv_entry() {
            entry.recall_triggers =
                crate::retrieval::sanitize_triggers(&entry.text, &entry.recall_triggers);
        }
    }
    for orig in &state.private.entries {
        if !orig.is_kv_entry() {
            continue;
        }
        if let Some(cur) = result.entries.iter_mut().find(|e| e.id == orig.id) {
            let expanded_triggers = cur.recall_triggers.clone();
            let next_reviewed = cur
                .usage
                .last_reviewed_at_ms
                .max(orig.usage.last_reviewed_at_ms);
            *cur = orig.clone();
            cur.recall_triggers = expanded_triggers;
            cur.usage.last_reviewed_at_ms = next_reviewed;
        } else {
            result.entries.push(orig.clone());
        }
    }
    crate::memory::enforce_at(&mut result, now);
    Ok(DreamApplied {
        snapshot: result,
        deleted_ids,
        merged_sources,
    })
}
