use crate::{
    contract::*,
    error::{Error, Result},
    memory_stages::call,
    model::Model,
    shared::Policy,
};
use serde::Deserialize;
use serde_json::json;
use tokio::time::Instant;

const SUMMARY_HEADER_ZH: &str = "##已经总结过的对话摘要:\n";
const REFINED_HEADER_ZH: &str = "\n\n##已经进行的对话精炼:\n";
const SUMMARY_HEADER_LATIN: &str = "## Summary:\n";
const REFINED_HEADER_LATIN: &str = "\n\n## Notes:\n";

fn section_headers(lang: &str) -> (&'static str, &'static str) {
    if lang.is_empty() || lang == "zh-Hans" {
        (SUMMARY_HEADER_ZH, REFINED_HEADER_ZH)
    } else {
        (SUMMARY_HEADER_LATIN, REFINED_HEADER_LATIN)
    }
}

pub fn render(doc: &NoteDocument) -> String {
    let summaries = doc
        .summaries
        .iter()
        .map(|n| n.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let refined = doc
        .refined
        .iter()
        .map(|n| n.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    if doc.version == 1 || doc.has_sections {
        let (summary_header, refined_header) = section_headers(&doc.lang);
        format!("{summary_header}{summaries}{refined_header}{refined}")
    } else {
        [summaries, refined]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n")
    }
}

pub struct SummaryBudget {
    pub max_bytes: usize,
    pub storage_bytes: usize,
    pub target_bytes: usize,
    pub retry_target_bytes: usize,
    pub retry_prompt_cap_bytes: usize,
    pub fallback_body_bytes: usize,
}

impl SummaryBudget {
    pub fn from_max_bytes(max_bytes: usize) -> Self {
        let max_bytes = max_bytes.clamp(1024, 65536);
        let storage_bytes = max_bytes.saturating_add(NOTE_REFINED_BYTES + 1);
        let max_post_compress = max_bytes.saturating_sub(NOTE_REFINED_BYTES + 1);
        let target_bytes = (max_bytes.saturating_mul(3) / 4)
            .min(max_post_compress)
            .max(256);
        let retry_target_bytes = (target_bytes.saturating_mul(1800) / 3072).clamp(160, target_bytes);
        let retry_prompt_cap_bytes = (retry_target_bytes.saturating_mul(8) / 9).max(120);
        let fallback_body_bytes = (target_bytes.saturating_mul(2) / 3)
            .min(target_bytes.saturating_sub(80))
            .max(120);
        Self {
            max_bytes,
            storage_bytes,
            target_bytes,
            retry_target_bytes,
            retry_prompt_cap_bytes,
            fallback_body_bytes,
        }
    }
}

pub fn summary_storage_bytes(max_bytes: usize) -> usize {
    SummaryBudget::from_max_bytes(max_bytes).storage_bytes
}

pub fn validate_summary_with_max_bytes(summary: &Summary, max_bytes: usize) -> Result<()> {
    let storage_limit = summary_storage_bytes(max_bytes);
    let doc = &summary.document;
    if summary.text.len() > storage_limit
        || summary.text.contains('\0')
        || serde_json::to_vec(doc)?.len() > 1024 * 1024
        || doc.summaries.len() + doc.refined.len() > storage_limit
        || doc.recent_omissions.len() > 32
        || doc.version > 2
    {
        return Err(Error::Invalid("invalid_note_document"));
    }
    if doc.version > 0
        && (summary.text != render(doc)
            || doc.summaries.iter().chain(&doc.refined).any(|n| {
                n.text.trim().is_empty()
                    || n.text.contains('\0')
                    || n.first_seq > n.last_seq
                    || n.anchors.len() > 64
                    || n.anchors
                        .iter()
                        .any(|a| a.is_empty() || !n.text.contains(a))
            })
            || (doc.version == 2
                && doc
                    .refined
                    .iter()
                    .any(|n| n.text.len() > NOTE_REFINED_BYTES || n.text.contains(['\n', '\r']))))
    {
        return Err(Error::Invalid("invalid_note_document"));
    }
    Ok(())
}

fn import_legacy(state: &JobSnapshot) -> NoteDocument {
    if state.summary.document.version == 2 {
        return state.summary.document.clone();
    }
    let mut doc = NoteDocument {
        version: 2,
        compression_count: state.summary.document.compression_count,
        ..Default::default()
    };
    if !state.summary.text.is_empty() {
        doc.summaries.push(NoteItem {
            text: state.summary.text.clone(),
            anchors: vec![],
            first_seq: 0,
            last_seq: state.summary.through_seq,
        });
    }
    doc
}

#[derive(Default, Deserialize)]
struct Refined {
    #[serde(default)]
    has_value: bool,
    #[serde(default)]
    refined_dialogue: String,
}

pub fn truncate_refinement(text: &str) -> String {
    if text.len() <= NOTE_REFINED_BYTES {
        return text.to_owned();
    }
    let mut end = NOTE_REFINED_BYTES - 3;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &text[..end])
}

async fn refine(
    model: &dyn Model,
    policy_rules: &Policy,
    state: &JobSnapshot,
    deadline: Instant,
) -> Result<Option<NoteItem>> {
    let messages = state
        .turn
        .messages
        .iter()
        .filter(|m| m.input.role != Role::Tool)
        .collect::<Vec<_>>();
    let users = messages
        .iter()
        .filter(|m| m.input.role == Role::User)
        .map(|m| m.input.content.as_str())
        .collect::<Vec<_>>();
    let rules = crate::private_policy::rules()?;
    if users.is_empty()
        || users.iter().all(|s| rules.no_information(s))
        || users.iter().any(|s| policy_rules.contains_credentials(s))
    {
        return Ok(None);
    }
    let output = crate::model::normalize_output(
        "note_refine",
        call(
            model,
            "note_refine",
            json!({
                "lang": turn_lang(&state.turn),
                "messages":messages.iter().map(|m| json!({"role":m.input.role,"content":m.input.content})).collect::<Vec<_>>()
            }),
            deadline,
        )
        .await?,
    );
    let output: Refined = serde_json::from_value(output)?;
    if !output.has_value {
        return Ok(None);
    }
    let cleaned = output.refined_dialogue.replace('\0', "");
    if cleaned.trim().is_empty() {
        return Ok(None);
    }
    let line = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    Ok(Some(NoteItem {
        text: truncate_refinement(&line),
        anchors: vec![],
        first_seq: state.turn.messages.first().map_or(0, |m| m.seq),
        last_seq: state.turn.messages.last().map_or(0, |m| m.seq),
    }))
}

fn build_compressed_doc(doc: &NoteDocument, text: String) -> NoteDocument {
    let mut after = doc.clone();
    after.version = 2;
    after.has_sections = true;
    after.summaries = vec![NoteItem {
        text,
        anchors: vec![],
        first_seq: doc
            .summaries
            .iter()
            .chain(&doc.refined)
            .map(|n| n.first_seq)
            .min()
            .unwrap_or(0),
        last_seq: doc
            .summaries
            .iter()
            .chain(&doc.refined)
            .map(|n| n.last_seq)
            .max()
            .unwrap_or(0),
    }];
    after.refined.clear();
    after.compression_count = after.compression_count.saturating_add(1);
    after
}

#[cfg(test)]
fn evict_oldest_to_budget(doc: &NoteDocument, previous: &str) -> Result<NoteDocument> {
    evict_oldest_to_budget_with_budget(doc, previous, &SummaryBudget::from_max_bytes(WINDOW_BYTES))
}

fn evict_oldest_to_budget_with_budget(
    doc: &NoteDocument,
    previous: &str,
    budget: &SummaryBudget,
) -> Result<NoteDocument> {
    let summary_lines: Vec<&str> = doc
        .summaries
        .iter()
        .flat_map(|n| n.text.lines())
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("##"))
        .collect();
    let refined_lines: Vec<&str> = doc
        .refined
        .iter()
        .flat_map(|n| n.text.lines())
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("##"))
        .collect();
    let mut kept_summary: Vec<String> = Vec::new();
    let mut summary_bytes = 0usize;
    let mut dropped = 0u64;
    if !summary_lines.is_empty() && !refined_lines.is_empty() {
        let summary_cap = (budget.fallback_body_bytes * 35 / 100).max(80);
        for line in &summary_lines {
            let needed = line.len() + usize::from(!kept_summary.is_empty());
            if summary_bytes + needed <= summary_cap {
                kept_summary.push((*line).to_owned());
                summary_bytes += needed;
            } else {
                dropped = dropped.saturating_add(1);
            }
        }
    }
    let tail_source: Vec<&str> = if !kept_summary.is_empty() {
        refined_lines
    } else {
        previous
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with("##"))
            .collect()
    };
    let tail_budget = budget
        .fallback_body_bytes
        .saturating_sub(summary_bytes + usize::from(!kept_summary.is_empty()));
    let mut kept_tail: Vec<String> = Vec::new();
    let mut kept_tail_bytes = 0usize;
    for line in tail_source.iter().rev() {
        let needed = line.len() + usize::from(!kept_tail.is_empty());
        if kept_tail_bytes + needed <= tail_budget {
            kept_tail.push((*line).to_owned());
            kept_tail_bytes += needed;
        } else if kept_tail.is_empty() && kept_summary.is_empty() {
            let mut start = line.len().saturating_sub(tail_budget);
            while start < line.len() && !line.is_char_boundary(start) {
                start += 1;
            }
            let tail = line[start..].trim();
            if tail.is_empty() {
                return Err(Error::Invalid("note_compression_budget"));
            }
            kept_tail.push(tail.to_owned());
            dropped = dropped.saturating_add(1);
        } else {
            dropped = dropped.saturating_add(1);
        }
    }
    kept_tail.reverse();
    kept_summary.extend(kept_tail);
    if kept_summary.is_empty() {
        return Err(Error::Invalid("note_compression_budget"));
    }
    let mut after = build_compressed_doc(doc, kept_summary.join("\n"));
    after.omitted_items = after.omitted_items.saturating_add(dropped);
    let size = render(&after).len();
    if size > budget.target_bytes
        || size >= previous.len()
        || size + NOTE_REFINED_BYTES + 1 > budget.max_bytes
    {
        return Err(Error::Invalid("note_compression_budget"));
    }
    Ok(after)
}

