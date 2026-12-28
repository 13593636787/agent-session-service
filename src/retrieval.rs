use crate::{
    contract::{
        MemoryEntry, Role, Turn, RECALL_TRIGGER_BYTES, RECALL_TRIGGER_ITEMS,
        RECALL_TRIGGER_TEXT_BYTES,
    },
    lang::Lang,
    memory,
};
use std::collections::{BTreeMap, BTreeSet};

const K1: f64 = 1.2;
pub(crate) const B_TEXT: f64 = 0.75;
pub(crate) const B_TRIGGERS: f64 = 0.25;
pub(crate) const TEXT_FIELD_WEIGHT: f64 = 0.75;
pub(crate) const TRIGGER_FIELD_WEIGHT: f64 = 0.45;
const FALLBACK_SCORE_BOOST: f64 = 0.12;
const FALLBACK_RELATIVE_CUTOFF: f64 = 0.45;
const FALLBACK_CONTEXT_RELATIVE_CUTOFF: f64 = 0.55;
const NORM_CUR_FLOOR: f64 = 0.18;
const NORM_CTX_FLOOR: f64 = 0.22;
const SINGLE_BIGRAM_WEAK_NORM_CEILING: f64 = 0.60;
const SINGLE_BIGRAM_CTX_RATIO: f64 = 1.8;
const CTX_W_USER: f64 = 1.0;
const CTX_B_USER: f64 = 0.75;
const CTX_W_ASST: f64 = 0.85;
const CTX_B_ASST: f64 = 0.75;
const CTX_W_TOOL: f64 = 0.50;
const CTX_B_TOOL: f64 = 0.25;
const CTX_INTERSECT_BOOST: f64 = 0.85;
const CTX_PRIMARY_BOOST: f64 = 0.35;
const CTX_PRONOUN_ZERO_INTERSECT_MAX_TERMS: usize = 6;
const CTX_PRONOUN_ZERO_INTERSECT_MIN_CTX_NORM: f64 = 0.50;

#[derive(Debug, Clone, Default)]
struct Bm25fDocDetail {
    raw_score: f64,
    norm_score: f64,
    matched_terms: usize,
    matched_non_cjk_bigram: bool,
}

#[derive(Debug, Clone, Default)]
pub struct CandidatePoolTrace {
    pub bm25_channel_count: usize,
    pub context_channel_count: usize,
    pub score_channel_count: usize,
    pub small_bank_short_circuit: bool,
    pub cur_filler_clean: crate::text_norm::QueryFillerCleanResult,
    pub ctx_filler_clean: crate::text_norm::QueryFillerCleanResult,
}

#[derive(Debug, Clone)]
pub struct FallbackCandidateScoreTrace {
    pub id: String,
    pub cur_raw: f64,
    pub cur_norm: f64,
    pub ctx_raw: f64,
    pub ctx_norm: f64,
    pub hotness_u: f64,
    pub hybrid_score: f64,
    pub matched_cur_terms: usize,
    pub matched_ctx_terms: usize,
    pub kept: bool,
}

#[derive(Debug, Clone, Default)]
pub struct FallbackRankTrace {
    pub branch: &'static str,
    pub bank_size: usize,
    pub idf_max: f64,
    pub norm_cur_floor: f64,
    pub norm_ctx_floor: f64,
    pub max_cur_raw: f64,
    pub max_cur_norm: f64,
    pub best_cur_matched_terms: usize,
    pub best_cur_only_single_cjk_bigram: bool,
    pub cur_clean_token_count: usize,
    pub max_ctx_raw: f64,
    pub max_ctx_norm: f64,
    pub best_ctx_matched_terms: usize,
    pub has_pronoun: bool,
    pub intersection_count: usize,
    pub single_bigram_override: bool,
    pub pronoun_zero_intersection_override: bool,
    pub single_bigram_ctx_ratio: f64,
    pub relative_cutoff_ratio: f64,
    pub top_hybrid_score: f64,
    pub effective_cutoff_score: f64,
    pub effective_limit: usize,
    pub pre_cutoff_count: usize,
    pub post_cutoff_count: usize,
    pub dropped_by_relative_cutoff: usize,
    pub cur_filler_clean: crate::text_norm::QueryFillerCleanResult,
    pub ctx_filler_clean: crate::text_norm::QueryFillerCleanResult,
    pub top_candidates: Vec<FallbackCandidateScoreTrace>,
}

fn idf_max_for_bank(document_count: usize) -> f64 {
    if document_count == 0 {
        return 1.0;
    }
    (1.0 + (document_count as f64 - 0.5) / 1.5).ln().max(f64::EPSILON)
}

fn is_cjk_bigram(term: &str) -> bool {
    let mut chars = term.chars();
    matches!(
        (chars.next(), chars.next(), chars.next()),
        (Some(a), Some(b), None)
            if crate::text_norm::is_cjk_char(a) && crate::text_norm::is_cjk_char(b)
    )
}

pub(crate) fn tokens_for_lang(text: &str, lang: Option<Lang>) -> Vec<String> {
    crate::text_norm::bm25_tokens(text, lang)
}

fn tokens_for_lang_with_overlay(
    text: &str,
    lang: Option<Lang>,
    text_overlay: Option<&crate::rsi::TextOverlayHarness>,
) -> Vec<String> {
    crate::text_norm::bm25_tokens_with_overlay(text, lang, text_overlay)
}

fn tokens(text: &str) -> Vec<String> {
    tokens_for_lang(text, None)
}

fn average_length(docs: &[Vec<String>]) -> f64 {
    (docs.iter().map(Vec::len).sum::<usize>() as f64 / docs.len().max(1) as f64).max(1.0)
}

fn winsorized_average_length(docs: &[Vec<String>], cap: usize) -> f64 {
    (docs
        .iter()
        .map(|d| d.len().min(cap))
        .sum::<usize>() as f64
        / docs.len().max(1) as f64)
        .max(1.0)
}

fn average_trigger_length(trigger_docs: &[Vec<String>], entries: &[MemoryEntry]) -> f64 {
    let mut sum = 0usize;
    let mut count = 0usize;
    for (doc, entry) in trigger_docs.iter().zip(entries.iter()) {
        if entry.text.len() > crate::contract::MEMORY_TEXT_BYTES && doc.is_empty() {
            continue;
        }
        sum += doc.len();
        count += 1;
    }
    if count == 0 {
        return 1.0;
    }
    (sum as f64 / count as f64).max(1.0)
}

pub fn query_centered_preview(
    text: &str,
    query: &str,
    lang: Option<Lang>,
    max_bytes: usize,
) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let query_terms: BTreeSet<String> = tokens_for_lang(query, lang).into_iter().collect();
    let mut best_span: Option<(usize, usize, usize)> = None;
    if !query_terms.is_empty() {
        let mut offset = 0usize;
        for segment in text.split_inclusive('\n') {
            let trimmed = segment.trim();
            if !trimmed.is_empty() {
                let line_tokens: BTreeSet<String> =
                    tokens_for_lang(trimmed, lang).into_iter().collect();
                let hits = query_terms
                    .iter()
                    .filter(|term| line_tokens.contains(*term))
                    .count();
                if hits > 0
                    && best_span.is_none_or(|(_, _, prev_hits)| hits > prev_hits)
                {
                    best_span = Some((offset, offset + segment.len(), hits));
                }
            }
            offset += segment.len();
        }
    }
    let snap_floor = |mut pos: usize| -> usize {
        pos = pos.min(text.len());
        while pos > 0 && !text.is_char_boundary(pos) {
            pos -= 1;
        }
        pos
    };
    let snap_ceil = |mut pos: usize| -> usize {
        pos = pos.min(text.len());
        while pos < text.len() && !text.is_char_boundary(pos) {
            pos += 1;
        }
        pos
    };
    if let Some((hit_start, hit_end, _)) = best_span {
        if hit_start > 120 {
            let prefix_end = snap_floor(120);
            let prefix = text[..prefix_end].trim_end();
            let sep = "\n...\n";
            let remain = max_bytes.saturating_sub(prefix.len() + sep.len() + 3);
            if remain >= 64 {
                let hit_len = hit_end.saturating_sub(hit_start);
                let pad = remain.saturating_sub(hit_len) / 2;
                let win_start = snap_ceil(hit_start.saturating_sub(pad));
                let win_end = snap_floor(win_start.saturating_add(remain));
                let body = text[win_start..win_end].trim();
                if !body.is_empty() {
                    let tail = if win_end < text.len() { "..." } else { "" };
                    return format!("{prefix}{sep}{body}{tail}");
                }
            }
        }
    }
    let end = snap_floor(max_bytes);
    format!("{}...", text[..end].trim_end())
}

fn bm25_scores_docs(query: &str, docs: &[Vec<String>]) -> Vec<f64> {
    let query = tokens(query).into_iter().collect::<BTreeSet<_>>();
    let avg = average_length(docs);
    let frequencies = query
        .iter()
        .map(|term| (term, docs.iter().filter(|d| d.contains(term)).count()))
        .collect::<BTreeMap<_, _>>();
    let specific = frequencies
        .iter()
        .filter(|(_, df)| **df > 0 && **df * 2 <= docs.len())
        .map(|(term, _)| *term)
        .collect::<Vec<_>>();
    docs.iter()
        .map(|doc| {
            if (docs.len() >= 10 && specific.is_empty())
                || (!specific.is_empty() && !specific.iter().any(|term| doc.contains(term)))
            {
                return 0.0;
            }
            frequencies
                .iter()
                .map(|(term, df)| {
                    let tf = doc.iter().filter(|t| *t == *term).count() as f64;
                    let idf =
                        (1.0 + (docs.len() as f64 - *df as f64 + 0.5) / (*df as f64 + 0.5)).ln();
                    let normalized_tf = tf / (1.0 - B_TEXT + B_TEXT * doc.len() as f64 / avg);
                    idf * normalized_tf * (K1 + 1.0) / (normalized_tf + K1)
                })
                .sum()
        })
        .collect()
}

pub fn bm25_scores(query: &str, entries: &[MemoryEntry]) -> Vec<f64> {
    let docs = entries.iter().map(|m| tokens(&m.text)).collect::<Vec<_>>();
    bm25_scores_docs(query, &docs)
}

