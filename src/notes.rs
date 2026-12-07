//! Refine exactly one completed turn; compress the existing note before appending.
use crate::{
    contract::*,
    error::{Error, Result},
    memory_stages::{call, policy},
    model::Model,
    shared::Policy,
};
use serde::Deserialize;
use serde_json::json;
use tokio::time::Instant;

const SUMMARY_HEADER: &str = "##已经总结过的对话摘要:\n";
const REFINED_HEADER: &str = "\n\n##已经进行的对话精炼:\n";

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
        format!("{SUMMARY_HEADER}{summaries}{REFINED_HEADER}{refined}")
    } else {
        [summaries, refined]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n")
    }
}

pub fn validate_summary(summary: &Summary) -> Result<()> {
    let doc = &summary.document;
    if summary.text.len() > NOTE_STORAGE_BYTES
        || summary.text.contains('\0')
        || serde_json::to_vec(doc)?.len() > 1024 * 1024
        || doc.summaries.len() + doc.refined.len() > NOTE_STORAGE_BYTES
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
    // Preserve the exact previous projection, including old headers, until compression.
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

/// The suffix is included in the 200-byte contract; never split a UTF-8 code point.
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
    // Existing deterministic credential/noise gates remain before model admission.
    // A substantive assistant answer may carry entities, so do not apply the private-memory durability gate.
    if users.is_empty()
        || users.iter().all(|s| rules.no_information(s))
        || messages
            .iter()
            .any(|m| policy_rules.contains_credentials(&m.input.content))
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
        if !output.refined_dialogue.is_empty() {
            return Err(Error::ModelOutput);
        }
        return Ok(None);
    }
    if output.refined_dialogue.contains('\0') || output.refined_dialogue.trim().is_empty() {
        return Err(Error::ModelOutput);
    }
    let line = output
        .refined_dialogue
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    Ok(Some(NoteItem {
        text: truncate_refinement(&line),
        anchors: vec![],
        first_seq: state.turn.messages.first().map_or(0, |m| m.seq),
        last_seq: state.turn.messages.last().map_or(0, |m| m.seq),
    }))
}

const RETRY_TARGET_BYTES: usize = 1800;
const FALLBACK_BODY_BYTES: usize = 2048;

const QUALIFIER_EQUIV_GROUPS: &[&[&str]] = &[
    &["每日", "每天", "daily", "täglich"],
    &["每周", "weekly", "wöchentlich"],
    &["每月", "monthly"],
    &["每年", "yearly"],
    &["已完成", "已经完成", "completed", "abgeschlossen"],
];