async fn compress(
    model: &dyn Model,
    doc: &NoteDocument,
    lang: &str,
    attempts: u32,
    budget: &SummaryBudget,
    deadline: Instant,
) -> Result<NoteDocument> {
    let previous = render(doc);
    let target_bytes = if attempts >= 2 {
        budget.retry_target_bytes
    } else {
        budget.target_bytes
    };
    let mut payload = json!({"lang": lang, "notes": previous, "max_bytes": target_bytes});
    if attempts >= 2 {
        payload["strict_shrink"] = json!(true);
        let prompt_cap = budget.retry_prompt_cap_bytes;
        payload["instruction"] = if lang == "zh-Hans" {
            json!(format!("上次压缩超出字节上限，必须大幅删减低优先级与过时内容、合并同主题并严禁重复，将正文严格控制在{prompt_cap} UTF-8字节以内。"))
        } else {
            json!(format!("The previous compression exceeded the byte budget. Aggressively trim low-priority and outdated details, merge same-topic items, never repeat sentences, and keep the body strictly under {prompt_cap} UTF-8 bytes."))
        };
    }
    let result = match call(model, "note_compress", payload, deadline).await {
        Ok(value) => value,
        Err(Error::ModelOutput) if attempts >= 3 => {
            tracing::warn!(
                stage = "note_compress",
                status = "call_model_output_fallback_eviction",
                attempts
            );
            return evict_oldest_to_budget_with_budget(doc, &previous, budget);
        }
        Err(err) => return Err(err),
    };
    let raw = result.as_str().ok_or(Error::ModelOutput)?.replace('\0', "");
    let mut text = raw.trim();
    if let Some(inner) = text.strip_prefix("```").and_then(|s| s.strip_suffix("```")) {
        let inner = inner.trim();
        text = inner
            .strip_prefix("markdown")
            .or_else(|| inner.strip_prefix("text"))
            .or_else(|| inner.strip_prefix("md"))
            .unwrap_or(inner)
            .trim();
    }
    let cleaned_lines = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("##"))
        .collect::<Vec<_>>()
        .join("\n");
    let text = cleaned_lines.trim();
    let looks_like_json = (text.starts_with('{') || text.starts_with('['))
        && serde_json::from_str::<serde_json::Value>(text)
            .is_ok_and(|v| v.is_object() || v.is_array());
    if text.is_empty() || text.contains("##") || looks_like_json {
        if attempts >= 3 {
            tracing::warn!(
                stage = "note_compress",
                status = "invalid_output_fallback_eviction",
                attempts
            );
            return evict_oldest_to_budget_with_budget(doc, &previous, budget);
        }
        return Err(Error::ModelOutput);
    }
    let after = build_compressed_doc(doc, text.into());
    let size = render(&after).len();
    if size > budget.target_bytes
        || size >= previous.len()
        || size + NOTE_REFINED_BYTES + 1 > budget.max_bytes
    {
        if attempts >= 3 {
            tracing::warn!(
                stage = "note_compress",
                status = "budget_fallback_eviction",
                attempts,
                model_size = size,
                previous_size = previous.len()
            );
            return evict_oldest_to_budget_with_budget(doc, &previous, budget);
        }
        return Err(Error::Invalid("note_compression_budget"));
    }
    Ok(after)
}