pub fn bm25_scores_for_texts_lang(
    query: &str,
    texts: &[String],
    lang: Option<Lang>,
) -> Vec<f64> {
    let document_count = texts.len();
    if document_count == 0 {
        return Vec::new();
    }
    let effective = lang.or_else(|| crate::lang::detect_text_lang(query));
    let query_terms = tokens_for_lang(query, effective)
        .into_iter()
        .collect::<BTreeSet<_>>();
    if query_terms.is_empty() {
        return vec![0.0; document_count];
    }
    let docs = texts
        .iter()
        .map(|text| tokens_for_lang(text, effective))
        .collect::<Vec<_>>();
    let avg = average_length(&docs);
    let frequencies = query_terms
        .iter()
        .map(|term| (term, docs.iter().filter(|d| d.contains(term)).count()))
        .collect::<BTreeMap<_, _>>();
    docs.iter()
        .map(|doc| {
            frequencies
                .iter()
                .map(|(term, df)| {
                    if *df == 0 {
                        return 0.0;
                    }
                    let tf = doc.iter().filter(|t| *t == *term).count() as f64;
                    if tf == 0.0 {
                        return 0.0;
                    }
                    let idf = (1.0
                        + (document_count as f64 - *df as f64 + 0.5) / (*df as f64 + 0.5))
                        .ln();
                    let normalized_tf = tf / (1.0 - B_TEXT + B_TEXT * doc.len() as f64 / avg);
                    idf * normalized_tf * (K1 + 1.0) / (normalized_tf + K1)
                })
                .sum()
        })
        .collect()
}

pub fn bm25f_scores(query: &str, entries: &[MemoryEntry]) -> Vec<f64> {
    bm25f_scores_for_lang(query, entries, None)
}

fn bm25f_details_for_lang(
    query: &str,
    entries: &[MemoryEntry],
    lang: Option<Lang>,
) -> Vec<Bm25fDocDetail> {
    let snap = crate::rsi::active_profile();
    bm25f_details_for_lang_with_overlay(
        query,
        entries,
        lang,
        snap.as_deref().map(|s| &s.text_overlay),
    )
}

fn bm25f_details_for_lang_with_overlay(
    query: &str,
    entries: &[MemoryEntry],
    lang: Option<Lang>,
    text_overlay: Option<&crate::rsi::TextOverlayHarness>,
) -> Vec<Bm25fDocDetail> {
    bm25f_details_for_lang_with_overlay_and_corpus(query, entries, lang, text_overlay, None)
}

fn bm25f_details_for_lang_with_overlay_and_corpus(
    query: &str,
    entries: &[MemoryEntry],
    lang: Option<Lang>,
    text_overlay: Option<&crate::rsi::TextOverlayHarness>,
    corpus_size: Option<usize>,
) -> Vec<Bm25fDocDetail> {
    let effective = lang.or_else(|| crate::lang::detect_text_lang(query));
    let text_docs = entries
        .iter()
        .map(|m| tokens_for_lang_with_overlay(&m.text, effective, text_overlay))
        .collect::<Vec<_>>();
    let trigger_docs = entries
        .iter()
        .map(|m| {
            let mut toks = m
                .recall_triggers
                .iter()
                .flat_map(|t| tokens_for_lang_with_overlay(t, effective, text_overlay))
                .collect::<Vec<_>>();
            if !m.memory_key.is_empty() {
                toks.extend(tokens_for_lang_with_overlay(
                    &m.memory_key,
                    effective,
                    text_overlay,
                ));
            }
            toks
        })
        .collect::<Vec<_>>();
    let query_terms = tokens_for_lang_with_overlay(query, effective, text_overlay)
        .into_iter()
        .collect::<BTreeSet<_>>();
    let document_count = entries.len();
    if document_count == 0 || query_terms.is_empty() {
        return vec![Bm25fDocDetail::default(); document_count];
    }
    let effective_doc_count = corpus_size.unwrap_or(document_count).max(document_count);
    let avg_text = winsorized_average_length(&text_docs, 128);
    let avg_triggers = average_trigger_length(&trigger_docs, entries);
    let idf_max = idf_max_for_bank(effective_doc_count);
    let frequencies = query_terms
        .iter()
        .map(|term| {
            let df = (0..document_count)
                .filter(|&index| {
                    text_docs[index].contains(term) || trigger_docs[index].contains(term)
                })
                .count();
            (term, df)
        })
        .collect::<BTreeMap<_, _>>();
    let specific = frequencies
        .iter()
        .filter(|(_, df)| **df > 0 && **df * 2 <= effective_doc_count)
        .map(|(term, _)| *term)
        .collect::<Vec<_>>();

    let all_universal = effective_doc_count >= 10
        && frequencies
            .values()
            .all(|&df| df == 0 || df == effective_doc_count);

    (0..document_count)
        .map(|index| {
            let has_specific = specific.is_empty()
                || specific.iter().any(|term| {
                    text_docs[index].contains(term) || trigger_docs[index].contains(term)
                });
            if all_universal || !has_specific {
                return Bm25fDocDetail::default();
            }
            let mut detail = Bm25fDocDetail::default();
            for (term, df) in &frequencies {
                if *df == 0 {
                    continue;
                }
                let text_tf = text_docs[index].iter().filter(|t| *t == *term).count() as f64;
                let trigger_tf =
                    trigger_docs[index].iter().filter(|t| *t == *term).count() as f64;
                let raw_text_ratio = text_docs[index].len() as f64 / avg_text;
                let text_ratio = if entries[index].text.len() > crate::contract::MEMORY_TEXT_BYTES {
                    raw_text_ratio.min(3.5)
                } else {
                    raw_text_ratio
                };
                let normalized_text_tf = text_tf / (1.0 - B_TEXT + B_TEXT * text_ratio);
                let normalized_trigger_tf = trigger_tf
                    / (1.0 - B_TRIGGERS
                        + B_TRIGGERS * trigger_docs[index].len() as f64 / avg_triggers);
                let fielded_tf = TEXT_FIELD_WEIGHT * normalized_text_tf
                    + TRIGGER_FIELD_WEIGHT * normalized_trigger_tf;
                if fielded_tf == 0.0 {
                    continue;
                }
                let idf = (1.0
                    + (effective_doc_count as f64 - *df as f64 + 0.5) / (*df as f64 + 0.5))
                    .ln();
                let tf_sat = fielded_tf * (K1 + 1.0) / (fielded_tf + K1);
                detail.raw_score += idf * tf_sat;
                detail.norm_score += (idf / idf_max) * tf_sat;
                detail.matched_terms += 1;
                if !is_cjk_bigram(term) {
                    detail.matched_non_cjk_bigram = true;
                }
            }
            detail
        })
        .collect()
}

pub fn bm25f_scores_for_lang(
    query: &str,
    entries: &[MemoryEntry],
    lang: Option<Lang>,
) -> Vec<f64> {
    bm25f_details_for_lang(query, entries, lang)
        .into_iter()
        .map(|d| d.raw_score)
        .collect()
}

pub fn bm25f_scores_for_lang_with_corpus(
    query: &str,
    entries: &[MemoryEntry],
    lang: Option<Lang>,
    corpus_size: Option<usize>,
) -> Vec<f64> {
    let snap = crate::rsi::active_profile();
    bm25f_details_for_lang_with_overlay_and_corpus(
        query,
        entries,
        lang,
        snap.as_deref().map(|s| &s.text_overlay),
        corpus_size,
    )
    .into_iter()
    .map(|d| d.raw_score)
    .collect()
}

pub fn rank(
    query: &str,
    entries: &[MemoryEntry],
    hybrid: bool,
    now: i64,
    limit: usize,
) -> Vec<MemoryEntry> {
    rank_for_lang(query, entries, hybrid, now, limit, None)
}

pub fn rank_for_lang(
    query: &str,
    entries: &[MemoryEntry],
    hybrid: bool,
    now: i64,
    limit: usize,
    lang: Option<Lang>,
) -> Vec<MemoryEntry> {
    rank_for_lang_with_corpus(query, entries, hybrid, now, limit, lang, None)
}

pub fn rank_for_lang_with_corpus(
    query: &str,
    entries: &[MemoryEntry],
    hybrid: bool,
    now: i64,
    limit: usize,
    lang: Option<Lang>,
    corpus_size: Option<usize>,
) -> Vec<MemoryEntry> {
    let snap = crate::rsi::active_profile();
    let overlay = snap.as_deref().map(|s| &s.text_overlay);
    let scores: Vec<f64> = bm25f_details_for_lang_with_overlay_and_corpus(
        query,
        entries,
        lang,
        overlay,
        corpus_size,
    )
    .into_iter()
    .map(|d| d.raw_score)
    .collect();
    let mut ranked = entries
        .iter()
        .zip(scores)
        .filter_map(|(m, bm25)| {
            if bm25 <= 0.0 {
                return None;
            }
            let score = if hybrid {
                bm25 * (1.0 + FALLBACK_SCORE_BOOST * memory::normalized_hotness(m, now))
            } else {
                bm25
            };
            Some((m, score))
        })
        .collect::<Vec<_>>();
    ranked.sort_by(|(a, x), (b, y)| {
        y.total_cmp(x)
            .then_with(|| memory::compare(b, a, now))
            .then_with(|| a.id.cmp(&b.id))
    });
    ranked
        .into_iter()
        .take(limit)
        .map(|(m, _)| m.clone())
        .collect()
}

pub fn rank_fallback_with_context_trace_for_lang(
    query: &str,
    context_query: Option<&str>,
    entries: &[MemoryEntry],
    now: i64,
    limit: usize,
    lang: Option<Lang>,
) -> (Vec<MemoryEntry>, FallbackRankTrace) {
    rank_fallback_with_context_trace_for_lang_with_corpus(
        query,
        context_query,
        entries,
        now,
        limit,
        lang,
        None,
    )
}

