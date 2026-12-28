use super::ValidationFailure;
use crate::{
    contract::*,
    error::Error,
    lang::Lang,
    lifecycle::stable_id,
    shared::{Operation, Policy},
};
use regex::Regex;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

#[derive(Default, Deserialize)]
pub(crate) struct Extraction {
    #[serde(default)]
    private: Vec<Change>,
}
#[derive(Default, Deserialize)]
struct Change {
    #[serde(default)]
    operation: Operation,
    #[serde(default)]
    text: String,
    #[serde(default)]
    evidence: String,
    #[serde(default)]
    target_ids: Vec<String>,
    #[serde(default)]
    recall_triggers: Vec<String>,
    #[serde(default, alias = "validity_days")]
    validity_date: String,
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

pub const EXTRACTION_BM25_CANDIDATES: usize = 30;
pub const EXTRACTION_RECENT_CANDIDATES: usize = 5;
pub const EXTRACTION_SCORE_CANDIDATES: usize = 5;
pub const EXTRACTION_MAX_CANDIDATES: usize =
    EXTRACTION_BM25_CANDIDATES + EXTRACTION_RECENT_CANDIDATES + EXTRACTION_SCORE_CANDIDATES;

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

fn target_user_messages(state: &JobSnapshot) -> Vec<&Message> {
    if state.job.message_seq > 0 {
        let matched: Vec<&Message> = state
            .turn
            .messages
            .iter()
            .filter(|m| m.input.role == Role::User && m.seq == state.job.message_seq)
            .collect();
        if !matched.is_empty() {
            return matched;
        }
    }
    state
        .turn
        .messages
        .iter()
        .filter(|m| m.input.role == Role::User)
        .collect()
}

const KV_PROMPT_PREVIEW_BYTES: usize = 512;

fn truncate_kv_preview(text: &str) -> String {
    if text.len() <= KV_PROMPT_PREVIEW_BYTES {
        return text.to_owned();
    }
    let mut end = KV_PROMPT_PREVIEW_BYTES.saturating_sub(3);
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &text[..end])
}

pub(crate) fn labels_and_context_with_stats(
    state: &JobSnapshot,
    today: chrono::NaiveDate,
) -> (BTreeMap<String, String>, Value, usize, usize) {
    let active_owned: Vec<MemoryEntry> = active_entries_as_of(state, today)
        .into_iter()
        .cloned()
        .collect();
    let active_total = active_owned.len();
    let effective_total = state.private.total_entries.max(active_total);
    let corpus_size = state.private.partial.then_some(effective_total);
    let users = target_user_messages(state);
    let query = users
        .iter()
        .map(|m| m.input.content.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let lang = users
        .iter()
        .find_map(|m| crate::lang::Lang::parse(&m.input.lang))
        .or_else(|| crate::lang::detect_text_lang(&query));
    let now = now_ms();
    let selected = if effective_total <= EXTRACTION_MAX_CANDIDATES {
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
        let mut picked = crate::retrieval::rank_for_lang_with_corpus(
            &query,
            &active_owned,
            false,
            now,
            EXTRACTION_BM25_CANDIDATES,
            lang,
            corpus_size,
        );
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
        picked.extend(
            recent_remaining
                .into_iter()
                .take(EXTRACTION_RECENT_CANDIDATES)
                .cloned(),
        );
        let mut score_remaining = active_owned
            .iter()
            .filter(|m| !picked.iter().any(|p| p.id == m.id))
            .collect::<Vec<_>>();
        score_remaining.sort_by(|a, b| crate::memory::compare(b, a, now));
        picked.extend(
            score_remaining
                .into_iter()
                .take(EXTRACTION_SCORE_CANDIDATES)
                .cloned(),
        );
        picked
    };
    let selected_len = selected.len();
    let labels = selected
        .iter()
        .enumerate()
        .map(|(i, m)| (format!("c{i}"), m.id.clone()))
        .collect();
    let memory_items = selected
        .into_iter()
        .enumerate()
        .map(|(i, m)| {
            let mut obj = serde_json::Map::new();
            obj.insert("id".into(), Value::String(format!("c{i}")));
            let display_text = if m.text.len() > MEMORY_TEXT_BYTES {
                truncate_kv_preview(&m.text)
            } else {
                m.text
            };
            obj.insert("text".into(), Value::String(display_text));
            if !m.recall_triggers.is_empty() {
                obj.insert("recall_triggers".into(), json!(m.recall_triggers));
            }
            if !m.validity_date.is_empty() {
                obj.insert("validity_date".into(), Value::String(m.validity_date));
            }
            obj.insert("create_time".into(), Value::String(m.create_time));
            Value::Object(obj)
        })
        .collect::<Vec<_>>();
    let ctx = json!({
        "messages": users.into_iter().map(|m| json!({"role": m.input.role, "content": m.input.content})).collect::<Vec<_>>(),
        "memory": memory_items,
        "limits": {
            "memory_text_bytes": MEMORY_TEXT_SOFT_BYTES,
            "recall_trigger_items": RECALL_TRIGGER_ITEMS
        }
    });
    (labels, ctx, active_total, selected_len)
}

fn is_blanket_forget_all(users: &[&str]) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(concat!(
            r"(?i)",
            r"(?:忘记|忘掉|删除|清除|清空)(?:所有|全部|一切)",
            r"|\b(?:delete|erase|forget|clear)\s+(?:all|everything|every\s+memory)\b",
            r"|\balles\s+(?:l[öo]schen|vergessen)\b",
            r"|\btout\s+(?:oublier|supprimer|effacer)\b",
            r"|\b(?:cancella|dimentica)\s+tutto\b",
            r"|\b(?:borrar|olvidar)\s+todo\b",
        ))
        .expect("valid blanket forget regex")
    });
    users.iter().any(|u| re.is_match(u))
}