fn qualifier_supported(original_lower: &str, term_lower: &str) -> bool {
    if original_lower.contains(term_lower) {
        return true;
    }
    QUALIFIER_EQUIV_GROUPS
        .iter()
        .find(|group| group.contains(&term_lower))
        .is_some_and(|group| group.iter().any(|alias| original_lower.contains(alias)))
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

/// Deterministic anti-deadlock fallback used only on final retry after repeated
/// `note_compression_budget` rejections: keep the newest non-header lines within
/// `FALLBACK_BODY_BYTES` so the thread can continue making progress.
fn evict_oldest_to_budget(doc: &NoteDocument, previous: &str) -> Result<NoteDocument> {
    let lines: Vec<&str> = previous
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("##"))
        .collect();
    let mut kept: Vec<String> = Vec::new();
    let mut kept_bytes = 0usize;
    let mut dropped = 0u64;
    for line in lines.iter().rev() {
        let needed = line.len() + usize::from(!kept.is_empty());
        if kept_bytes + needed <= FALLBACK_BODY_BYTES {
            kept.push((*line).to_owned());
            kept_bytes += needed;
        } else if kept.is_empty() {
            // Single oversized paragraph: keep its UTF-8-safe tail within budget.
            let mut start = line.len().saturating_sub(FALLBACK_BODY_BYTES);
            while start < line.len() && !line.is_char_boundary(start) {
                start += 1;
            }
            let tail = line[start..].trim();
            if tail.is_empty() {
                return Err(Error::Invalid("note_compression_budget"));
            }
            kept.push(tail.to_owned());
            dropped = dropped.saturating_add(1);
        } else {
            dropped = dropped.saturating_add(1);
        }
    }
    if kept.is_empty() {
        return Err(Error::Invalid("note_compression_budget"));
    }
    kept.reverse();
    let mut after = build_compressed_doc(doc, kept.join("\n"));
    after.omitted_items = after.omitted_items.saturating_add(dropped);
    let size = render(&after).len();
    if size > policy()?.note_target_bytes
        || size >= previous.len()
        || size + NOTE_REFINED_BYTES + 1 > WINDOW_BYTES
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
    deadline: Instant,
) -> Result<NoteDocument> {
    let previous = render(doc);
    let target_bytes = if attempts >= 2 {
        RETRY_TARGET_BYTES.min(policy()?.note_target_bytes)
    } else {
        policy()?.note_target_bytes
    };
    let mut payload = json!({"lang": lang, "notes": previous, "max_bytes": target_bytes});
    if attempts >= 2 {
        payload["strict_shrink"] = json!(true);
        payload["instruction"] = json!(
            "上次压缩超出字节上限，必须大幅删减低优先级与过时内容、合并同主题并严禁重复，将正文严格控制在1600 UTF-8字节以内。"
        );
    }
    let result = call(model, "note_compress", payload, deadline).await?;
    let text = result.as_str().ok_or(Error::ModelOutput)?.trim();
    if text.is_empty()
        || text.contains('\0')
        || text.contains("##")
        || text.starts_with("```")
        || text.starts_with(['{', '['])
    {
        return Err(Error::ModelOutput);
    }
    let original = previous.to_lowercase();
    let compressed = text.to_lowercase();
    if policy()?.note_guarded_qualifiers.iter().any(|term| {
        let term = term.to_lowercase();
        compressed.contains(&term) && !qualifier_supported(&original, &term)
    }) {
        return Err(Error::Invalid("note_unsupported_qualifier"));
    }
    let after = build_compressed_doc(doc, text.into());
    let size = render(&after).len();
    // On initial and second attempts, fail fast and let the job retry with stricter
    // budget instructions. On the final retry (attempts >= 3), fall back to
    // deterministic oldest-first sliding-window eviction so a dense thread never
    // permanently deadlocks above 4KB.
    if size > policy()?.note_target_bytes
        || size >= previous.len()
        || size + NOTE_REFINED_BYTES + 1 > WINDOW_BYTES
    {
        if attempts >= 3 {
            tracing::warn!(
                stage = "note_compress",
                status = "budget_fallback_eviction",
                attempts,
                model_size = size,
                previous_size = previous.len()
            );
            return evict_oldest_to_budget(doc, &previous);
        }
        return Err(Error::Invalid("note_compression_budget"));
    }
    Ok(after)
}

pub async fn summarize(
    model: &dyn Model,
    policy_rules: &Policy,
    state: &JobSnapshot,
    deadline: Instant,
) -> Result<MaintenanceUpdate> {
    let mut doc = import_legacy(state);
    if render(&doc).len() > WINDOW_BYTES {
        doc = compress(
            model,
            &doc,
            turn_lang(&state.turn),
            state.job.attempts,
            deadline,
        )
        .await?;
    }
    if let Some(item) = refine(model, policy_rules, state, deadline).await? {
        doc.refined.push(item);
    }
    let summary = Summary {
        text: render(&doc),
        document: doc,
        through_seq: state.turn.messages.iter().map(|m| m.seq).max().unwrap_or(0),
        revision: state.summary.revision,
        updated_at_ms: now_ms(),
    };
    validate_summary(&summary)?;
    Ok(MaintenanceUpdate {
        summary: Some(summary),
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refinement_limit_includes_ellipsis_and_handles_utf8_boundaries() {
        for text in [
            "a".repeat(200),
            "a".repeat(201),
            "中".repeat(67),
            "🙂".repeat(60),
        ] {
            let result = truncate_refinement(&text);
            assert!(result.len() <= 200);
            if text.len() > 200 {
                assert!(result.ends_with("..."));
                assert!(text.starts_with(result.strip_suffix("...").unwrap()));
            } else {
                assert_eq!(result, text);
            }
        }
    }

    #[test]
    fn qualifier_equivalence_allows_synonyms_but_blocks_inventions() {
        assert!(qualifier_supported("每天早半片", "每日"));
        assert!(qualifier_supported("每日早半片", "每天"));
        assert!(qualifier_supported("洗牙已完成", "已经完成"));
        assert!(!qualifier_supported("周六去医院复查，尚未完成", "每日"));
        assert!(!qualifier_supported("周六去医院复查，尚未完成", "已完成"));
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
