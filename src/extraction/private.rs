use super::ValidationFailure;
use crate::{
    contract::*,
    error::Error,
    lang::Lang,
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
    evidence: String,
    #[serde(default)]
    operation: Operation,
    #[serde(default)]
    target_ids: Vec<String>,
    #[serde(default)]
    text: String,
    #[serde(default)]
    recall_triggers: Vec<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct ExtractionSegment {
    pub seq: i64,
    pub role: Role,
    pub content: String,
    pub lang: String,
    pub created_at_ms: i64,
}

#[derive(Clone, Debug)]
pub(crate) struct ExtractionSegmentBatch {
    pub segments: Vec<ExtractionSegment>,
    pub first_seq: i64,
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

fn active_entries_as_of(state: &JobSnapshot, today: chrono::NaiveDate) -> Vec<&MemoryEntry> {
    state
        .private
        .entries
        .iter()
        .filter(|m| {
            crate::dates::validity_expired(&m.validity_date, today).is_ok_and(|expired| !expired)
        })
        .collect()
}

pub(crate) fn is_boilerplate_assistant(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return true;
    }
    let lowered = trimmed
        .trim_end_matches(['。', '.', '！', '!', '~', '～'])
        .trim()
        .to_ascii_lowercase();
    if matches!(
        lowered.as_str(),
        "acknowledged"
            | "understood"
            | "recorded conversation segment"
            | "[continued in next segment.]"
            | "[omitted]"
            | "ok"
            | "okay"
            | "noted"
            | "got it"
            | "done"
            | "好"
            | "好的"
            | "好吧"
            | "好了"
            | "嗯"
            | "行"
            | "收到"
            | "明白"
            | "没问题"
            | "处理中"
            | "正在处理"
            | "正在查询"
            | "请稍等"
            | "稍等"
            | "已完成"
            | "已打开"
            | "已关闭"
    ) {
        return true;
    }
    crate::private_policy::rules().is_ok_and(|p| p.noise_only(trimmed))
}

fn is_extractable_message(m: &Message) -> bool {
    match m.input.role {
        Role::User => {
            let trimmed = m.input.content.trim();
            !trimmed.is_empty()
                && !crate::private_policy::rules().is_ok_and(|p| p.no_information(trimmed))
        }
        Role::Assistant => !is_boilerplate_assistant(&m.input.content),
        Role::Tool => false,
    }
}

pub(crate) fn target_extractable_messages(state: &JobSnapshot) -> Vec<&Message> {
    if state.job.message_seq > 0 {
        let subturn_anchor_seq = state
            .turn
            .messages
            .iter()
            .rev()
            .find(|m| m.input.role == Role::User && m.seq <= state.job.message_seq)
            .map_or(state.job.message_seq, |m| m.seq);
        let min_seq = subturn_anchor_seq.max(state.turn_memory_done_seq + 1);
        let next_user_seq = state
            .turn
            .messages
            .iter()
            .find(|m| {
                m.input.role == Role::User
                    && m.seq > subturn_anchor_seq.max(state.job.message_seq)
            })
            .map(|m| m.seq);
        return state
            .turn
            .messages
            .iter()
            .filter(|m| {
                m.seq >= min_seq
                    && next_user_seq.is_none_or(|nu| m.seq < nu)
                    && !m.memory_extracted
                    && is_extractable_message(m)
            })
            .collect();
    }
    state
        .turn
        .messages
        .iter()
        .filter(|m| !m.memory_extracted && is_extractable_message(m))
        .collect()
}
const KV_PROMPT_PREVIEW_BYTES: usize = 512;
const RECENT_USER_MAX_BYTES: usize = 280;
const RECENT_ASSISTANT_MAX_BYTES: usize = 240;
const RECENT_CONTEXT_MAX_ITEMS: usize = 4;
const MAX_CHUNKS_PER_MESSAGE: usize = 8;

fn truncate_kv_preview(text: &str) -> String {
    truncate_clean_utf8(text, KV_PROMPT_PREVIEW_BYTES)
}

fn truncate_clean_utf8(text: &str, max_bytes: usize) -> String {
    let cleaned = text.replace('\0', "");
    let trimmed = cleaned.trim();
    if trimmed.len() <= max_bytes {
        return trimmed.to_owned();
    }
    let mut end = max_bytes.saturating_sub(3);
    while end > 0 && !trimmed.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", trimmed[..end].trim_end())
}

struct ExtractionPackingTier {
    bm25_candidates: usize,
    bm25_head: usize,
    recent_candidates: usize,
    score_candidates: usize,
    memory_token_budget: u32,
    single_call_msg_tokens: u32,
    recent_user_bytes: usize,
    recent_assistant_bytes: usize,
}

impl ExtractionPackingTier {
    fn for_context_tokens(max_ctx: u32) -> Self {
        if max_ctx >= 16_384 {
            Self {
                bm25_candidates: 24,
                bm25_head: 14,
                recent_candidates: 6,
                score_candidates: 5,
                memory_token_budget: 2_600,
                single_call_msg_tokens: 8_500,
                recent_user_bytes: 800,
                recent_assistant_bytes: 800,
            }
        } else if max_ctx > 4_096 {
            Self {
                bm25_candidates: 16,
                bm25_head: 10,
                recent_candidates: 5,
                score_candidates: 4,
                memory_token_budget: 1_450,
                single_call_msg_tokens: 3_200,
                recent_user_bytes: 420,
                recent_assistant_bytes: 380,
            }
        } else {
            Self {
                bm25_candidates: 10,
                bm25_head: 6,
                recent_candidates: 3,
                score_candidates: 3,
                memory_token_budget: 680,
                single_call_msg_tokens: 1_250,
                recent_user_bytes: RECENT_USER_MAX_BYTES,
                recent_assistant_bytes: RECENT_ASSISTANT_MAX_BYTES,
            }
        }
    }

    fn max_candidates(&self) -> usize {
        self.bm25_candidates + self.recent_candidates + self.score_candidates
    }
}

fn split_oversized_piece_by_chars(piece: &str, max_tokens: u32) -> Vec<String> {
    let total_toks = crate::model::estimate_tokens(piece);
    if total_toks <= max_tokens || piece.is_empty() {
        return vec![piece.to_owned()];
    }
    let parts_needed = (total_toks as usize).div_ceil(max_tokens.max(64) as usize).max(2);
    let approx_bytes = (piece.len() / parts_needed).max(128);
    let mut out = Vec::new();
    let mut start = 0usize;
    while start < piece.len() {
        if crate::model::estimate_tokens(&piece[start..]) <= max_tokens {
            let tail = piece[start..].trim();
            if !tail.is_empty() {
                out.push(tail.to_owned());
            }
            break;
        }
        let mut end = (start + approx_bytes).min(piece.len());
        while end < piece.len() && !piece.is_char_boundary(end) {
            end += 1;
        }
        while end > start + 64 && crate::model::estimate_tokens(&piece[start..end]) > max_tokens {
            end = end.saturating_sub(48);
            while end > start && !piece.is_char_boundary(end) {
                end -= 1;
            }
        }
        let window = &piece[start..end];
        let split_rel = window
            .rfind(['。', '！', '？', '\n', ';', '；'])
            .or_else(|| window.rfind(". "))
            .or_else(|| window.rfind(['，', ',', ' ']))
            .filter(|&pos| pos >= window.len() / 2);
        let cut = if let Some(rel) = split_rel {
            let ch_len = window[rel..].chars().next().map_or(1, char::len_utf8);
            start + rel + ch_len
        } else {
            end
        };
        let chunk = piece[start..cut].trim();
        if !chunk.is_empty() {
            out.push(chunk.to_owned());
        }
        start = cut;
    }
    out
}

fn split_message_by_token_budget(content: &str, max_tokens: u32) -> Vec<String> {
    let cleaned = content.replace('\0', "");
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    if crate::model::estimate_tokens(trimmed) <= max_tokens {
        return vec![trimmed.to_owned()];
    }
    let (header_opt, body) = if let Some((first_line, rest)) = trimmed.split_once('\n') {
        let fl = first_line.trim();
        if fl.starts_with('[') && fl.ends_with(']') && fl.len() <= 96 && !rest.trim().is_empty() {
            (Some(fl), rest.trim())
        } else {
            (None, trimmed)
        }
    } else {
        (None, trimmed)
    };
    let header_toks = header_opt.map_or(0, |h| crate::model::estimate_tokens(h) + 2);
    let body_budget = max_tokens
        .saturating_sub(header_toks)
        .max(max_tokens / 2)
        .max(128);
    let total_body_toks = crate::model::estimate_tokens(body);
    let effective_budget =
        if total_body_toks > body_budget.saturating_mul(MAX_CHUNKS_PER_MESSAGE as u32) {
            total_body_toks
                .div_ceil(MAX_CHUNKS_PER_MESSAGE as u32)
                .max(body_budget)
        } else {
            body_budget
        };

    let mut units = Vec::<String>::new();
    for line in body.lines() {
        let l = line.trim();
        if l.is_empty() {
            continue;
        }
        if crate::model::estimate_tokens(l) <= effective_budget {
            units.push(l.to_owned());
        } else {
            units.extend(split_oversized_piece_by_chars(l, effective_budget));
        }
    }
    let mut chunks = Vec::<String>::new();
    let mut cur = String::new();
    let mut cur_toks = 0u32;
    for u in units {
        let u_toks = crate::model::estimate_tokens(&u).saturating_add(1);
        if !cur.is_empty() && cur_toks.saturating_add(u_toks) > effective_budget {
            let full = match header_opt {
                Some(h) => format!("{h}\n{cur}"),
                None => cur,
            };
            chunks.push(full);
            cur = u;
            cur_toks = u_toks;
        } else {
            if !cur.is_empty() {
                cur.push('\n');
            }
            cur.push_str(&u);
            cur_toks = cur_toks.saturating_add(u_toks);
        }
    }
    if !cur.is_empty() {
        let full = match header_opt {
            Some(h) => format!("{h}\n{cur}"),
            None => cur,
        };
        chunks.push(full);
    }
    chunks
}

pub(crate) fn segment_extraction_batches(
    state: &JobSnapshot,
    max_context_tokens: u32,
) -> Vec<ExtractionSegmentBatch> {
    let tier = ExtractionPackingTier::for_context_tokens(max_context_tokens);
    let targets = target_extractable_messages(state);
    if targets.is_empty() {
        return Vec::new();
    }
    let mut all_segments = Vec::<ExtractionSegment>::new();
    for m in targets {
        let parts = split_message_by_token_budget(&m.input.content, tier.single_call_msg_tokens);
        for part in parts {
            all_segments.push(ExtractionSegment {
                seq: m.seq,
                role: m.input.role.clone(),
                content: part,
                lang: m.input.lang.clone(),
                created_at_ms: m.created_at_ms,
            });
        }
    }
    let mut batches = Vec::<ExtractionSegmentBatch>::new();
    let mut cur_batch = Vec::<ExtractionSegment>::new();
    let mut cur_toks = 0u32;
    for seg in all_segments {
        let seg_toks = crate::model::estimate_tokens(&seg.content).saturating_add(10);
        if !cur_batch.is_empty()
            && cur_toks.saturating_add(seg_toks) > tier.single_call_msg_tokens
        {
            let first_seq = cur_batch[0].seq;
            batches.push(ExtractionSegmentBatch {
                segments: cur_batch,
                first_seq,
            });
            cur_batch = vec![seg];
            cur_toks = seg_toks;
        } else {
            cur_toks = cur_toks.saturating_add(seg_toks);
            cur_batch.push(seg);
        }
    }
    if !cur_batch.is_empty() {
        let first_seq = cur_batch[0].seq;
        batches.push(ExtractionSegmentBatch {
            segments: cur_batch,
            first_seq,
        });
    }
    batches
}

fn build_recent_context_tiered(
    state: &JobSnapshot,
    tier: &ExtractionPackingTier,
    before_same_turn_seq: Option<i64>,
) -> Vec<Value> {
    let mut items = Vec::new();
    let tail_start = state.recent_turns.len().saturating_sub(2);
    for turn in &state.recent_turns[tail_start..] {
        for m in &turn.messages {
            match m.input.role {
                Role::User => {
                    let text = truncate_clean_utf8(&m.input.content, tier.recent_user_bytes);
                    if !text.is_empty() {
                        items.push(json!({"role": "user", "content": text}));
                    }
                }
                Role::Assistant => {
                    if !is_boilerplate_assistant(&m.input.content) {
                        let text =
                            truncate_clean_utf8(&m.input.content, tier.recent_assistant_bytes);
                        if !text.is_empty() {
                            items.push(json!({"role": "assistant", "content": text}));
                        }
                    }
                }
                Role::Tool => {}
            }
        }
    }
    if let Some(cut_seq) = before_same_turn_seq {
        for m in &state.turn.messages {
            if m.seq >= cut_seq {
                break;
            }
            if m.input.role == Role::User {
                let text = truncate_clean_utf8(&m.input.content, tier.recent_user_bytes.max(360));
                if !text.is_empty() {
                    items.push(json!({"role": "user", "content": text}));
                }
            }
        }
    }
    if items.len() > RECENT_CONTEXT_MAX_ITEMS {
        let drop_n = items.len() - RECENT_CONTEXT_MAX_ITEMS;
        items.drain(0..drop_n);
    }
    items
}

pub(crate) fn build_context_for_batch(
    state: &JobSnapshot,
    batch: &ExtractionSegmentBatch,
    today: chrono::NaiveDate,
    max_context_tokens: u32,
) -> (BTreeMap<String, String>, Value, usize, usize) {
    let tier = ExtractionPackingTier::for_context_tokens(max_context_tokens);
    let active_owned: Vec<MemoryEntry> = active_entries_as_of(state, today)
        .into_iter()
        .cloned()
        .collect();
    let active_total = active_owned.len();
    let effective_total = state.private.total_entries.max(active_total);
    let corpus_size = state.private.partial.then_some(effective_total);

    let mut query = batch
        .segments
        .iter()
        .map(|s| s.content.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let recent_context = build_recent_context_tiered(state, &tier, Some(batch.first_seq));
    if query.len() <= 96 && !recent_context.is_empty() {
        for item in &recent_context {
            if item.get("role").and_then(Value::as_str) == Some("user") {
                if let Some(c) = item.get("content").and_then(Value::as_str) {
                    query.push('\n');
                    query.push_str(c);
                }
            }
        }
    }
    let lang = batch
        .segments
        .iter()
        .find_map(|s| Lang::parse(&s.lang))
        .or_else(|| {
            state
                .turn
                .messages
                .iter()
                .find_map(|m| Lang::parse(&m.input.lang))
        })
        .or_else(|| crate::lang::detect_text_lang(&query));

    let now = now_ms();
    let selected = if effective_total <= tier.max_candidates() {
        let mut picked = crate::retrieval::rank_for_lang_with_corpus(
            &query,
            &active_owned,
            false,
            now,
            active_total,
            lang,
            corpus_size,
        );
        let mut rest = active_owned
            .iter()
            .filter(|m| !picked.iter().any(|p| p.id == m.id))
            .collect::<Vec<_>>();
        rest.sort_by(|a, b| {
            b.updated_at_ms
                .max(b.created_at_ms)
                .cmp(&a.updated_at_ms.max(a.created_at_ms))
                .then_with(|| crate::memory::compare(b, a, now))
                .then_with(|| b.id.cmp(&a.id))
        });
        picked.extend(rest.into_iter().cloned());
        picked
    } else {
        let bm25_all = crate::retrieval::rank_for_lang_with_corpus(
            &query,
            &active_owned,
            false,
            now,
            tier.bm25_candidates,
            lang,
            corpus_size,
        );
        let head_n = tier.bm25_head.min(bm25_all.len());
        let mut picked: Vec<MemoryEntry> = bm25_all[..head_n].to_vec();
        let bm25_tail = &bm25_all[head_n..];

        let mut recent_remaining = active_owned
            .iter()
            .filter(|m| !picked.iter().any(|p| p.id == m.id))
            .collect::<Vec<_>>();
        recent_remaining.sort_by(|a, b| {
            b.updated_at_ms
                .max(b.created_at_ms)
                .cmp(&a.updated_at_ms.max(a.created_at_ms))
                .then_with(|| b.id.cmp(&a.id))
        });
        for item in recent_remaining.into_iter().take(tier.recent_candidates) {
            if !picked.iter().any(|p| p.id == item.id) {
                picked.push(item.clone());
            }
        }

        let mut score_remaining = active_owned
            .iter()
            .filter(|m| !picked.iter().any(|p| p.id == m.id))
            .collect::<Vec<_>>();
        score_remaining.sort_by(|a, b| crate::memory::compare(b, a, now));
        for item in score_remaining.into_iter().take(tier.score_candidates) {
            if !picked.iter().any(|p| p.id == item.id) {
                picked.push(item.clone());
            }
        }

        for item in bm25_tail {
            if !picked.iter().any(|p| p.id == item.id) {
                picked.push(item.clone());
            }
        }
        picked
    };

    let mut labels = BTreeMap::<String, String>::new();
    let mut memory_items = Vec::<Value>::new();
    let mut mem_budget_tokens = 0u32;
    for m in selected {
        let idx = memory_items.len();
        let display_text = if m.text.len() > MEMORY_TEXT_BYTES {
            truncate_kv_preview(&m.text)
        } else {
            m.text
        };
        let mut obj = serde_json::Map::new();
        let label = format!("c{idx}");
        obj.insert("id".into(), Value::String(label.clone()));
        obj.insert("text".into(), Value::String(display_text));
        if !m.event_start_ymd.is_empty() {
            let ev_val = if !m.event_end_ymd.is_empty() && m.event_end_ymd != m.event_start_ymd {
                format!("{}..{}", m.event_start_ymd, m.event_end_ymd)
            } else {
                m.event_start_ymd
            };
            obj.insert("event_date".into(), Value::String(ev_val));
        }
        obj.insert("create_time".into(), Value::String(m.create_time));
        let item_val = Value::Object(obj);
        let item_toks = crate::model::estimate_tokens(&item_val.to_string());
        if idx >= 6 && mem_budget_tokens.saturating_add(item_toks) > tier.memory_token_budget {
            break;
        }
        mem_budget_tokens = mem_budget_tokens.saturating_add(item_toks);
        labels.insert(label, m.id);
        memory_items.push(item_val);
    }
    let selected_len = memory_items.len();

    let mut prompt_messages = Vec::with_capacity(batch.segments.len());
    let mut date_hint_texts = Vec::<String>::with_capacity(batch.segments.len());
    for seg in &batch.segments {
        let role_str = match seg.role {
            Role::Assistant => "assistant",
            Role::Tool => "tool",
            Role::User => "user",
        };
        prompt_messages.push(json!({"role": role_str, "content": seg.content}));
        date_hint_texts.push(seg.content.clone());
    }

    let anchor_ts = batch
        .segments
        .last()
        .map(|s| s.created_at_ms)
        .filter(|&ts| ts > 86_400_000)
        .or_else(|| {
            state
                .turn
                .messages
                .iter()
                .find(|m| m.seq == state.job.message_seq)
                .map(|m| m.created_at_ms)
                .filter(|&ts| ts > 86_400_000)
        });
    let ref_date = {
        use chrono::TimeZone;
        anchor_ts
            .and_then(|ms| chrono::Local.timestamp_millis_opt(ms).earliest())
            .map(|dt| dt.date_naive())
            .unwrap_or(today)
    };
    let hint_refs: Vec<&str> = date_hint_texts.iter().map(String::as_str).collect();
    let resolved_dates = crate::dates::resolve_extraction_date_hints(&hint_refs, ref_date, lang);
    let mut ctx_map = serde_json::Map::new();
    ctx_map.insert(
        "reference_date".into(),
        Value::String(crate::dates::format_reference_date(ref_date)),
    );
    if !resolved_dates.is_empty() {
        ctx_map.insert("resolved_dates".into(), json!(resolved_dates));
    }
    if !recent_context.is_empty() {
        ctx_map.insert("recent_context".into(), Value::Array(recent_context));
    }
    ctx_map.insert("messages".into(), Value::Array(prompt_messages));
    ctx_map.insert("memory".into(), Value::Array(memory_items));
    ctx_map.insert(
        "limits".into(),
        json!({
            "memory_text_bytes": MEMORY_TEXT_SOFT_BYTES,
            "recall_trigger_items": RECALL_TRIGGER_ITEMS
        }),
    );
    (labels, Value::Object(ctx_map), active_total, selected_len)
}

pub(crate) fn admit_detailed_with_attempt(
    state: &JobSnapshot,
    output: Value,
    _policy: &Policy,
    public_writer: bool,
    labels: &BTreeMap<String, String>,
    last_attempt: bool,
) -> std::result::Result<MaintenanceUpdate, ValidationFailure> {
    let valid_labels: Vec<String> = labels.keys().cloned().collect();
    if public_writer {
        return Err(ValidationFailure::new(
            Error::Invalid("private_memory_agent_required"),
            "private_memory_agent_required",
            "scope",
            "private memory writes require a private agent",
            "Do not write private memory from the public writer agent.",
            vec![],
        ));
    }
    let mut extracted: Extraction = serde_json::from_value(output).map_err(|e| {
        ValidationFailure::new(
            Error::ModelOutput,
            "invalid_schema",
            "private",
            format!("failed to deserialize private extraction output: {e}"),
            "Return {\"private\": [...]} where each item has evidence, operation, target_ids, text, recall_triggers.",
            valid_labels.to_vec(),
        )
    })?;
    if extracted.private.len() > 16 {
        extracted.private.truncate(16);
    }

    let user_sources: Vec<&str> = state
        .turn
        .messages
        .iter()
        .filter(|m| m.input.role == Role::User && !m.input.content.trim().is_empty())
        .map(|m| m.input.content.as_str())
        .collect();
    let assistant_sources: Vec<&str> = state
        .turn
        .messages
        .iter()
        .filter(|m| m.input.role == Role::Assistant && !m.input.content.trim().is_empty())
        .map(|m| m.input.content.as_str())
        .collect();
    let mut evidence_sources = Vec::with_capacity(user_sources.len() + assistant_sources.len());
    evidence_sources.extend_from_slice(&user_sources);
    evidence_sources.extend_from_slice(&assistant_sources);
    if evidence_sources.is_empty() {
        return Ok(MaintenanceUpdate::default());
    }

    let mut private = state.private.clone();
    let mut deleted_private_ids = Vec::<String>::new();
    let mut merged_private_sources = Vec::<(String, String)>::new();
    let mut touched = BTreeSet::new();
    let now = now_ms();
    let base_event_lang = state
        .turn
        .messages
        .iter()
        .find(|m| m.seq == state.job.message_seq)
        .or_else(|| {
            state
                .turn
                .messages
                .iter()
                .rfind(|m| matches!(m.input.role, Role::User | Role::Assistant))
        })
        .and_then(|m| Lang::parse(&m.input.lang))
        .or_else(|| crate::lang::detect_text_lang(evidence_sources[0]));

    let mut first_salvage_err: Option<ValidationFailure> = None;
    for (idx, mut change) in extracted.private.into_iter().enumerate() {
        if change.operation == Operation::Insert {
            change.target_ids.clear();
        }
        if change.target_ids.len() > 8 {
            if last_attempt {
                change.target_ids.truncate(8);
            } else {
                return Err(ValidationFailure::new(
                    Error::ModelOutput,
                    "too_many_target_ids",
                    format!("private[{idx}].target_ids"),
                    format!("target_ids has {} entries (max 8)", change.target_ids.len()),
                    "Keep at most 8 distinct IDs from memory in target_ids.",
                    valid_labels.to_vec(),
                ));
            }
        }
        if last_attempt {
            let had_raw_targets = !change.target_ids.is_empty();
            let mut valid_tids = Vec::new();
            for id in change.target_ids {
                if state.private.entries.iter().any(|m| m.id == id) && touched.insert(id.clone()) {
                    valid_tids.push(id);
                } else if first_salvage_err.is_none() {
                    first_salvage_err = Some(ValidationFailure::new(
                        Error::ModelOutput,
                        "unknown_target_id",
                        format!("private[{idx}].target_ids"),
                        format!("target id '{}' is invalid or duplicate", id),
                        "Use only distinct existing c0..cN IDs listed in valid_ids.",
                        valid_labels.to_vec(),
                    ));
                }
            }
            if had_raw_targets && valid_tids.is_empty() {
                continue;
            }
            change.target_ids = valid_tids;
        } else {
            for (tid_idx, id) in change.target_ids.iter().enumerate() {
                if !state.private.entries.iter().any(|m| &m.id == id) {
                    return Err(ValidationFailure::new(
                        Error::ModelOutput,
                        "unknown_target_id",
                        format!("private[{idx}].target_ids[{tid_idx}]"),
                        format!("target id '{}' does not exist in memory", id),
                        "Use only existing c0..cN IDs listed in valid_ids, or use operation='insert' with target_ids=[] for a new memory.",
                        valid_labels.to_vec(),
                    ));
                }
                if !touched.insert(id.clone()) {
                    return Err(ValidationFailure::new(
                        Error::ModelOutput,
                        "duplicate_target_id",
                        format!("private[{idx}].target_ids[{tid_idx}]"),
                        format!(
                            "target id '{}' was referenced more than once in this extraction",
                            id
                        ),
                        "List each memory ID at most once across all items in private.",
                        valid_labels.to_vec(),
                    ));
                }
            }
        }

        change.evidence = change.evidence.replace('\0', "").trim().to_owned();
        if change.evidence.is_empty() && evidence_sources.len() == 1 {
            change.evidence = evidence_sources[0].to_owned();
        }
        if !change.evidence.is_empty() {
            if let Ok(restored) =
                super::evidence::restore_private(&change.evidence, &evidence_sources)
            {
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

        if change.operation == Operation::Update
            && change.text.trim().is_empty()
            && !change.target_ids.is_empty()
        {
            change.operation = Operation::Delete;
        }
        if change.operation == Operation::Update
            && change.target_ids.is_empty()
            && !change.text.trim().is_empty()
        {
            change.operation = Operation::Insert;
        }

        if change.operation == Operation::Delete {
            if change.target_ids.is_empty() {
                let err = ValidationFailure::new(
                    Error::ModelOutput,
                    "delete_requires_target_ids",
                    format!("private[{idx}].target_ids"),
                    "operation='delete' requires at least one existing memory ID in target_ids",
                    "Provide the matching c0..cN ID from memory in target_ids, or return {\"private\":[]} if no existing memory matches.",
                    valid_labels.to_vec(),
                );
                if last_attempt {
                    if first_salvage_err.is_none() {
                        first_salvage_err = Some(err);
                    }
                    continue;
                }
                return Err(err);
            }
            let deletable_ids: Vec<String> = change
                .target_ids
                .iter()
                .filter(|target_id| {
                    private
                        .entries
                        .iter()
                        .find(|m| &m.id == *target_id)
                        .is_some_and(|m| !m.is_kv_entry())
                })
                .cloned()
                .collect();
            for target_id in &deletable_ids {
                deleted_private_ids.push(target_id.clone());
            }
            private.entries.retain(|m| !deletable_ids.contains(&m.id));
            continue;
        }

        change.text = change.text.replace('\0', "").trim().to_owned();
        if change.text.is_empty() {
            let err = ValidationFailure::new(
                Error::ModelOutput,
                "empty_memory_text",
                format!("private[{idx}].text"),
                "non-delete private memory item has empty text",
                "Write a non-empty concise memory statement in text, return {\"private\":[]} if no memory change is needed, or set operation='delete' with target_ids to delete an existing memory.",
                valid_labels.to_vec(),
            );
            if last_attempt {
                if first_salvage_err.is_none() {
                    first_salvage_err = Some(err);
                }
                continue;
            }
            return Err(err);
        }
        if change.text.len() > EXPLICIT_PRIVATE_TEXT_BYTES {
            change.text = truncate_clean_utf8(&change.text, EXPLICIT_PRIVATE_TEXT_BYTES);
        }

        let mut previous = state
            .private
            .entries
            .iter()
            .filter(|m| change.target_ids.contains(&m.id))
            .collect::<Vec<_>>();
        if previous.iter().any(|m| m.is_kv_entry()) {
            let had_targets = !change.target_ids.is_empty();
            let protected_kv_texts: Vec<&str> = previous
                .iter()
                .filter(|m| m.is_kv_entry())
                .map(|m| m.text.as_str())
                .collect();
            let protected_kv_ids: BTreeSet<&str> = previous
                .iter()
                .filter(|m| m.is_kv_entry())
                .map(|m| m.id.as_str())
                .collect();
            change
                .target_ids
                .retain(|id| !protected_kv_ids.contains(id.as_str()));
            previous.retain(|m| !m.is_kv_entry());
            if had_targets && change.target_ids.is_empty() {
                let cand_trim = change.text.trim();
                let cand_folded = crate::text_norm::fold_for_search(cand_trim);
                let cand_toks: BTreeSet<String> =
                    crate::text_norm::bm25_tokens(&cand_folded, None)
                        .into_iter()
                        .collect();
                let is_shadow_or_trunc = cand_trim.ends_with("...")
                    || cand_trim.ends_with('…')
                    || protected_kv_texts.iter().any(|kv_txt| {
                        let kv_folded = crate::text_norm::fold_for_search(kv_txt);
                        if !cand_folded.is_empty()
                            && (kv_folded.contains(&cand_folded)
                                || cand_folded.contains(&kv_folded))
                        {
                            return true;
                        }
                        if cand_toks.is_empty() {
                            return false;
                        }
                        let kv_toks: BTreeSet<String> =
                            crate::text_norm::bm25_tokens(&kv_folded, None)
                                .into_iter()
                                .collect();
                        let inter = cand_toks.intersection(&kv_toks).count();
                        let union = cand_toks.union(&kv_toks).count();
                        union > 0
                            && (inter * 100 >= union * 70 || inter * 100 >= cand_toks.len() * 80)
                    });
                if is_shadow_or_trunc {
                    continue;
                }
            }
        }

        let mut triggers =
            crate::retrieval::sanitize_triggers(&change.text, &change.recall_triggers);
        let event_msg = state
            .turn
            .messages
            .iter()
            .find(|m| m.seq == state.job.message_seq)
            .or_else(|| {
                state
                    .turn
                    .messages
                    .iter()
                    .rfind(|m| matches!(m.input.role, Role::User | Role::Assistant))
            });
        let event_ts = event_msg
            .map(|m| m.created_at_ms)
            .filter(|&ts| ts > 0)
            .unwrap_or(now);
        if triggers.is_empty() && !previous.is_empty() {
            let new_toks: BTreeSet<String> = crate::text_norm::bm25_tokens(&change.text, None)
                .into_iter()
                .collect();
            let mut removed_toks = BTreeSet::<String>::new();
            for prev in &previous {
                for tok in crate::text_norm::bm25_tokens(&prev.text, None) {
                    if !new_toks.contains(&tok) {
                        removed_toks.insert(tok);
                    }
                }
            }
            let inherited_triggers = previous
                .iter()
                .flat_map(|m| m.recall_triggers.iter())
                .filter(|t| {
                    removed_toks.is_empty()
                        || !crate::text_norm::bm25_tokens(t, None)
                            .iter()
                            .any(|tok| removed_toks.contains(tok))
                })
                .cloned()
                .collect::<Vec<_>>();
            triggers = crate::retrieval::sanitize_triggers(&change.text, &inherited_triggers);
        }
        if previous.len() == 1
            && previous[0].text == change.text
            && previous[0].recall_triggers == triggers
        {
            continue;
        }
        if previous.is_empty() {
            if let Some(existing_index) =
                private.entries.iter().position(|m| m.text == change.text)
            {
                if private.entries[existing_index].is_kv_entry() {
                    continue;
                }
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
                let triggers_changed = merged != existing.recall_triggers;
                if triggers_changed {
                    private.entries[existing_index].recall_triggers = merged;
                    private.entries[existing_index].updated_at_ms =
                        event_ts.max(existing.updated_at_ms).max(existing.created_at_ms);
                    let confirm_ts = now.max(existing.created_at_ms.saturating_add(1));
                    private.entries[existing_index].usage.last_confirmed_at_ms = Some(
                        private.entries[existing_index]
                            .usage
                            .last_confirmed_at_ms
                            .map_or(confirm_ts, |old| old.max(confirm_ts)),
                    );
                    private.entries[existing_index].source_thread_id =
                        state.job.scope.thread_id.clone();
                    private.entries[existing_index].source_turn_id = state.job.turn_id.clone();
                    if !change.evidence.is_empty() {
                        private.entries[existing_index].evidence = change.evidence.clone();
                    }
                }
                continue;
            }
        }
        let inherited = crate::memory::strongest(previous.iter().copied(), now);
        let existing = private
            .entries
            .iter()
            .find(|m| {
                !m.is_kv_entry() && m.text == change.text && !change.target_ids.contains(&m.id)
            })
            .cloned();
        private
            .entries
            .retain(|m| !change.target_ids.contains(&m.id));
        if let Some(existing) = existing {
            for target_id in &change.target_ids {
                merged_private_sources.push((target_id.clone(), existing.id.clone()));
            }
            let best = crate::memory::strongest(
                previous.iter().copied().chain(std::iter::once(&existing)),
                now,
            )
            .ok_or_else(|| {
                ValidationFailure::new(
                    Error::ModelOutput,
                    "merge_candidate_missing",
                    format!("private[{idx}]"),
                    "failed to resolve strongest memory candidate",
                    "Retry with valid target_ids.",
                    valid_labels.to_vec(),
                )
            })?;
            if let Some(retained) = private.entries.iter_mut().find(|m| m.id == existing.id) {
                retained.usage = best.usage.clone();
                let confirm_ts = now.max(retained.created_at_ms.saturating_add(1));
                retained.usage.last_confirmed_at_ms = Some(
                    retained
                        .usage
                        .last_confirmed_at_ms
                        .map_or(confirm_ts, |old| old.max(confirm_ts)),
                );
                retained.usage.retention_protected |=
                    previous.iter().any(|m| crate::memory::is_protected_memory(m));
                retained.last_accessed_at_ms = best.last_accessed_at_ms;
                retained.recall_triggers = crate::retrieval::sanitize_triggers(
                    &retained.text,
                    &triggers
                        .iter()
                        .chain(retained.recall_triggers.iter())
                        .cloned()
                        .collect::<Vec<_>>(),
                );
                retained.validity_date = String::new();
                retained.updated_at_ms =
                    event_ts.max(retained.updated_at_ms).max(retained.created_at_ms);
                retained.source_thread_id = state.job.scope.thread_id.clone();
                retained.source_turn_id = state.job.turn_id.clone();
                if !change.evidence.is_empty() {
                    retained.evidence = change.evidence.clone();
                }
                retained.usage.retention_protected |= crate::memory::is_protected_memory(retained);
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
        for target_id in &change.target_ids {
            if target_id != &id {
                merged_private_sources.push((target_id.clone(), id.clone()));
            }
        }
        let base_created_ms = inherited.map_or(state.turn.completed_at_ms, |m| m.created_at_ms);
        let mut next_usage = inherited.map_or_else(MemoryUsage::default, |m| m.usage.clone());
        if !previous.is_empty() {
            let confirm_ts = now.max(base_created_ms.saturating_add(1));
            next_usage.last_confirmed_at_ms = Some(
                next_usage
                    .last_confirmed_at_ms
                    .map_or(confirm_ts, |old| old.max(confirm_ts)),
            );
        }
        next_usage.retention_protected |= previous
            .iter()
            .any(|m| crate::memory::is_protected_memory(m));
        let is_from_user = if user_sources.is_empty() {
            false
        } else if assistant_sources.is_empty() || change.evidence.is_empty() {
            true
        } else {
            user_sources.iter().any(|u| u.contains(&change.evidence))
                || super::evidence::restore_private(&change.evidence, &user_sources).is_ok()
        };
        let (ev_start, ev_end, ev_kind) = crate::dates::extract_event_time_metadata(&change.text);
        let mut new_entry = MemoryEntry {
            id,
            text: change.text,
            kind: MemoryKind::Memory,
            created_at_ms: inherited.map_or(state.turn.completed_at_ms, |m| m.created_at_ms),
            create_time: inherited
                .map(|m| m.create_time.clone())
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| date_string_from_ms(state.turn.completed_at_ms)),
            validity_date: String::new(),
            updated_at_ms: state
                .turn
                .completed_at_ms
                .max(inherited.map_or(0, |m| m.updated_at_ms)),
            last_accessed_at_ms: inherited.map_or(now, |m| m.last_accessed_at_ms),
            usage: next_usage,
            source_thread_id: state.job.scope.thread_id.clone(),
            source_turn_id: state.job.turn_id.clone(),
            evidence: change.evidence,
            user_asserted: is_from_user || inherited.is_some_and(|m| m.user_asserted),
            recall_triggers: triggers,
            namespace: String::new(),
            memory_key: String::new(),
            row_revision: if previous.len() == 1 {
                previous[0].row_revision.saturating_add(1).max(1)
            } else {
                1
            },
            event_start_ymd: ev_start,
            event_end_ymd: ev_end,
            temporal_kind: ev_kind,
        };
        if previous.is_empty()
            && new_entry.event_start_ymd.is_empty()
            && new_entry.temporal_kind.is_empty()
            && !new_entry.evidence.is_empty()
        {
            if let Some(ymd) = backfill_single_day_event_from_evidence(
                &new_entry,
                state.turn.completed_at_ms,
                now,
                base_event_lang,
            ) {
                new_entry.event_start_ymd = ymd.clone();
                new_entry.event_end_ymd = ymd;
                new_entry.temporal_kind = "point".to_owned();
            }
        }
        new_entry.usage.retention_protected |= crate::memory::is_protected_memory(&new_entry);
        private.entries.push(new_entry);
    }
    crate::memory::enforce_limit_at(&mut private, now, 0);
    let changed_count = changed_memory_entries(&state.private.entries, &private.entries);
    let changed = changed_count > 0;
    if !changed && deleted_private_ids.is_empty() {
        if let Some(err) = first_salvage_err {
            return Err(err);
        }
    }
    if changed {
        private.changes_since_review = private.changes_since_review.saturating_add(changed_count);
    }
    Ok(MaintenanceUpdate {
        private: changed.then_some(private),
        deleted_private_ids: if changed {
            deleted_private_ids
        } else {
            vec![]
        },
        merged_private_sources: if changed {
            merged_private_sources
        } else {
            vec![]
        },
        memory_extracted: changed,
        ..Default::default()
    })
}

fn backfill_single_day_event_from_evidence(
    entry: &MemoryEntry,
    turn_completed_at_ms: i64,
    fallback_now_ms: i64,
    lang: Option<Lang>,
) -> Option<String> {
    use regex::Regex;
    use std::sync::OnceLock;
    static CAL: OnceLock<Option<crate::dates::Calendar>> = OnceLock::new();
    static STATIVE_RE: OnceLock<Regex> = OnceLock::new();
    if crate::memory::is_protected_memory(entry) {
        return None;
    }
    let folded = crate::text_norm::fold_for_search(&entry.text);
    if crate::memory::is_core_durable_predicate(entry, &folded) {
        return None;
    }
    let stative_re = STATIVE_RE.get_or_init(|| {
        Regex::new(r"(?i)(?:有.{1,6}(?:个|名|位|只)|是.{1,12}人|\b(?:has|have|is\s+a|are\s+|speaks?|owns?|drives?)\b)")
            .expect("valid stative_re")
    });
    if stative_re.is_match(&entry.text) {
        return None;
    }
    let cal = CAL
        .get_or_init(|| crate::dates::Calendar::new().ok())
        .as_ref()?;
    let anchor_ms = if turn_completed_at_ms > 0 {
        turn_completed_at_ms
    } else {
        fallback_now_ms
    };
    let turn_today = crate::memory::today_for_retention(anchor_ms);
    let ext = cal.extract_fallback_dates_for_lang(&entry.evidence, turn_today, lang);
    if ext.windows.len() == 1
        && !ext.date_terms.is_empty()
        && ext.windows[0].start == ext.windows[0].end
    {
        Some(ext.windows[0].start.format("%Y-%m-%d").to_string())
    } else {
        None
    }
}
