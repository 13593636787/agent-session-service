use crate::{
    contract::{now_ms, MemoryEntry, Turn},
    lang::Lang,
};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, sync::atomic::Ordering};

fn should_sample(seed: &str, rate: f64) -> bool {
    if rate <= 0.0 || !rate.is_finite() {
        return false;
    }
    if rate >= 1.0 {
        return true;
    }
    let digest = Sha256::digest(seed.as_bytes());
    let sample = u64::from_be_bytes(digest[..8].try_into().unwrap_or([0; 8]));
    let ratio = (sample as f64) / (u64::MAX as f64);
    ratio <= rate
}

pub fn should_sample_context_shadow(
    raw_query: &str,
    stripped_query: &str,
    thread_turn_count: usize,
) -> bool {
    if !crate::rsi::has_shadow_profile() {
        return false;
    }
    crate::rsi::with_runtime(|rt| {
        let seed = format!(
            "ctx:{}:{}:{}",
            raw_query.len(),
            thread_turn_count,
            stripped_query
        );
        should_sample(&seed, rt.config.shadow_sample_rate)
    })
    .unwrap_or(false)
}

#[allow(clippy::too_many_arguments)]
pub fn maybe_compare_memory_fallback(
    active_version: &str,
    query: &str,
    context_query: Option<&str>,
    entries: &[MemoryEntry],
    now: i64,
    limit: usize,
    lang: Option<Lang>,
    active_branch: &str,
    active_top1: Option<&str>,
) {
    if !crate::rsi::has_shadow_profile() {
        return;
    }
    crate::rsi::with_runtime(|rt| {
        let Some(shadow) = rt.shadow_profile() else {
            return;
        };
        let seed = format!("mem:{}:{}:{}", query.len(), entries.len(), query);
        if !should_sample(&seed, rt.config.shadow_sample_rate) {
            return;
        }
        let (shadow_items, shadow_trace) =
            crate::retrieval::rank_fallback_with_context_trace_for_lang_with_overlay(
                query,
                context_query,
                entries,
                now,
                limit,
                lang,
                Some(&shadow.text_overlay),
            );
        let shadow_top1 = shadow_items.first().map(|m| m.id.as_str());
        let branch_flip = active_branch != shadow_trace.branch;
        let top1_changed = active_top1 != shadow_top1;
        rt.stats.shadow_comparisons.fetch_add(1, Ordering::Relaxed);
        if branch_flip {
            rt.stats.shadow_branch_flips.fetch_add(1, Ordering::Relaxed);
        }
        if top1_changed {
            rt.stats.shadow_top1_changes.fetch_add(1, Ordering::Relaxed);
        }
        if branch_flip || top1_changed {
            let record = json!({
                "ts_ms": now_ms(),
                "kind": "shadow_diff",
                "mode": "memory_fallback",
                "active_version": active_version,
                "shadow_version": shadow.version,
                "bank_size": entries.len(),
                "query_bytes": query.len(),
                "has_context": context_query.is_some_and(|s| !s.trim().is_empty()),
                "active_branch": active_branch,
                "shadow_branch": shadow_trace.branch,
                "active_top1": active_top1,
                "shadow_top1": shadow_top1,
                "branch_flip": branch_flip,
                "top1_changed": top1_changed,
                "shadow_max_cur_norm": (shadow_trace.max_cur_norm * 10000.0).round() / 10000.0,
                "shadow_max_ctx_norm": (shadow_trace.max_ctx_norm * 10000.0).round() / 10000.0,
            });
            if !rt.writer.enqueue(
                rt.shadow_diff_path(),
                rt.config.signals_max_file_bytes,
                &record,
            ) {
                rt.stats.io_dropped.fetch_add(1, Ordering::Relaxed);
            }
        }
    });
}

#[allow(clippy::too_many_arguments)]
pub fn maybe_compare_context_fallback(
    active_version: &str,
    raw_query: &str,
    stripped_query: &str,
    context_query: Option<&str>,
    antecedent_turn_ids: &BTreeSet<String>,
    cur_turns: Vec<Turn>,
    ctx_turns: Vec<Turn>,
    thread_turn_count: usize,
    max_turns: usize,
    lang: Option<Lang>,
    active_branch: &str,
    active_top1: Option<&str>,
) {
    if !crate::rsi::has_shadow_profile() {
        return;
    }
    crate::rsi::with_runtime(|rt| {
        let Some(shadow) = rt.shadow_profile() else {
            return;
        };
        let (shadow_turns, shadow_trace) =
            crate::retrieval::rank_context_turns_fallback_with_trace_with_overlay(
                raw_query,
                stripped_query,
                context_query,
                antecedent_turn_ids,
                cur_turns,
                ctx_turns,
                thread_turn_count,
                max_turns,
                lang,
                Some(&shadow.text_overlay),
            );
        let shadow_top1 = shadow_turns.first().map(|t| t.turn_id.as_str());
        let branch_flip = active_branch != shadow_trace.branch;
        let top1_changed = active_top1 != shadow_top1;
        rt.stats.shadow_comparisons.fetch_add(1, Ordering::Relaxed);
        if branch_flip {
            rt.stats.shadow_branch_flips.fetch_add(1, Ordering::Relaxed);
        }
        if top1_changed {
            rt.stats.shadow_top1_changes.fetch_add(1, Ordering::Relaxed);
        }
        if branch_flip || top1_changed {
            let record = json!({
                "ts_ms": now_ms(),
                "kind": "shadow_diff",
                "mode": "context_fallback",
                "active_version": active_version,
                "shadow_version": shadow.version,
                "thread_turn_count": thread_turn_count,
                "query_bytes": raw_query.len(),
                "has_context": context_query.is_some_and(|s| !s.trim().is_empty()),
                "active_branch": active_branch,
                "shadow_branch": shadow_trace.branch,
                "active_top1": active_top1,
                "shadow_top1": shadow_top1,
                "branch_flip": branch_flip,
                "top1_changed": top1_changed,
                "shadow_max_cur_norm": (shadow_trace.max_cur_norm * 10000.0).round() / 10000.0,
                "shadow_max_ctx_norm": (shadow_trace.max_ctx_norm * 10000.0).round() / 10000.0,
            });
            if !rt.writer.enqueue(
                rt.shadow_diff_path(),
                rt.config.signals_max_file_bytes,
                &record,
            ) {
                rt.stats.io_dropped.fetch_add(1, Ordering::Relaxed);
            }
        }
    });
}