pub fn rank_fallback_with_context_trace_for_lang_with_corpus(
    query: &str,
    context_query: Option<&str>,
    entries: &[MemoryEntry],
    now: i64,
    limit: usize,
    lang: Option<Lang>,
    corpus_size: Option<usize>,
) -> (Vec<MemoryEntry>, FallbackRankTrace) {
    let snap = crate::rsi::active_profile();
    let overlay = snap.as_deref().map(|s| &s.text_overlay);
    let (selected, trace) = rank_fallback_with_context_trace_for_lang_with_overlay_and_corpus(
        query,
        context_query,
        entries,
        now,
        limit,
        lang,
        overlay,
        corpus_size,
    );
    if let Some(ref active_snap) = snap {
        let active_ver = active_snap.version.as_str();
        let top_id = selected.first().map(|m| m.id.as_str());
        crate::rsi::signals::maybe_record_recall_boundary(
            active_ver,
            "memory_fallback",
            trace.branch,
            trace.max_cur_norm,
            trace.norm_cur_floor,
            trace.max_ctx_norm,
            trace.norm_ctx_floor,
            trace.has_pronoun,
            trace.cur_clean_token_count,
            trace.intersection_count,
            trace.single_bigram_override,
            trace.pronoun_zero_intersection_override,
            top_id,
        );
        crate::rsi::shadow::maybe_compare_memory_fallback(
            active_ver,
            query,
            context_query,
            entries,
            now,
            limit,
            lang,
            trace.branch,
            top_id,
        );
    }
    (selected, trace)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn rank_fallback_with_context_trace_for_lang_with_overlay(
    query: &str,
    context_query: Option<&str>,
    entries: &[MemoryEntry],
    now: i64,
    limit: usize,
    lang: Option<Lang>,
    text_overlay: Option<&crate::rsi::TextOverlayHarness>,
) -> (Vec<MemoryEntry>, FallbackRankTrace) {
    rank_fallback_with_context_trace_for_lang_with_overlay_and_corpus(
        query,
        context_query,
        entries,
        now,
        limit,
        lang,
        text_overlay,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn rank_fallback_with_context_trace_for_lang_with_overlay_and_corpus(
    query: &str,
    context_query: Option<&str>,
    entries: &[MemoryEntry],
    now: i64,
    limit: usize,
    lang: Option<Lang>,
    text_overlay: Option<&crate::rsi::TextOverlayHarness>,
    corpus_size: Option<usize>,
) -> (Vec<MemoryEntry>, FallbackRankTrace) {
    let cur_clean =
        crate::text_norm::strip_recall_followup_fillers_with_overlay(query, lang, text_overlay);
    let has_pronoun = crate::text_norm::has_implicit_pronoun(query, lang);
    let trimmed_ctx = context_query.map(str::trim).filter(|s| !s.is_empty());
    let ctx_clean = trimmed_ctx
        .map(|ctx| {
            crate::text_norm::strip_recall_followup_fillers_with_overlay(ctx, lang, text_overlay)
        })
        .unwrap_or_default();
    let effective_bank_size = corpus_size.unwrap_or(entries.len()).max(entries.len());
    let mut trace = FallbackRankTrace {
        branch: "empty",
        bank_size: effective_bank_size,
        idf_max: idf_max_for_bank(effective_bank_size),
        norm_cur_floor: NORM_CUR_FLOOR,
        norm_ctx_floor: NORM_CTX_FLOOR,
        has_pronoun,
        single_bigram_ctx_ratio: SINGLE_BIGRAM_CTX_RATIO,
        cur_filler_clean: cur_clean.clone(),
        ctx_filler_clean: ctx_clean.clone(),
        ..FallbackRankTrace::default()
    };
    if entries.is_empty() || limit == 0 {
        return (Vec::new(), trace);
    }
    let cur_clean_token_count = if cur_clean.emptied {
        0
    } else {
        tokens_for_lang_with_overlay(&cur_clean.cleaned_query, lang, text_overlay)
            .into_iter()
            .collect::<BTreeSet<_>>()
            .len()
    };
    trace.cur_clean_token_count = cur_clean_token_count;
    let cur_details = if cur_clean.emptied {
        vec![Bm25fDocDetail::default(); entries.len()]
    } else {
        bm25f_details_for_lang_with_overlay_and_corpus(
            &cur_clean.cleaned_query,
            entries,
            lang,
            text_overlay,
            corpus_size,
        )
    };
    let ctx_details = trimmed_ctx.map(|raw_ctx| {
        let effective_ctx = if ctx_clean.emptied {
            raw_ctx
        } else {
            ctx_clean.cleaned_query.as_str()
        };
        bm25f_details_for_lang_with_overlay_and_corpus(
            effective_ctx,
            entries,
            lang,
            text_overlay,
            corpus_size,
        )
    });

    if let Some(best_cur) = cur_details.iter().max_by(|a, b| {
        a.norm_score
            .total_cmp(&b.norm_score)
            .then_with(|| a.raw_score.total_cmp(&b.raw_score))
    }) {
        trace.max_cur_raw = best_cur.raw_score;
        trace.max_cur_norm = best_cur.norm_score;
        trace.best_cur_matched_terms = best_cur.matched_terms;
        trace.best_cur_only_single_cjk_bigram =
            best_cur.matched_terms == 1 && !best_cur.matched_non_cjk_bigram;
    }
    if let Some(ref ctx_vec) = ctx_details {
        if let Some(best_ctx) = ctx_vec.iter().max_by(|a, b| {
            a.norm_score
                .total_cmp(&b.norm_score)
                .then_with(|| a.raw_score.total_cmp(&b.raw_score))
        }) {
            trace.max_ctx_raw = best_ctx.raw_score;
            trace.max_ctx_norm = best_ctx.norm_score;
            trace.best_ctx_matched_terms = best_ctx.matched_terms;
        }
    }

    let intersection_count = if let Some(ref ctx_vec) = ctx_details {
        (0..entries.len())
            .filter(|&i| cur_details[i].raw_score > 0.0 && ctx_vec[i].norm_score >= NORM_CTX_FLOOR)
            .count()
    } else {
        0
    };
    trace.intersection_count = intersection_count;

    let weak_single_bigram = trace.best_cur_only_single_cjk_bigram
        && (trace.max_cur_norm < SINGLE_BIGRAM_WEAK_NORM_CEILING
            || (has_pronoun && cur_clean_token_count >= 3));
    let single_bigram_override = trace.max_cur_norm >= NORM_CUR_FLOOR
        && weak_single_bigram
        && (has_pronoun
            || (cur_clean_token_count <= 6
                && (cur_clean_token_count >= 2 || !cur_clean.matched_fillers.is_empty())))
        && intersection_count == 0
        && trace.max_ctx_norm >= NORM_CTX_FLOOR
        && trace.best_ctx_matched_terms >= 2
        && trace.max_ctx_norm >= SINGLE_BIGRAM_CTX_RATIO * trace.max_cur_norm;
    trace.single_bigram_override = single_bigram_override;

    let pronoun_zero_intersection_override = has_pronoun
        && intersection_count == 0
        && trace.max_cur_norm >= NORM_CUR_FLOOR
        && cur_clean_token_count <= CTX_PRONOUN_ZERO_INTERSECT_MAX_TERMS
        && trace.max_ctx_norm >= CTX_PRONOUN_ZERO_INTERSECT_MIN_CTX_NORM
        && trace.best_ctx_matched_terms >= 2;
    trace.pronoun_zero_intersection_override = pronoun_zero_intersection_override;

    let is_short_elliptical_fallback = if crate::text_norm::contains_cjk(&cur_clean.cleaned_query) {
        cur_clean_token_count <= 3
    } else {
        cur_clean_token_count <= 1
    };
    let is_short_elliptical_intersect = if crate::text_norm::contains_cjk(&cur_clean.cleaned_query) {
        cur_clean_token_count <= 3
    } else {
        cur_clean_token_count <= 2
    };
    let allow_context_fallback = cur_clean.emptied
        || has_pronoun
        || is_short_elliptical_fallback
        || single_bigram_override
        || pronoun_zero_intersection_override;
    let ctx_norm_denom = trace.max_ctx_norm.max(1.0);
    let query_codes = if !has_pronoun && !is_short_elliptical_fallback && !cur_clean.emptied {
        crate::text_norm::extract_alnum_identifiers(&cur_clean.cleaned_query)
    } else {
        BTreeSet::new()
    };

    let (mut ranked, rel_cutoff, effective_limit, branch) = if trace.max_cur_norm >= NORM_CUR_FLOOR
        && !single_bigram_override
        && !pronoun_zero_intersection_override
    {
        if (has_pronoun || is_short_elliptical_intersect) && intersection_count > 0 {
            if let Some(ctx_vec) = ctx_details.as_ref() {
                let items = entries
                    .iter()
                    .enumerate()
                    .filter_map(|(i, m)| {
                        let cur = &cur_details[i];
                        let ctx = &ctx_vec[i];
                        if cur.raw_score <= 0.0 || ctx.norm_score < NORM_CTX_FLOOR {
                            return None;
                        }
                        let ctx_ratio = (ctx.norm_score / ctx_norm_denom).clamp(0.0, 1.0);
                        let hotness_u = memory::normalized_hotness(m, now);
                        let score = cur.raw_score
                            * (1.0 + CTX_INTERSECT_BOOST * ctx_ratio)
                            * (1.0 + FALLBACK_SCORE_BOOST * hotness_u);
                        Some((i, m, score, cur.clone(), ctx.clone(), hotness_u))
                    })
                    .collect::<Vec<_>>();
                (
                    items,
                    FALLBACK_RELATIVE_CUTOFF,
                    limit,
                    "current_context_intersect",
                )
            } else {
                (Vec::new(), FALLBACK_RELATIVE_CUTOFF, limit, "current_miss")
            }
        } else {
            let items = entries
                .iter()
                .enumerate()
                .filter_map(|(i, m)| {
                    let cur = &cur_details[i];
                    if cur.raw_score <= 0.0 {
                        return None;
                    }
                    if !query_codes.is_empty() && memory_has_disjoint_alnum_code(&query_codes, m) {
                        return None;
                    }
                    let ctx = ctx_details
                        .as_ref()
                        .map_or_else(Bm25fDocDetail::default, |v| v[i].clone());
                    let norm_eff = cur.norm_score + 0.15 * ctx.norm_score;
                    if norm_eff < NORM_CUR_FLOOR {
                        return None;
                    }
                    let b_eff = cur.raw_score + 0.15 * ctx.raw_score;
                    let hotness_u = memory::normalized_hotness(m, now);
                    let score = b_eff * (1.0 + FALLBACK_SCORE_BOOST * hotness_u);
                    Some((i, m, score, cur.clone(), ctx, hotness_u))
                })
                .collect::<Vec<_>>();
            (items, FALLBACK_RELATIVE_CUTOFF, limit, "current_primary")
        }
    } else if allow_context_fallback {
            if let Some(ref ctx_vec) = ctx_details {
                let items = entries
                    .iter()
                    .enumerate()
                    .filter_map(|(i, m)| {
                        let ctx = &ctx_vec[i];
                        if ctx.norm_score < NORM_CTX_FLOOR || ctx.raw_score <= 0.0 {
                            return None;
                        }
                        let cur = cur_details[i].clone();
                        let b_eff = 0.5 * ctx.raw_score;
                        let hotness_u = memory::normalized_hotness(m, now);
                        let score = b_eff * (1.0 + FALLBACK_SCORE_BOOST * hotness_u);
                        Some((i, m, score, cur, ctx.clone(), hotness_u))
                    })
                    .collect::<Vec<_>>();
                (
                    items,
                    FALLBACK_CONTEXT_RELATIVE_CUTOFF,
                    limit.min(2),
                    "context_fallback",
                )
            } else {
                return (Vec::new(), trace);
            }
        } else {
            trace.branch = "current_miss";
            return (Vec::new(), trace);
        };

    trace.branch = branch;
    trace.relative_cutoff_ratio = rel_cutoff;
    trace.effective_limit = effective_limit;

    ranked.sort_by(|(_, a, x, _, _, _), (_, b, y, _, _, _)| {
        y.total_cmp(x)
            .then_with(|| memory::compare(b, a, now))
            .then_with(|| a.id.cmp(&b.id))
    });
    trace.pre_cutoff_count = ranked.len();
    let Some(&(_, _, top_score, _, _, _)) = ranked.first() else {
        trace.branch = "empty";
        return (Vec::new(), trace);
    };
    let cutoff = top_score * rel_cutoff;
    trace.top_hybrid_score = top_score;
    trace.effective_cutoff_score = cutoff;

    let mut selected = Vec::new();
    let mut dropped_by_cutoff = 0usize;
    let mut top_candidates = Vec::new();
    for (_, m, s, cur, ctx, hotness_u) in ranked {
        let passes_cutoff = s >= cutoff;
        if !passes_cutoff {
            dropped_by_cutoff += 1;
        }
        let kept = passes_cutoff && selected.len() < effective_limit;
        if top_candidates.len() < 5 {
            top_candidates.push(FallbackCandidateScoreTrace {
                id: m.id.clone(),
                cur_raw: cur.raw_score,
                cur_norm: cur.norm_score,
                ctx_raw: ctx.raw_score,
                ctx_norm: ctx.norm_score,
                hotness_u,
                hybrid_score: s,
                matched_cur_terms: cur.matched_terms,
                matched_ctx_terms: ctx.matched_terms,
                kept,
            });
        }
        if kept {
            selected.push(m.clone());
        }
    }
    trace.post_cutoff_count = selected.len();
    trace.dropped_by_relative_cutoff = dropped_by_cutoff;
    trace.top_candidates = top_candidates;
    (selected, trace)
}

#[derive(Debug, Clone)]
pub struct ContextFallbackCandidateTrace {
    pub turn_id: String,
    pub cur_raw: f64,
    pub cur_norm: f64,
    pub ctx_raw: f64,
    pub ctx_norm: f64,
    pub hybrid_score: f64,
    pub matched_cur_terms: usize,
    pub matched_ctx_terms: usize,
    pub kept: bool,
}

#[derive(Debug, Clone, Default)]
pub struct ContextFallbackRankTrace {
    pub branch: &'static str,
    pub thread_turn_count: usize,
    pub candidate_pool_size: usize,
    pub cur_channel_count: usize,
    pub ctx_channel_count: usize,
    pub intersection_count: usize,
    pub idf_max: f64,
    pub norm_cur_floor: f64,
    pub norm_ctx_floor: f64,
    pub has_pronoun: bool,
    pub cur_clean_token_count: usize,
    pub max_cur_raw: f64,
    pub max_cur_norm: f64,
    pub best_cur_matched_terms: usize,
    pub best_cur_only_single_cjk_bigram: bool,
    pub max_ctx_raw: f64,
    pub max_ctx_norm: f64,
    pub best_ctx_matched_terms: usize,
    pub single_bigram_override: bool,
    pub pronoun_zero_intersection_override: bool,
    pub relative_cutoff_ratio: f64,
    pub top_hybrid_score: f64,
    pub effective_cutoff_score: f64,
    pub effective_limit: usize,
    pub pre_cutoff_count: usize,
    pub post_cutoff_count: usize,
    pub dropped_by_relative_cutoff: usize,
    pub cur_filler_clean: crate::text_norm::QueryFillerCleanResult,
    pub ctx_filler_clean: crate::text_norm::QueryFillerCleanResult,
    pub top_candidates: Vec<ContextFallbackCandidateTrace>,
}

fn memory_has_disjoint_alnum_code(query_codes: &BTreeSet<String>, entry: &MemoryEntry) -> bool {
    if entry.is_kv_entry() || entry.text.len() > crate::contract::MEMORY_TEXT_BYTES {
        return false;
    }
    let mut doc_codes = crate::text_norm::extract_alnum_identifiers(&entry.text);
    for t in &entry.recall_triggers {
        doc_codes.extend(crate::text_norm::extract_alnum_identifiers(t));
    }
    !doc_codes.is_empty() && query_codes.is_disjoint(&doc_codes)
}

fn turn_has_disjoint_alnum_code(query_codes: &BTreeSet<String>, turn: &Turn) -> bool {
    let mut doc_codes = BTreeSet::new();
    for m in &turn.messages {
        if m.input.role == Role::Tool {
            continue;
        }
        doc_codes.extend(crate::text_norm::extract_alnum_identifiers(&m.input.content));
    }
    !doc_codes.is_empty() && query_codes.is_disjoint(&doc_codes)
}

fn non_empty_average_length(docs: &[Vec<String>], floor: f64) -> f64 {
    let mut sum = 0usize;
    let mut count = 0usize;
    for d in docs {
        if !d.is_empty() {
            sum += d.len();
            count += 1;
        }
    }
    if count == 0 {
        floor
    } else {
        (sum as f64 / count as f64).max(floor)
    }
}


fn bm25f_turn_details_for_lang_with_overlay(
    query: &str,
    turns: &[Turn],
    thread_turn_count: usize,
    lang: Option<Lang>,
    text_overlay: Option<&crate::rsi::TextOverlayHarness>,
) -> Vec<Bm25fDocDetail> {
    if turns.is_empty() {
        return Vec::new();
    }
    let effective = lang.or_else(|| crate::lang::detect_text_lang(query));
    let query_terms = tokens_for_lang_with_overlay(query, effective, text_overlay)
        .into_iter()
        .collect::<BTreeSet<_>>();
    if query_terms.is_empty() {
        return vec![Bm25fDocDetail::default(); turns.len()];
    }
    let mut user_docs = Vec::with_capacity(turns.len());
    let mut asst_docs = Vec::with_capacity(turns.len());
    let mut tool_docs = Vec::with_capacity(turns.len());
    for turn in turns {
        let mut u = Vec::new();
        let mut a = Vec::new();
        let mut t = Vec::new();
        for m in &turn.messages {
            let toks = tokens_for_lang_with_overlay(&m.input.content, effective, text_overlay);
            match m.input.role {
                Role::User => u.extend(toks),
                Role::Assistant => a.extend(toks),
                Role::Tool => t.extend(toks),
            }
        }
        user_docs.push(u);
        asst_docs.push(a);
        tool_docs.push(t);
    }
    let avg_user = non_empty_average_length(&user_docs, 8.0);
    let avg_asst = non_empty_average_length(&asst_docs, 8.0);
    let avg_tool = non_empty_average_length(&tool_docs, 16.0);
    let effective_n = thread_turn_count.max(turns.len()).max(1);
    let idf_max = idf_max_for_bank(effective_n);
    let frequencies = query_terms
        .iter()
        .map(|term| {
            let df = (0..turns.len())
                .filter(|&i| {
                    user_docs[i].contains(term)
                        || asst_docs[i].contains(term)
                        || tool_docs[i].contains(term)
                })
                .count();
            (term, df)
        })
        .collect::<BTreeMap<_, _>>();

    (0..turns.len())
        .map(|i| {
            let mut detail = Bm25fDocDetail::default();
            for (term, df) in &frequencies {
                if *df == 0 {
                    continue;
                }
                let u_tf = user_docs[i].iter().filter(|t| *t == *term).count() as f64;
                let a_tf = asst_docs[i].iter().filter(|t| *t == *term).count() as f64;
                let t_tf = tool_docs[i].iter().filter(|t| *t == *term).count() as f64;
                let ntf_u = if u_tf == 0.0 {
                    0.0
                } else {
                    u_tf / (1.0 - CTX_B_USER + CTX_B_USER * user_docs[i].len() as f64 / avg_user)
                };
                let ntf_a = if a_tf == 0.0 {
                    0.0
                } else {
                    a_tf / (1.0 - CTX_B_ASST + CTX_B_ASST * asst_docs[i].len() as f64 / avg_asst)
                };
                let ntf_t = if t_tf == 0.0 {
                    0.0
                } else {
                    t_tf / (1.0 - CTX_B_TOOL + CTX_B_TOOL * tool_docs[i].len() as f64 / avg_tool)
                };
                let ftf = CTX_W_USER * ntf_u + CTX_W_ASST * ntf_a + CTX_W_TOOL * ntf_t;
                if ftf == 0.0 {
                    continue;
                }
                let eff_df = (*df).min(effective_n) as f64;
                let idf = (1.0 + (effective_n as f64 - eff_df + 0.5) / (eff_df + 0.5)).ln();
                let tf_sat = ftf * (K1 + 1.0) / (ftf + K1);
                detail.raw_score += idf * tf_sat;
                detail.norm_score += (idf / idf_max) * tf_sat;
                detail.matched_terms += 1;
                if !is_cjk_bigram(term) {
                    detail.matched_non_cjk_bigram = true;
                }
            }
            detail
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
pub fn rank_context_turns_fallback_with_trace(
    raw_query: &str,
    stripped_query: &str,
    context_query: Option<&str>,
    antecedent_turn_ids: &BTreeSet<String>,
    cur_turns: Vec<Turn>,
    ctx_turns: Vec<Turn>,
    thread_turn_count: usize,
    max_turns: usize,
    lang: Option<Lang>,
) -> (Vec<Turn>, ContextFallbackRankTrace) {
    rank_context_turns_fallback_with_trace_and_headroom(
        raw_query,
        stripped_query,
        context_query,
        antecedent_turn_ids,
        cur_turns,
        ctx_turns,
        thread_turn_count,
        max_turns,
        0,
        lang,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn rank_context_turns_fallback_with_trace_and_headroom(
    raw_query: &str,
    stripped_query: &str,
    context_query: Option<&str>,
    antecedent_turn_ids: &BTreeSet<String>,
    cur_turns: Vec<Turn>,
    ctx_turns: Vec<Turn>,
    thread_turn_count: usize,
    max_turns: usize,
    dedup_headroom: usize,
    lang: Option<Lang>,
) -> (Vec<Turn>, ContextFallbackRankTrace) {
    let shadow_inputs = if crate::rsi::shadow::should_sample_context_shadow(
        raw_query,
        stripped_query,
        thread_turn_count,
    ) {
        Some((cur_turns.clone(), ctx_turns.clone()))
    } else {
        None
    };
    let snap = crate::rsi::active_profile();
    let overlay = snap.as_deref().map(|s| &s.text_overlay);
    let (selected, trace) = rank_context_turns_fallback_with_trace_with_overlay_and_headroom(
        raw_query,
        stripped_query,
        context_query,
        antecedent_turn_ids,
        cur_turns,
        ctx_turns,
        thread_turn_count,
        max_turns,
        dedup_headroom,
        lang,
        overlay,
    );
    if let Some(ref active_snap) = snap {
        let active_ver = active_snap.version.as_str();
        let top_id = selected.first().map(|t| t.turn_id.as_str());
        crate::rsi::signals::maybe_record_recall_boundary(
            active_ver,
            "context_fallback",
            trace.branch,
            trace.max_cur_norm,
            trace.norm_cur_floor,
            trace.max_ctx_norm,
            trace.norm_ctx_floor,
            trace.has_pronoun,
            trace.cur_clean_token_count,
            trace.intersection_count,
            trace.single_bigram_override,
            trace.pronoun_zero_intersection_override,
            top_id,
        );
        if let Some((shadow_cur, shadow_ctx)) = shadow_inputs {
            crate::rsi::shadow::maybe_compare_context_fallback(
                active_ver,
                raw_query,
                stripped_query,
                context_query,
                antecedent_turn_ids,
                shadow_cur,
                shadow_ctx,
                thread_turn_count,
                max_turns,
                lang,
                trace.branch,
                top_id,
            );
        }
    }
    (selected, trace)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn rank_context_turns_fallback_with_trace_with_overlay(
    raw_query: &str,
    stripped_query: &str,
    context_query: Option<&str>,
    antecedent_turn_ids: &BTreeSet<String>,
    cur_turns: Vec<Turn>,
    ctx_turns: Vec<Turn>,
    thread_turn_count: usize,
    max_turns: usize,
    lang: Option<Lang>,
    text_overlay: Option<&crate::rsi::TextOverlayHarness>,
) -> (Vec<Turn>, ContextFallbackRankTrace) {
    rank_context_turns_fallback_with_trace_with_overlay_and_headroom(
        raw_query,
        stripped_query,
        context_query,
        antecedent_turn_ids,
        cur_turns,
        ctx_turns,
        thread_turn_count,
        max_turns,
        0,
        lang,
        text_overlay,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn rank_context_turns_fallback_with_trace_with_overlay_and_headroom(
    raw_query: &str,
    stripped_query: &str,
    context_query: Option<&str>,
    antecedent_turn_ids: &BTreeSet<String>,
    cur_turns: Vec<Turn>,
    ctx_turns: Vec<Turn>,
    thread_turn_count: usize,
    max_turns: usize,
    dedup_headroom: usize,
    lang: Option<Lang>,
    text_overlay: Option<&crate::rsi::TextOverlayHarness>,
) -> (Vec<Turn>, ContextFallbackRankTrace) {
    let cur_clean = crate::text_norm::strip_recall_followup_fillers_with_overlay(
        stripped_query,
        lang,
        text_overlay,
    );
    let has_pronoun = crate::text_norm::has_implicit_pronoun(raw_query, lang);
    let trimmed_ctx = context_query.map(str::trim).filter(|s| !s.is_empty());
    let ctx_clean = trimmed_ctx
        .map(|ctx| {
            crate::text_norm::strip_recall_followup_fillers_with_overlay(ctx, lang, text_overlay)
        })
        .unwrap_or_default();

    let cur_channel_count = cur_turns.len();
    let ctx_channel_count = ctx_turns.len();
    let mut seen_ids = BTreeSet::new();
    let mut candidates = Vec::with_capacity(cur_channel_count + ctx_channel_count);
    for t in cur_turns {
        if seen_ids.insert(t.turn_id.clone()) {
            candidates.push(t);
        }
    }
    for t in ctx_turns {
        if seen_ids.insert(t.turn_id.clone()) {
            candidates.push(t);
        }
    }

    let effective_n = thread_turn_count.max(candidates.len()).max(1);
    let cur_clean_token_count = if cur_clean.emptied {
        0
    } else {
        tokens_for_lang_with_overlay(&cur_clean.cleaned_query, lang, text_overlay)
            .into_iter()
            .collect::<BTreeSet<_>>()
            .len()
    };

    let mut trace = ContextFallbackRankTrace {
        branch: if cur_clean.emptied { "empty" } else { "current_miss" },
        thread_turn_count,
        candidate_pool_size: candidates.len(),
        cur_channel_count,
        ctx_channel_count,
        idf_max: idf_max_for_bank(effective_n),
        norm_cur_floor: NORM_CUR_FLOOR,
        norm_ctx_floor: NORM_CTX_FLOOR,
        has_pronoun,
        cur_clean_token_count,
        cur_filler_clean: cur_clean.clone(),
        ctx_filler_clean: ctx_clean.clone(),
        ..ContextFallbackRankTrace::default()
    };

    if candidates.is_empty() || max_turns == 0 {
        return (Vec::new(), trace);
    }

    let cur_details = if cur_clean.emptied {
        vec![Bm25fDocDetail::default(); candidates.len()]
    } else {
        bm25f_turn_details_for_lang_with_overlay(&cur_clean.cleaned_query, &candidates, effective_n, lang, text_overlay)
    };
    let ctx_details = trimmed_ctx.map(|raw_ctx| {
        let effective_ctx = if ctx_clean.emptied {
            raw_ctx
        } else {
            ctx_clean.cleaned_query.as_str()
        };
        bm25f_turn_details_for_lang_with_overlay(effective_ctx, &candidates, effective_n, lang, text_overlay)
    });

    let exclude_antecedent_for_ctx = ctx_details.as_ref().is_some_and(|ctx_vec| {
        candidates.iter().enumerate().any(|(i, t)| {
            !antecedent_turn_ids.contains(&t.turn_id) && ctx_vec[i].norm_score >= NORM_CTX_FLOOR
        })
    });
    let is_ctx_eligible = |idx: usize| -> bool {
        !exclude_antecedent_for_ctx || !antecedent_turn_ids.contains(&candidates[idx].turn_id)
    };

    if let Some(best_cur) = cur_details.iter().max_by(|a, b| {
        a.norm_score
            .total_cmp(&b.norm_score)
            .then_with(|| a.raw_score.total_cmp(&b.raw_score))
    }) {
        trace.max_cur_raw = best_cur.raw_score;
        trace.max_cur_norm = best_cur.norm_score;
        trace.best_cur_matched_terms = best_cur.matched_terms;
        trace.best_cur_only_single_cjk_bigram =
            best_cur.matched_terms == 1 && !best_cur.matched_non_cjk_bigram;
    }
    if let Some(ref ctx_vec) = ctx_details {
        if let Some(best_ctx) = ctx_vec
            .iter()
            .enumerate()
            .filter(|(i, _)| is_ctx_eligible(*i))
            .map(|(_, d)| d)
            .max_by(|a, b| {
                a.norm_score
                    .total_cmp(&b.norm_score)
                    .then_with(|| a.raw_score.total_cmp(&b.raw_score))
            })
        {
            trace.max_ctx_raw = best_ctx.raw_score;
            trace.max_ctx_norm = best_ctx.norm_score;
            trace.best_ctx_matched_terms = best_ctx.matched_terms;
        }
    }

    let intersection_count = if let Some(ref ctx_vec) = ctx_details {
        (0..candidates.len())
            .filter(|&i| {
                is_ctx_eligible(i)
                    && cur_details[i].raw_score > 0.0
                    && ctx_vec[i].norm_score >= NORM_CTX_FLOOR
            })
            .count()
    } else {
        0
    };
    trace.intersection_count = intersection_count;

    let weak_single_bigram = trace.best_cur_only_single_cjk_bigram
        && (trace.max_cur_norm < SINGLE_BIGRAM_WEAK_NORM_CEILING
            || (has_pronoun && cur_clean_token_count >= 3));
    let single_bigram_override = trace.max_cur_norm >= NORM_CUR_FLOOR
        && weak_single_bigram
        && (has_pronoun
            || (cur_clean_token_count <= 6
                && (cur_clean_token_count >= 2 || !cur_clean.matched_fillers.is_empty())))
        && intersection_count == 0
        && trace.max_ctx_norm >= NORM_CTX_FLOOR
        && trace.best_ctx_matched_terms >= 2
        && trace.max_ctx_norm >= SINGLE_BIGRAM_CTX_RATIO * trace.max_cur_norm;
    trace.single_bigram_override = single_bigram_override;

    let pronoun_zero_intersection_override = has_pronoun
        && intersection_count == 0
        && trace.max_cur_norm >= NORM_CUR_FLOOR
        && cur_clean_token_count <= CTX_PRONOUN_ZERO_INTERSECT_MAX_TERMS
        && trace.max_ctx_norm >= CTX_PRONOUN_ZERO_INTERSECT_MIN_CTX_NORM
        && trace.best_ctx_matched_terms >= 2;
    trace.pronoun_zero_intersection_override = pronoun_zero_intersection_override;

    let is_short_elliptical_fallback = if crate::text_norm::contains_cjk(&cur_clean.cleaned_query) {
        cur_clean_token_count <= 3
    } else {
        cur_clean_token_count <= 1
    };
    let is_short_elliptical_intersect = if crate::text_norm::contains_cjk(&cur_clean.cleaned_query) {
        cur_clean_token_count <= 3
    } else {
        cur_clean_token_count <= 2
    };
    let non_antecedent_cur_hit = cur_details.iter().enumerate().any(|(i, d)| {
        !antecedent_turn_ids.contains(&candidates[i].turn_id) && d.norm_score >= NORM_CUR_FLOOR
    });
    let antecedent_only_cur_echo = !non_antecedent_cur_hit
        && trace.max_cur_norm >= NORM_CUR_FLOOR
        && (has_pronoun || is_short_elliptical_intersect)
        && trace.max_ctx_norm >= NORM_CTX_FLOOR;
    let allow_context_fallback = cur_clean.emptied
        || has_pronoun
        || is_short_elliptical_fallback
        || single_bigram_override
        || pronoun_zero_intersection_override
        || antecedent_only_cur_echo;
    let ctx_norm_denom = trace.max_ctx_norm.max(1.0);
    let query_codes = if !has_pronoun && !is_short_elliptical_fallback && !cur_clean.emptied {
        crate::text_norm::extract_alnum_identifiers(&cur_clean.cleaned_query)
    } else {
        BTreeSet::new()
    };

    let (mut ranked, rel_cutoff, effective_limit, branch) = if trace.max_cur_norm >= NORM_CUR_FLOOR
        && !single_bigram_override
        && !pronoun_zero_intersection_override
        && !antecedent_only_cur_echo
    {
        if (has_pronoun || is_short_elliptical_intersect) && intersection_count > 0 {
            if let Some(ctx_vec) = ctx_details.as_ref() {
                let items = candidates
                    .iter()
                    .enumerate()
                    .filter_map(|(i, t)| {
                        if !is_ctx_eligible(i) {
                            return None;
                        }
                        let cur = &cur_details[i];
                        let ctx = &ctx_vec[i];
                        if cur.raw_score <= 0.0 || ctx.norm_score < NORM_CTX_FLOOR {
                            return None;
                        }
                        let ctx_ratio = (ctx.norm_score / ctx_norm_denom).clamp(0.0, 1.0);
                        let score = cur.raw_score * (1.0 + CTX_INTERSECT_BOOST * ctx_ratio);
                        Some((i, t, score, cur.clone(), ctx.clone()))
                    })
                    .collect::<Vec<_>>();
                (
                    items,
                    FALLBACK_RELATIVE_CUTOFF,
                    max_turns,
                    "current_context_intersect",
                )
            } else {
                (Vec::new(), FALLBACK_RELATIVE_CUTOFF, max_turns, "current_miss")
            }
        } else {
            let items = candidates
                .iter()
                .enumerate()
                .filter_map(|(i, t)| {
                    let cur = &cur_details[i];
                    if cur.raw_score <= 0.0 || cur.norm_score < NORM_CUR_FLOOR {
                        return None;
                    }
                    if !query_codes.is_empty() && turn_has_disjoint_alnum_code(&query_codes, t) {
                        return None;
                    }
                    let ctx = if is_ctx_eligible(i) {
                        ctx_details
                            .as_ref()
                            .map_or_else(Bm25fDocDetail::default, |v| v[i].clone())
                    } else {
                        Bm25fDocDetail::default()
                    };
                    let ctx_ratio = (ctx.norm_score / ctx_norm_denom).clamp(0.0, 1.0);
                    let score = cur.raw_score * (1.0 + CTX_PRIMARY_BOOST * ctx_ratio);
                    Some((i, t, score, cur.clone(), ctx))
                })
                .collect::<Vec<_>>();
            (items, FALLBACK_RELATIVE_CUTOFF, max_turns, "current_primary")
        }
    } else if allow_context_fallback {
        if let Some(ref ctx_vec) = ctx_details {
            let items = candidates
                .iter()
                .enumerate()
                .filter_map(|(i, t)| {
                    if !is_ctx_eligible(i) {
                        return None;
                    }
                    let ctx = &ctx_vec[i];
                    if ctx.raw_score <= 0.0 || ctx.norm_score < NORM_CTX_FLOOR {
                        return None;
                    }
                    let cur = cur_details[i].clone();
                    let score = 0.5 * ctx.raw_score;
                    Some((i, t, score, cur, ctx.clone()))
                })
                .collect::<Vec<_>>();
            (
                items,
                FALLBACK_CONTEXT_RELATIVE_CUTOFF,
                max_turns.min(3usize.saturating_add(dedup_headroom)),
                "context_fallback",
            )
        } else {
            trace.branch = "empty";
            return (Vec::new(), trace);
        }
    } else {
        trace.branch = "current_miss";
        return (Vec::new(), trace);
    };

    trace.branch = branch;
    trace.relative_cutoff_ratio = rel_cutoff;
    trace.effective_limit = effective_limit;

    let turn_last_seq = |t: &Turn| t.messages.last().map_or(0, |m| m.seq);
    ranked.sort_by(|(_, a, x, _, _), (_, b, y, _, _)| {
        y.total_cmp(x)
            .then_with(|| b.completed_at_ms.cmp(&a.completed_at_ms))
            .then_with(|| turn_last_seq(b).cmp(&turn_last_seq(a)))
            .then_with(|| a.turn_id.cmp(&b.turn_id))
    });
    trace.pre_cutoff_count = ranked.len();
    let Some(&(_, _, top_score, _, _)) = ranked.first() else {
        trace.branch = if cur_clean.emptied {
            "empty"
        } else {
            "current_miss"
        };
        return (Vec::new(), trace);
    };
    let cutoff = top_score * rel_cutoff;
    trace.top_hybrid_score = top_score;
    trace.effective_cutoff_score = cutoff;

    let mut selected = Vec::new();
    let mut dropped_by_cutoff = 0usize;
    let mut top_candidates = Vec::new();
    for (_, t, s, cur, ctx) in ranked {
        let passes_cutoff = s >= cutoff;
        if !passes_cutoff {
            dropped_by_cutoff += 1;
        }
        let kept = passes_cutoff && selected.len() < effective_limit;
        if top_candidates.len() < 5 {
            top_candidates.push(ContextFallbackCandidateTrace {
                turn_id: t.turn_id.clone(),
                cur_raw: cur.raw_score,
                cur_norm: cur.norm_score,
                ctx_raw: ctx.raw_score,
                ctx_norm: ctx.norm_score,
                hybrid_score: s,
                matched_cur_terms: cur.matched_terms,
                matched_ctx_terms: ctx.matched_terms,
                kept,
            });
        }
        if kept {
            selected.push(t.clone());
        }
    }
    trace.post_cutoff_count = selected.len();
    trace.dropped_by_relative_cutoff = dropped_by_cutoff;
    trace.top_candidates = top_candidates;
    (selected, trace)
}

#[allow(clippy::too_many_arguments)]
pub fn rerank_model_context_turns(
    raw_query: &str,
    stripped_query: &str,
    plan_keywords: &[String],
    context_query: Option<&str>,
    antecedent_turn_ids: &BTreeSet<String>,
    turns: Vec<Turn>,
    max_turns: usize,
    lang: Option<Lang>,
) -> (Vec<Turn>, bool) {
    if turns.is_empty() || max_turns == 0 {
        return (turns, false);
    }
    let snap = crate::rsi::active_profile();
    let ov = snap.as_ref().map(|s| &s.text_overlay);
    let cur_clean = crate::text_norm::strip_recall_followup_fillers_with_overlay(stripped_query, lang, ov);
    let has_pronoun = crate::text_norm::has_implicit_pronoun(raw_query, lang);
    let cur_clean_token_count = if cur_clean.emptied {
        0
    } else {
        tokens_for_lang_with_overlay(&cur_clean.cleaned_query, lang, ov)
            .into_iter()
            .collect::<BTreeSet<_>>()
            .len()
    };
    let is_short_elliptical = if crate::text_norm::contains_cjk(&cur_clean.cleaned_query) {
        cur_clean_token_count <= 3
    } else {
        cur_clean_token_count <= 2
    };
    let raw_folded = crate::text_norm::fold_for_search(raw_query);
    let resolved_from_context = plan_keywords.iter().any(|kw| {
        let f = crate::text_norm::fold_for_search(kw.trim());
        !f.is_empty() && !raw_folded.contains(&f)
    });
    let is_implicit_for_ctx = has_pronoun || cur_clean.emptied || is_short_elliptical;
    let is_implicit_for_antecedent =
        has_pronoun || cur_clean.emptied || (is_short_elliptical && resolved_from_context);

    let exclude_antecedent = is_implicit_for_antecedent
        && turns
            .iter()
            .any(|t| !antecedent_turn_ids.contains(&t.turn_id));
    let pool: Vec<Turn> = if exclude_antecedent {
        turns
            .into_iter()
            .filter(|t| !antecedent_turn_ids.contains(&t.turn_id))
            .collect()
    } else {
        turns
    };

    let effective_n = pool.len().max(16);
    let trimmed_ctx = context_query.map(str::trim).filter(|s| !s.is_empty());
    let ctx_details = if is_implicit_for_ctx {
        trimmed_ctx.map(|raw_ctx| {
            let clean = crate::text_norm::strip_recall_followup_fillers_with_overlay(raw_ctx, lang, ov);
            let eff = if clean.emptied {
                raw_ctx
            } else {
                clean.cleaned_query.as_str()
            };
            bm25f_turn_details_for_lang_with_overlay(eff, &pool, effective_n, lang, ov)
        })
    } else {
        None
    };

    let max_ctx_norm = ctx_details
        .as_ref()
        .map(|v| v.iter().map(|d| d.norm_score).fold(0.0_f64, f64::max))
        .unwrap_or(0.0);

    let turn_last_seq = |t: &Turn| t.messages.last().map_or(0, |m| m.seq);
    let plan_query = if !plan_keywords.is_empty() {
        plan_keywords.join(" ")
    } else if !cur_clean.emptied && cur_clean_token_count >= 2 {
        cur_clean.cleaned_query.clone()
    } else {
        if is_implicit_for_ctx && max_ctx_norm >= NORM_CTX_FLOOR {
            if let Some(ref cv) = ctx_details {
                let mut ctx_ranked: Vec<(usize, Turn, f64)> = pool
                    .into_iter()
                    .enumerate()
                    .filter_map(|(i, t)| {
                        let c = &cv[i];
                        if c.raw_score <= 0.0 || c.norm_score < NORM_CTX_FLOOR {
                            None
                        } else {
                            Some((i, t, c.raw_score))
                        }
                    })
                    .collect();
                if !ctx_ranked.is_empty() {
                    ctx_ranked.sort_by(|(_, a, x), (_, b, y)| {
                        y.total_cmp(x)
                            .then_with(|| b.completed_at_ms.cmp(&a.completed_at_ms))
                            .then_with(|| turn_last_seq(b).cmp(&turn_last_seq(a)))
                            .then_with(|| a.turn_id.cmp(&b.turn_id))
                    });
                    let cutoff = ctx_ranked[0].2 * 0.55;
                    let selected = ctx_ranked
                        .into_iter()
                        .filter(|(_, _, s)| *s >= cutoff)
                        .take(max_turns)
                        .map(|(_, t, _)| t)
                        .collect();
                    return (selected, false);
                }
                return (Vec::new(), false);
            }
        }
        return (pool, false);
    };

    let plan_details =
        bm25f_turn_details_for_lang_with_overlay(&plan_query, &pool, effective_n, lang, ov);
    let max_plan_norm = plan_details
        .iter()
        .map(|d| d.norm_score)
        .fold(0.0_f64, f64::max);
    let best_plan_terms = plan_details
        .iter()
        .map(|d| d.matched_terms)
        .max()
        .unwrap_or(0);
    if max_plan_norm < NORM_CUR_FLOOR {
        return (pool, false);
    }

    if has_pronoun
        && ctx_details.is_some()
        && max_ctx_norm < NORM_CTX_FLOOR
        && cur_clean_token_count <= CTX_PRONOUN_ZERO_INTERSECT_MAX_TERMS
        && !(max_plan_norm >= 0.45 && best_plan_terms >= 2)
    {
        return (Vec::new(), true);
    }

    let has_plan_ctx_intersect = ctx_details.as_ref().is_some_and(|cv| {
        (0..pool.len()).any(|i| {
            plan_details[i].raw_score > 0.0
                && plan_details[i].norm_score >= NORM_CUR_FLOOR
                && cv[i].norm_score >= NORM_CTX_FLOOR
        })
    });

    let ctx_denom = max_ctx_norm.max(1.0);
    let mut ranked: Vec<(usize, Turn, f64)> = pool
        .into_iter()
        .enumerate()
        .filter_map(|(i, t)| {
            let pd = &plan_details[i];
            if pd.raw_score <= 0.0 || pd.norm_score < NORM_CUR_FLOOR {
                return None;
            }
            if has_plan_ctx_intersect {
                let cv = ctx_details.as_ref()?;
                if cv[i].norm_score < NORM_CTX_FLOOR {
                    return None;
                }
            }
            let boost = if let Some(ref cv) = ctx_details {
                let c = &cv[i];
                if c.norm_score >= NORM_CTX_FLOOR {
                    1.0 + CTX_INTERSECT_BOOST * (c.norm_score / ctx_denom).clamp(0.0, 1.0)
                } else {
                    1.0
                }
            } else {
                1.0
            };
            Some((i, t, pd.raw_score * boost))
        })
        .collect();

    if ranked.is_empty() {
        return (Vec::new(), false);
    }

    ranked.sort_by(|(_, a, x), (_, b, y)| {
        y.total_cmp(x)
            .then_with(|| b.completed_at_ms.cmp(&a.completed_at_ms))
            .then_with(|| turn_last_seq(b).cmp(&turn_last_seq(a)))
            .then_with(|| a.turn_id.cmp(&b.turn_id))
    });

    let top_score = ranked[0].2;
    let cutoff_ratio = if is_implicit_for_ctx && max_ctx_norm >= NORM_CTX_FLOOR {
        0.55
    } else {
        0.50
    };
    let cutoff = top_score * cutoff_ratio;
    let selected = ranked
        .into_iter()
        .filter(|(_, _, s)| *s >= cutoff)
        .take(max_turns)
        .map(|(_, t, _)| t)
        .collect();
    (selected, false)
}

pub fn disambiguate(query: &str, selected: &mut Vec<MemoryEntry>, candidates: &[MemoryEntry]) {
    let mentions = |part: &str| crate::text_norm::matches_word_boundary(query, part);
    selected.retain(|item| {
        let a = item.text.to_lowercase().chars().collect::<Vec<_>>();
        !candidates.iter().filter(|m| m.id != item.id).any(|other| {
            let Some((left, right)) =
                near_identical_substitution(&a.iter().collect::<String>(), &other.text)
            else {
                return false;
            };
            let left = left.as_str();
            let right = right.as_str();
            left.chars().count() >= 2
                && right.chars().count() >= 2
                && mentions(right)
                && !mentions(left)
        })
    });
}

pub(crate) fn near_identical_substitution(a: &str, b: &str) -> Option<(String, String)> {
    let a = a.to_lowercase().chars().collect::<Vec<_>>();
    let b = b.to_lowercase().chars().collect::<Vec<_>>();
    let mut prefix = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let mut suffix = a[prefix..]
        .iter()
        .rev()
        .zip(b[prefix..].iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let is_latin_word =
        |c: &char| c.is_alphanumeric() && !crate::text_norm::is_cjk_char(*c);
    let raw_left_has_latin = a[prefix..a.len() - suffix].iter().any(is_latin_word);
    let raw_right_has_latin = b[prefix..b.len() - suffix].iter().any(is_latin_word);
    if raw_left_has_latin || raw_right_has_latin {
        while prefix > 0 && is_latin_word(&a[prefix - 1]) {
            prefix -= 1;
        }
        while suffix > 0
            && a.len() - suffix >= prefix
            && b.len() - suffix >= prefix
            && is_latin_word(&a[a.len() - suffix])
        {
            suffix -= 1;
        }
    }
    let left = a[prefix..a.len() - suffix]
        .iter()
        .collect::<String>()
        .trim()
        .to_owned();
    let right = b[prefix..b.len() - suffix]
        .iter()
        .collect::<String>()
        .trim()
        .to_owned();
    let len = left.chars().count().max(right.chars().count());
    (!left.is_empty()
        && !right.is_empty()
        && len <= 32
        && prefix + suffix >= 4 * len
        && left.chars().all(char::is_alphanumeric)
        && right.chars().all(char::is_alphanumeric))
    .then_some((left, right))
}

pub const DEFAULT_BM25_CANDIDATES: usize = 12;
pub const DEFAULT_CONTEXT_CANDIDATES: usize = 4;
pub const DEFAULT_SCORE_CANDIDATES: usize = 3;

pub fn candidates_with_limits(
    query: &str,
    entries: &[MemoryEntry],
    now: i64,
    bm25_limit: usize,
    score_limit: usize,
) -> Vec<MemoryEntry> {
    candidates_with_limits_for_lang(query, entries, now, bm25_limit, score_limit, None)
}

pub fn candidates_with_limits_for_lang(
    query: &str,
    entries: &[MemoryEntry],
    now: i64,
    bm25_limit: usize,
    score_limit: usize,
    lang: Option<Lang>,
) -> Vec<MemoryEntry> {
    candidates_with_context_for_lang(query, None, entries, now, bm25_limit, 0, score_limit, lang)
}

#[allow(clippy::too_many_arguments)]
pub fn candidates_with_context_for_lang(
    query: &str,
    context_query: Option<&str>,
    entries: &[MemoryEntry],
    now: i64,
    bm25_limit: usize,
    context_limit: usize,
    score_limit: usize,
    lang: Option<Lang>,
) -> Vec<MemoryEntry> {
    candidates_with_context_trace_for_lang(
        query,
        context_query,
        entries,
        now,
        bm25_limit,
        context_limit,
        score_limit,
        lang,
    )
    .0
}

#[allow(clippy::too_many_arguments)]
pub fn candidates_with_context_trace_for_lang(
    query: &str,
    context_query: Option<&str>,
    entries: &[MemoryEntry],
    now: i64,
    bm25_limit: usize,
    context_limit: usize,
    score_limit: usize,
    lang: Option<Lang>,
) -> (Vec<MemoryEntry>, CandidatePoolTrace) {
    candidates_with_context_trace_for_lang_with_corpus(
        query,
        context_query,
        entries,
        now,
        bm25_limit,
        context_limit,
        score_limit,
        lang,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn candidates_with_context_trace_for_lang_with_corpus(
    query: &str,
    context_query: Option<&str>,
    entries: &[MemoryEntry],
    now: i64,
    bm25_limit: usize,
    context_limit: usize,
    score_limit: usize,
    lang: Option<Lang>,
    corpus_size: Option<usize>,
) -> (Vec<MemoryEntry>, CandidatePoolTrace) {
    let snap = crate::rsi::active_profile();
    let ov = snap.as_ref().map(|s| &s.text_overlay);
    let cur_clean = crate::text_norm::strip_recall_followup_fillers_with_overlay(query, lang, ov);
    let trimmed_ctx = context_query.map(str::trim).filter(|s| !s.is_empty());
    let ctx_clean = trimmed_ctx
        .map(|ctx| crate::text_norm::strip_recall_followup_fillers_with_overlay(ctx, lang, ov))
        .unwrap_or_default();
    let mut trace = CandidatePoolTrace {
        cur_filler_clean: cur_clean.clone(),
        ctx_filler_clean: ctx_clean.clone(),
        ..CandidatePoolTrace::default()
    };
    let cur_details = if cur_clean.emptied {
        vec![Bm25fDocDetail::default(); entries.len()]
    } else {
        bm25f_details_for_lang_with_overlay_and_corpus(
            &cur_clean.cleaned_query,
            entries,
            lang,
            ov,
            corpus_size,
        )
    };
    let mut chosen = if bm25_limit == 0 || cur_clean.emptied {
        Vec::new()
    } else {
        let mut ranked = entries
            .iter()
            .zip(&cur_details)
            .filter_map(|(m, d)| (d.raw_score > 0.0).then_some((m, d.raw_score)))
            .collect::<Vec<_>>();
        ranked.sort_by(|(a, x), (b, y)| {
            y.total_cmp(x)
                .then_with(|| memory::compare(b, a, now))
                .then_with(|| a.id.cmp(&b.id))
        });
        ranked
            .into_iter()
            .take(bm25_limit)
            .map(|(m, _)| m.clone())
            .collect()
    };
    trace.bm25_channel_count = chosen.len();
    let has_pronoun = crate::text_norm::has_implicit_pronoun(query, lang);
    let cur_tok_cnt = if cur_clean.emptied {
        0
    } else {
        tokens_for_lang_with_overlay(&cur_clean.cleaned_query, lang, ov)
            .into_iter()
            .collect::<BTreeSet<_>>()
            .len()
    };
    let is_short_elliptical = if crate::text_norm::contains_cjk(&cur_clean.cleaned_query) {
        cur_tok_cnt <= 3
    } else {
        cur_tok_cnt <= 2
    };
    let max_cur_norm = if cur_clean.emptied || chosen.is_empty() {
        0.0
    } else {
        cur_details
            .iter()
            .map(|d| d.norm_score)
            .fold(0.0_f64, f64::max)
    };
    let need_context_channel =
        has_pronoun || cur_clean.emptied || is_short_elliptical || max_cur_norm < NORM_CUR_FLOOR;
    if context_limit > 0 && need_context_channel {
        if let Some(raw_ctx) = trimmed_ctx {
            let effective_ctx = if ctx_clean.emptied {
                raw_ctx
            } else {
                ctx_clean.cleaned_query.as_str()
            };
            let ctx_ranked = rank_for_lang_with_corpus(
                effective_ctx,
                entries,
                false,
                now,
                context_limit + chosen.len(),
                lang,
                corpus_size,
            );
            let mut added = 0usize;
            for item in ctx_ranked {
                if added >= context_limit {
                    break;
                }
                if !chosen.iter().any(|c| c.id == item.id) {
                    chosen.push(item);
                    added += 1;
                }
            }
            trace.context_channel_count = added;
        }
    }
    if score_limit > 0 {
        let total_budget = bm25_limit
            .saturating_add(context_limit)
            .saturating_add(score_limit);
        let mut remaining = entries
            .iter()
            .filter(|m| !chosen.iter().any(|c| c.id == m.id))
            .collect::<Vec<_>>();
        remaining.sort_by(|a, b| memory::compare(b, a, now));
        let effective_total = corpus_size.unwrap_or(entries.len()).max(entries.len());
        let small_bank = effective_total <= total_budget;
        trace.small_bank_short_circuit = small_bank;
        let fill = if small_bank {
            remaining.len()
        } else {
            score_limit.min(remaining.len())
        };
        trace.score_channel_count = fill;
        chosen.extend(remaining.into_iter().take(fill).cloned());
    }
    (chosen, trace)
}

pub fn candidates(query: &str, entries: &[MemoryEntry], now: i64) -> Vec<MemoryEntry> {
    candidates_with_limits(
        query,
        entries,
        now,
        DEFAULT_BM25_CANDIDATES,
        DEFAULT_SCORE_CANDIDATES,
    )
}

pub fn sanitize_triggers(text: &str, proposed: &[String]) -> Vec<String> {
    let text_lower = text.to_lowercase();
    let text_folded = crate::text_norm::fold_for_search(text);
    let mut result = Vec::new();
    let mut seen = BTreeSet::new();
    let mut total = 0usize;
    for raw in proposed {
        for part in raw.split([',', '，', '、', ';', '；', '|', '\n']) {
            let trigger = part.trim();
            let normalized = trigger.to_lowercase();
            let folded = crate::text_norm::fold_for_search(trigger);
            if trigger.is_empty()
                || trigger.len() > RECALL_TRIGGER_TEXT_BYTES
                || trigger.chars().any(char::is_control)
                || text_lower.contains(&normalized)
                || (!folded.is_empty() && text_folded.contains(&folded))
                || seen.contains(&folded)
            {
                continue;
            }
            let next_total = total + trigger.len() + 1;
            if result.len() >= RECALL_TRIGGER_ITEMS || next_total > RECALL_TRIGGER_BYTES {
                continue;
            }
            seen.insert(folded);
            total = next_total;
            result.push(trigger.to_owned());
        }
    }
    result
}

pub fn has_partition_anchor(query: &str, entries: &[MemoryEntry], index: usize) -> bool {
    let Some(entry) = entries.get(index) else {
        return false;
    };
    let terms = tokens(query).into_iter().collect::<BTreeSet<_>>();
    let target = tokens(&entry.text);
    let others = entries.iter().map(|m| tokens(&m.text)).collect::<Vec<_>>();
    let shared = terms
        .iter()
        .filter(|term| target.contains(term))
        .collect::<Vec<_>>();
    shared.len() >= 2
        || shared.iter().any(|term| {
            entries.len() == 1
                || others.iter().filter(|doc| doc.contains(term)).count() < entries.len()
        })
}

#[cfg(test)]
mod scale_free_fallback_tests {
    use super::*;
    use crate::contract::MemoryUsage;

    fn make_entry(id: &str, text: &str, triggers: &[&str], access_count: u64, days_ago: i64, now: i64) -> MemoryEntry {
        let ts = now - days_ago * 86_400_000;
        MemoryEntry {
            id: id.to_owned(),
            text: text.to_owned(),
            kind: crate::contract::MemoryKind::Memory,
            created_at_ms: ts,
            create_time: "2026/12/01".to_owned(),
            validity_date: String::new(),
            updated_at_ms: ts,
            last_accessed_at_ms: ts,
            source_thread_id: "thr-test".to_owned(),
            source_turn_id: "turn-test".to_owned(),
            user_asserted: true,
            evidence: text.to_owned(),
            recall_triggers: triggers.iter().map(|s| (*s).to_owned()).collect(),
            usage: MemoryUsage {
                access_count,
                recall_count: access_count,
                last_recalled_at_ms: Some(ts),
                last_confirmed_at_ms: Some(ts),
                last_reviewed_at_ms: None,
                retention_protected: false,
            },
            namespace: String::new(),
            memory_key: String::new(),
            row_revision: 1,
        }
    }

    #[test]
    fn single_entry_trigger_only_hit_not_false_rejected() {
        let now = 1_797_400_000_000;
        let entries = vec![make_entry(
            "m1",
            "妈妈对虾蟹严重过敏",
            &["海鲜忌口", "晚饭", "聚餐"],
            1,
            90,
            now,
        )];
        let (res, trace) = rank_fallback_with_context_trace_for_lang(
            "有什么聚餐建议？",
            None,
            &entries,
            now,
            3,
            Some(Lang::ZhHans),
        );
        assert_eq!(res.len(), 1);
        assert_eq!(res[0].id, "m1");
        assert_eq!(trace.branch, "current_primary");
        assert!(trace.max_cur_norm >= NORM_CUR_FLOOR);
    }

    #[test]
    fn eight_trigger_entry_in_large_bank_not_penalized_out() {
        let now = 1_797_400_000_000;
        let mut entries = vec![make_entry(
            "m_target",
            "妈妈对虾蟹严重过敏，不能吃带壳海产",
            &["聚餐", "晚饭", "买菜", "请客", "饮食", "菜谱", "点菜", "做饭"],
            1,
            60,
            now,
        )];
        for i in 0..49 {
            entries.push(make_entry(
                &format!("m_noise_{i}"),
                &format!("用户日常记录编号{i}，喜欢散步听书喝茶"),
                &["习惯", "日常"],
                30,
                0,
                now,
            ));
        }
        let (res, trace) = rank_fallback_with_context_trace_for_lang(
            "买菜清单",
            None,
            &entries,
            now,
            3,
            Some(Lang::ZhHans),
        );
        assert!(!res.is_empty());
        assert_eq!(res[0].id, "m_target");
        assert_eq!(trace.branch, "current_primary");
    }

    #[test]
    fn small_bank_all_doc_generic_word_is_blocked() {
        let now = 1_797_400_000_000;
        let entries = (0..5)
            .map(|i| {
                make_entry(
                    &format!("m{i}"),
                    &format!("用户偏好记录项目{i}是晴天出行"),
                    &[],
                    2,
                    5,
                    now,
                )
            })
            .collect::<Vec<_>>();
        let (res, trace) = rank_fallback_with_context_trace_for_lang(
            "晴天",
            None,
            &entries,
            now,
            3,
            Some(Lang::ZhHans),
        );
        assert!(res.is_empty());
        assert_eq!(trace.branch, "empty");
        assert!(trace.max_cur_norm < NORM_CUR_FLOOR);
    }

    #[test]
    fn large_bank_implicit_followup_avoids_filler_collision_and_uses_context() {
        let now = 1_797_400_000_000;
        let mut entries = vec![
            make_entry(
                "m_allergy",
                "妈妈对虾蟹等海鲜严重过敏，做饭绝对不能放海鲜。",
                &["晚饭", "忌口", "买菜"],
                1,
                90,
                now,
            ),
            make_entry(
                "m_jacket",
                "洗羽绒服要注意不能烘干，只能阴干。",
                &["洗衣", "羽绒服"],
                40,
                0,
                now,
            ),
        ];
        for i in 0..58 {
            entries.push(make_entry(
                &format!("m_hot_{i}"),
                &format!("每天早上喝手冲耶加雪菲咖啡记录{i}，水温92度"),
                &["咖啡", "早餐"],
                40,
                0,
                now,
            ));
        }
        let (res, trace) = rank_fallback_with_context_trace_for_lang(
            "有什么要注意的吗？",
            Some("今晚妈妈要来家里吃晚饭，我打算去买点菜"),
            &entries,
            now,
            3,
            Some(Lang::ZhHans),
        );
        assert_eq!(trace.branch, "context_fallback");
        assert!(trace.cur_filler_clean.emptied);
        assert!(!res.is_empty());
        assert_eq!(res[0].id, "m_allergy");
        assert!(!res.iter().any(|m| m.id == "m_jacket"));
    }

    #[test]
    fn crisp_short_topic_switch_stays_in_current_branch_without_leak() {
        let now = 1_797_400_000_000;
        let mut entries = vec![
            make_entry(
                "m_allergy",
                "妈妈对虾蟹等海鲜严重过敏，做饭绝对不能放海鲜。",
                &["晚饭", "忌口", "买菜"],
                5,
                1,
                now,
            ),
            make_entry(
                "m_coffee",
                "平时喜欢喝浅烘耶加雪菲手冲咖啡，冲泡水温92度。",
                &["咖啡豆", "手冲"],
                3,
                5,
                now,
            ),
        ];
        for i in 0..30 {
            entries.push(make_entry(
                &format!("m_pad_{i}"),
                &format!("书房照明亮度记录第{i}条"),
                &["灯光"],
                10,
                2,
                now,
            ));
        }
        let (res, trace) = rank_fallback_with_context_trace_for_lang(
            "咖啡呢？",
            Some("今晚妈妈要来家里吃晚饭，我打算去买点菜"),
            &entries,
            now,
            3,
            Some(Lang::ZhHans),
        );
        assert_eq!(trace.branch, "current_primary");
        assert!(!trace.single_bigram_override);
        assert_eq!(res.len(), 1);
        assert_eq!(res[0].id, "m_coffee");
    }

    #[test]
    fn weak_single_bigram_accidental_collision_overrides_to_strong_context() {
        let now = 1_797_400_000_000;
        let mut entries = vec![
            make_entry(
                "m_allergy",
                "妈妈对虾蟹等海鲜严重过敏，晚饭做饭绝对不能放海鲜。",
                &["晚饭", "买菜", "忌口"],
                2,
                10,
                now,
            ),
            make_entry(
                "m_distractor",
                "周末去郊外徒步爬山需要带登山杖和冲锋衣。",
                &["行程", "装备", "露营", "徒步", "户外"],
                15,
                0,
                now,
            ),
        ];
        for i in 0..48 {
            entries.push(make_entry(
                &format!("m_pad_{i}"),
                &format!("客厅扫地机定时清洁参数记录{i}"),
                &["扫地", "保洁"],
                20,
                1,
                now,
            ));
        }
        let (res, trace) = rank_fallback_with_context_trace_for_lang(
            "顺便帮我看看行程安排情况",
            Some("今晚妈妈要来家里吃晚饭，我打算去买点菜"),
            &entries,
            now,
            3,
            Some(Lang::ZhHans),
        );
        assert!(trace.single_bigram_override);
        assert_eq!(trace.branch, "context_fallback");
        assert!(!res.is_empty());
        assert_eq!(res[0].id, "m_allergy");
    }

    #[test]
    fn crisp_short_trigger_only_topic_switch_holds_branch_a_under_strong_context() {
        let now = 1_797_400_000_000;
        let mut entries = vec![
            make_entry(
                "m_allergy",
                "妈妈对虾蟹等海鲜严重过敏，外食必须避开。",
                &["聚餐", "晚饭", "买菜", "忌口"],
                1,
                30,
                now,
            ),
            make_entry(
                "m_printer",
                "书房的兄弟激光打印机HL-L2375DW必须用TN-2412原装碳粉盒。",
                &["打印耗材", "办公设备", "硒鼓更换"],
                15,
                0,
                now,
            ),
        ];
        for i in 0..58 {
            entries.push(make_entry(
                &format!("m_pad_{i}"),
                &format!("走廊智能门锁电池记录第{i}条"),
                &["门禁", "安防"],
                5,
                2,
                now,
            ));
        }
        let (res, trace) = rank_fallback_with_context_trace_for_lang(
            "聚餐呢？",
            Some("书房那台兄弟激光打印机碳粉快见底了，周末买个碳粉盒换上"),
            &entries,
            now,
            3,
            Some(Lang::ZhHans),
        );
        assert!(!trace.single_bigram_override);
        assert_eq!(trace.branch, "current_primary");
        assert!(!res.is_empty());
        assert_eq!(res[0].id, "m_allergy");
        assert!(!res.iter().any(|m| m.id == "m_printer"));
    }
}