fn is_generic_subject_token(tok: &str) -> bool {
    matches!(
        tok,
        "用户" | "user" | "benutz" | "benutzer" | "nutz" | "nutzer" | "utilis" | "utent" | "usuari"
    )
}

fn clause_tokens(text: &str, lang: Option<Lang>) -> BTreeSet<String> {
    crate::text_norm::bm25_tokens(text, lang)
        .into_iter()
        .filter(|t| !is_generic_subject_token(t))
        .collect()
}

fn cjk_char_count(text: &str) -> usize {
    let trimmed = text.trim_start_matches("用户").trim_start_matches('我');
    trimmed
        .chars()
        .filter(|&c| crate::text_norm::is_cjk_char(c))
        .count()
}

fn is_zh_modifier_clause(clause: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "地点", "时间", "位于", "每次", "其中", "需要", "记得", "用于", "原因", "因为", "所以",
        "以便", "每年", "每月", "每周", "每天", "或者", "否则", "如果", "假如", "但", "不过",
        "只是",
    ];
    let trimmed = clause.trim();
    PREFIXES.iter().any(|p| trimmed.starts_with(p))
}

fn split_independent_clauses(text: &str, lang: Option<Lang>) -> Vec<String> {
    static SPLIT_RE: OnceLock<Regex> = OnceLock::new();
    let re = SPLIT_RE.get_or_init(|| {
        Regex::new(concat!(
            r"(?i)",
            r"(?:[；;。]",
            r"|,?\s+(?:and|und|et|e|y|sowie)\s+",
            r"|，(?:也|还|并|同时|而且|并且|另外)?",
            r"|同时|而且|并且|并在|也在|还会|也会)",
        ))
        .expect("valid clause split regex")
    });
    let mut merged: Vec<String> = Vec::new();
    for raw in re.split(text) {
        let piece = raw.trim();
        if piece.is_empty() {
            continue;
        }
        if crate::text_norm::contains_cjk(piece) && is_zh_modifier_clause(piece) {
            if let Some(prev) = merged.last_mut() {
                prev.push('，');
                prev.push_str(piece);
                continue;
            }
        }
        merged.push(piece.to_owned());
    }
    if merged.len() < 2 {
        return Vec::new();
    }
    let substantial = |c: &str| {
        if crate::text_norm::contains_cjk(c) {
            cjk_char_count(c) >= 4
        } else {
            clause_tokens(c, lang).len() >= 2
        }
    };
    if merged.iter().filter(|c| substantial(c)).count() < 2 {
        return Vec::new();
    }
    merged.into_iter().filter(|c| substantial(c)).collect()
}