pub async fn summarize_with_budget_and_langfuse(
    model: &dyn Model,
    policy_rules: &Policy,
    state: &JobSnapshot,
    deadline: Instant,
    summary_max_bytes: usize,
    langfuse: &crate::langfuse::LangfuseClient,
) -> Result<MaintenanceUpdate> {
    let budget = SummaryBudget::from_max_bytes(summary_max_bytes);
    let mut doc = import_legacy(state);
    let lang = turn_lang(&state.turn);
    if doc.lang.is_empty() && lang != "zh-Hans" {
        doc.lang = lang.to_owned();
    }
    let before_bytes = render(&doc).len();
    let mut compressed = false;
    let mut after_compress_bytes = before_bytes;
    if before_bytes > budget.max_bytes {
        let comp_start = chrono::Utc::now();
        let comp_res = compress(model, &doc, lang, state.job.attempts, &budget, deadline).await;
        let comp_end = chrono::Utc::now();
        if let Some(ctx) = crate::langfuse::current_trace() {
            if ctx.sampled && langfuse.is_enabled() {
                let (level, status_message, out_bytes, status) = match &comp_res {
                    Ok(next) => {
                        let b = render(next).len();
                        ("DEFAULT", None, Some(b), "ok")
                    }
                    Err(e) => ("ERROR", Some(e.to_string()), None, "error"),
                };
                langfuse.record_span(crate::langfuse::SpanRecord {
                    id: None,
                    trace_id: ctx.trace_id,
                    parent_observation_id: ctx.parent_observation_id,
                    name: "notes.compress".into(),
                    start_time: comp_start,
                    end_time: comp_end,
                    input: Some(json!({"before_bytes": before_bytes, "max_bytes": budget.max_bytes, "lang": lang, "attempt": state.job.attempts})),
                    output: Some(json!({"after_bytes": out_bytes, "status": status})),
                    metadata: json!({"module": "notes", "before_bytes": before_bytes, "after_bytes": out_bytes, "max_bytes": budget.max_bytes}),
                    level,
                    status_message,
                });
            }
        }
        doc = comp_res?;
        compressed = true;
        after_compress_bytes = render(&doc).len();
    }
    let refine_start = chrono::Utc::now();
    let refine_res = refine(model, policy_rules, state, deadline).await;
    let refine_end = chrono::Utc::now();
    if let Some(ctx) = crate::langfuse::current_trace() {
        if ctx.sampled && langfuse.is_enabled() {
            let (level, status_message, has_value, refined_len) = match &refine_res {
                Ok(Some(item)) => ("DEFAULT", None, true, item.text.len()),
                Ok(None) => ("DEFAULT", Some("no_value_or_filtered".into()), false, 0),
                Err(e) => ("ERROR", Some(e.to_string()), false, 0),
            };
            langfuse.record_span(crate::langfuse::SpanRecord {
                id: None,
                trace_id: ctx.trace_id,
                parent_observation_id: ctx.parent_observation_id,
                name: "notes.refine".into(),
                start_time: refine_start,
                end_time: refine_end,
                input: Some(json!({"turn_id": state.turn.turn_id, "lang": lang, "message_count": state.turn.messages.len()})),
                output: Some(json!({"has_value": has_value, "refined_bytes": refined_len})),
                metadata: json!({"module": "notes", "compressed": compressed, "before_bytes": before_bytes, "after_compress_bytes": after_compress_bytes, "max_bytes": budget.max_bytes}),
                level,
                status_message,
            });
        }
    }
    if let Some(item) = refine_res? {
        if let Some(existing) = doc
            .refined
            .iter_mut()
            .find(|n| n.first_seq == item.first_seq)
        {
            *existing = item;
        } else {
            doc.refined.push(item);
        }
    }
    let summary = Summary {
        text: render(&doc),
        document: doc,
        through_seq: state.turn.messages.iter().map(|m| m.seq).max().unwrap_or(0),
        revision: state.summary.revision,
        updated_at_ms: now_ms(),
    };
    validate_summary_with_max_bytes(&summary, budget.max_bytes)?;
    Ok(MaintenanceUpdate {
        summary: Some(summary),
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory_stages::policy;

    #[test]
    fn refinement_limit_includes_ellipsis_and_handles_utf8_boundaries() {
        for text in [
            "a".repeat(NOTE_REFINED_BYTES),
            "a".repeat(NOTE_REFINED_BYTES + 1),
            "中".repeat(NOTE_REFINED_BYTES / 3 + 1),
            "🙂".repeat(NOTE_REFINED_BYTES / 4 + 1),
        ] {
            let result = truncate_refinement(&text);
            assert!(result.len() <= NOTE_REFINED_BYTES);
            if text.len() > NOTE_REFINED_BYTES {
                assert!(result.ends_with("..."));
                assert!(text.starts_with(result.strip_suffix("...").unwrap()));
            } else {
                assert_eq!(result, text);
            }
        }
    }

    #[test]
    fn sliding_window_eviction_keeps_newest_within_budget() {
        let mut doc = NoteDocument {
            version: 2,
            ..Default::default()
        };
        let mut lines = Vec::new();
        for i in 0..100 {
            let text = format!("第{i:02}条记录：项目进度与预算核对事项。");
            doc.refined.push(NoteItem {
                text: text.clone(),
                anchors: vec![],
                first_seq: i,
                last_seq: i,
            });
            lines.push(text);
        }
        let previous = render(&doc);
        assert!(previous.len() > WINDOW_BYTES);
        let evicted = evict_oldest_to_budget(&doc, &previous).unwrap();
        let rendered = render(&evicted);
        assert!(rendered.len() <= policy().unwrap().note_target_bytes);
        assert!(rendered.contains("第99条记录"));
        assert!(!rendered.contains("第00条记录"));
        assert!(evicted.omitted_items > 0);
    }
}