fn partial_retraction_guard(
    old_text: &str,
    users: &[&str],
    lang: Option<Lang>,
) -> Option<String> {
    if is_blanket_forget_all(users) {
        return None;
    }
    let clauses = split_independent_clauses(old_text, lang);
    if clauses.len() < 2 {
        return None;
    }
    let user_joined = users.join(" ");
    let user_toks = clause_tokens(&user_joined, lang);
    if user_toks.is_empty() {
        return None;
    }
    let mut touched = 0usize;
    let mut untouched = Vec::new();
    for clause in clauses {
        let ctoks = clause_tokens(&clause, lang);
        if ctoks.iter().any(|t| user_toks.contains(t)) {
            touched += 1;
        } else {
            untouched.push(clause);
        }
    }
    if touched >= 1 && !untouched.is_empty() {
        Some(untouched.join("; "))
    } else {
        None
    }
}

pub(crate) fn admit_detailed(
    state: &JobSnapshot,
    output: Value,
    policy: &Policy,
    public_writer: bool,
    labels: &BTreeMap<String, String>,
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
            "Return {\"private\": [...]} where each item has operation, target_ids, text, recall_triggers, validity_date, evidence.",
            valid_labels.to_vec(),
        )
    })?;
    if extracted.private.len() > 16 {
        extracted.private.truncate(16);
    }
    let users = target_user_messages(state)
        .into_iter()
        .map(|m| m.input.content.as_str())
        .collect::<Vec<_>>();
    if users.is_empty() {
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
                .rfind(|m| m.input.role == Role::User)
        })
        .and_then(|m| Lang::parse(&m.input.lang))
        .or_else(|| crate::lang::detect_text_lang(users[0]));
    let label_for_id = |id: &str| -> String {
        labels
            .iter()
            .find_map(|(k, v)| (v == id).then(|| k.clone()))
            .unwrap_or_else(|| id.to_owned())
    };
    for (idx, mut change) in extracted.private.into_iter().enumerate() {
        if change.operation == Operation::Insert {
            change.target_ids.clear();
        }
        if change.target_ids.len() > 8 {
            return Err(ValidationFailure::new(
                Error::ModelOutput,
                "too_many_target_ids",
                format!("private[{idx}].target_ids"),
                format!("target_ids has {} entries (max 8)", change.target_ids.len()),
                "Keep at most 8 distinct IDs from memory in target_ids.",
                valid_labels.to_vec(),
            ));
        }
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
                    format!("target id '{}' was referenced more than once in this extraction", id),
                    "List each memory ID at most once across all items in private.",
                    valid_labels.to_vec(),
                ));
            }
        }
        change.evidence = change.evidence.replace('\0', "").trim().to_owned();
        if change.evidence.is_empty() && users.len() == 1 {
            change.evidence = users[0].to_owned();
        }
        if !change.evidence.is_empty() {
            if let Ok(restored) = super::evidence::restore_private(&change.evidence, &users) {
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
        if policy.contains_credentials(&change.evidence)
            || policy.contains_credentials(&change.text)
            || users.iter().any(|source| policy.contains_credentials(source))
        {
            continue;
        }
        let is_partial_retract_attempt = change.target_ids.len() == 1
            && ((change.operation == Operation::Delete && policy.user_allows_delete(&users))
                || (change.operation == Operation::Update
                    && change.text.trim().is_empty()
                    && policy.user_has_explicit_negation_or_retraction(&users)));
        if is_partial_retract_attempt {
            if let Some(old_entry) = state
                .private
                .entries
                .iter()
                .find(|m| m.id == change.target_ids[0])
            {
                if !old_entry.is_kv_entry() {
                    let check_lang =
                        base_event_lang.or_else(|| crate::lang::detect_text_lang(&old_entry.text));
                    if let Some(untouched) =
                        partial_retraction_guard(&old_entry.text, &users, check_lang)
                    {
                        let label = label_for_id(&old_entry.id);
                        return Err(ValidationFailure::new(
                            Error::ModelOutput,
                            "partial_retraction_requires_update",
                            format!("private[{idx}].operation"),
                            format!(
                                "memory '{label}' ('{}') contains multiple independent facts and the user only retracted part of it; deleting the entire memory or leaving text empty would lose '{untouched}'",
                                old_entry.text
                            ),
                            format!(
                                "Do NOT use operation='delete' and do NOT leave text empty. Return operation='update' with target_ids=['{label}'], writing ONLY the unaffected remaining fact(s) (around '{untouched}') in text, completely omitting the cancelled/dropped item (never write '(quit/cancelled X)')."
                            ),
                            valid_labels.to_vec(),
                        ));
                    }
                }
            }
        }
        if change.operation == Operation::Update
            && change.text.trim().is_empty()
            && !change.target_ids.is_empty()
            && policy.user_has_explicit_negation_or_retraction(&users)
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
                return Err(ValidationFailure::new(
                    Error::ModelOutput,
                    "delete_requires_target_ids",
                    format!("private[{idx}].target_ids"),
                    "operation='delete' requires at least one existing memory ID in target_ids",
                    "Provide the matching c0..cN ID from memory in target_ids, or return {\"private\":[]} if no existing memory matches.",
                    valid_labels.to_vec(),
                ));
            }
            if !policy.user_allows_delete(&users) {
                continue;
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
        let allow_partial_retract_update = change.operation == Operation::Update
            && change.target_ids.len() == 1
            && !change.text.trim().is_empty()
            && state
                .private
                .entries
                .iter()
                .find(|m| m.id == change.target_ids[0])
                .is_some_and(|old_entry| {
                    let check_lang =
                        base_event_lang.or_else(|| crate::lang::detect_text_lang(&old_entry.text));
                    partial_retraction_guard(&old_entry.text, &users, check_lang).is_some()
                });
        if !allow_partial_retract_update
            && !change.evidence.is_empty()
            && policy.forget_is_asserted(&change.evidence, &users)
        {
            continue;
        }
        change.text = change.text.replace('\0', "").trim().to_owned();
        if change.text.is_empty() {
            return Err(ValidationFailure::new(
                Error::ModelOutput,
                "empty_memory_text",
                format!("private[{idx}].text"),
                "non-delete private memory item has empty text",
                "Write a non-empty concise memory statement in text, return {\"private\":[]} if the user merely restated an existing fact with no change, or set operation='delete' with target_ids only if the user explicitly retracted or cancelled the memory.",
                valid_labels.to_vec(),
            ));
        }
        let admits_text = crate::private_policy::rules()
            .map_err(|error| {
                ValidationFailure::new(
                    error,
                    "private_policy_invalid",
                    "policy",
                    "failed to load private policy rules",
                    "Internal policy configuration error.",
                    vec![],
                )
            })?
            .admits(&change.text);
        if !admits_text {
            continue;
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
                        union > 0 && (inter * 100 >= union * 70 || inter * 100 >= cand_toks.len() * 80)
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
                    .rfind(|m| m.input.role == Role::User)
            });
        let event_ts = event_msg
            .map(|m| m.created_at_ms)
            .filter(|&ts| ts > 0)
            .unwrap_or(now);
        let event_date = {
            use chrono::TimeZone;
            event_msg
                .and_then(|m| chrono::Local.timestamp_millis_opt(m.created_at_ms).earliest())
                .map(|dt| dt.date_naive())
                .unwrap_or_else(|| chrono::Local::now().date_naive())
        };
        let event_lang = event_msg
            .and_then(|m| crate::lang::Lang::parse(&m.input.lang))
            .or_else(|| crate::lang::detect_text_lang(&change.validity_date))
            .or_else(|| crate::lang::detect_text_lang(users[0]));
        let mut validity_date = crate::dates::resolve_validity_date_at_for_lang(
            &change.validity_date,
            event_date,
            event_lang,
        )
        .unwrap_or_default();
        if validity_date.is_empty() {
            let validity_source = if !change.evidence.trim().is_empty() {
                change.evidence.as_str()
            } else {
                users[0]
            };
            if let Some(inferred) = crate::dates::infer_future_validity_date(
                validity_source,
                &change.text,
                event_date,
                event_lang,
            ) {
                validity_date = inferred;
            }
        }
        if !validity_date.is_empty()
            && !previous.is_empty()
            && previous.iter().all(|m| m.validity_date.is_empty())
        {
            change.target_ids.clear();
            previous.clear();
        }
        if triggers.is_empty() && !previous.is_empty() {
            let mut inherited_triggers = previous
                .iter()
                .flat_map(|m| m.recall_triggers.iter().cloned())
                .collect::<Vec<_>>();
            if allow_partial_retract_update {
                let user_joined = users.join(" ");
                let user_toks = clause_tokens(&user_joined, base_event_lang);
                let kept_toks = clause_tokens(&change.text, base_event_lang);
                let retracted_toks: BTreeSet<String> = user_toks
                    .into_iter()
                    .filter(|t| !kept_toks.contains(t))
                    .collect();
                if !retracted_toks.is_empty() {
                    inherited_triggers.retain(|tr| {
                        let tr_toks = clause_tokens(tr, base_event_lang);
                        tr_toks.is_empty() || tr_toks.is_disjoint(&retracted_toks)
                    });
                }
            }
            triggers = crate::retrieval::sanitize_triggers(&change.text, &inherited_triggers);
        }
        if previous.len() == 1
            && previous[0].text == change.text
            && previous[0].recall_triggers == triggers
            && previous[0].validity_date == validity_date
        {
            continue;
        }
        if previous.is_empty() {
            if let Some(existing_index) = private.entries.iter().position(|m| m.text == change.text)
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
                let validity_changed = validity_date != existing.validity_date;
                if triggers_changed {
                    private.entries[existing_index].recall_triggers = merged;
                }
                if validity_changed {
                    private.entries[existing_index].validity_date = validity_date;
                }
                if triggers_changed || validity_changed {
                    private.entries[existing_index].updated_at_ms =
                        event_ts.max(existing.updated_at_ms).max(existing.created_at_ms);
                    private.entries[existing_index].usage.last_confirmed_at_ms = Some(
                        private.entries[existing_index]
                            .usage
                            .last_confirmed_at_ms
                            .map_or(now, |old| old.max(now)),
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
            .find(|m| !m.is_kv_entry() && m.text == change.text && !change.target_ids.contains(&m.id))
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
                retained.usage.last_confirmed_at_ms = Some(
                    retained
                        .usage
                        .last_confirmed_at_ms
                        .map_or(now, |old| old.max(now)),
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
                retained.validity_date = validity_date;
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
        let mut next_usage = inherited.map_or_else(MemoryUsage::default, |m| m.usage.clone());
        next_usage.last_confirmed_at_ms = Some(
            next_usage
                .last_confirmed_at_ms
                .map_or(now, |old| old.max(now)),
        );
        next_usage.retention_protected |= previous
            .iter()
            .any(|m| crate::memory::is_protected_memory(m));
        let mut new_entry = MemoryEntry {
            id,
            text: change.text,
            kind: MemoryKind::Memory,
            created_at_ms: inherited.map_or(state.turn.completed_at_ms, |m| m.created_at_ms),
            create_time: inherited
                .map(|m| m.create_time.clone())
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| date_string_from_ms(state.turn.completed_at_ms)),
            validity_date,
            updated_at_ms: state
                .turn
                .completed_at_ms
                .max(inherited.map_or(0, |m| m.updated_at_ms)),
            last_accessed_at_ms: inherited.map_or(now, |m| m.last_accessed_at_ms),
            usage: next_usage,
            source_thread_id: state.job.scope.thread_id.clone(),
            source_turn_id: state.job.turn_id.clone(),
            evidence: change.evidence,
            user_asserted: true,
            recall_triggers: triggers,
            namespace: String::new(),
            memory_key: String::new(),
            row_revision: if previous.len() == 1 {
                previous[0].row_revision.saturating_add(1).max(1)
            } else {
                1
            },
        };
        new_entry.usage.retention_protected |= crate::memory::is_protected_memory(&new_entry);
        private.entries.push(new_entry);
    }
    crate::memory::enforce_capacity(&mut private);
    let changed_count = changed_memory_entries(&state.private.entries, &private.entries);
    let changed = changed_count > 0;
    if changed {
        private.changes_since_review = private.changes_since_review.saturating_add(changed_count);
    }
    Ok(MaintenanceUpdate {
        private: changed.then_some(private),
        deleted_private_ids: if changed { deleted_private_ids } else { vec![] },
        merged_private_sources: if changed {
            merged_private_sources
        } else {
            vec![]
        },
        memory_extracted: changed,
        ..Default::default()
    })
}
