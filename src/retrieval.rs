//! Bounded BM25 over a memory partition, with relevance-gated decay fallback.
use crate::{contract::MemoryEntry, memory};
use std::collections::{BTreeMap, BTreeSet};

const K1: f64 = 1.2;
const B: f64 = 0.75;

// CJK bigrams need no external dictionary; Latin words and numbers stay intact.
fn tokens(text: &str) -> Vec<String> {
    let mut result = Vec::new();
    let mut word = String::new();
    let mut previous = None;
    for ch in text.to_lowercase().chars() {
        if ('\u{3400}'..='\u{9fff}').contains(&ch) {
            if !word.is_empty() {
                result.push(std::mem::take(&mut word));
            }
            if let Some(prev) = previous {
                result.push(format!("{prev}{ch}"));
            }
            previous = Some(ch);
        } else {
            previous = None;
            if ch.is_alphanumeric() {
                word.push(ch);
            } else if !word.is_empty() {
                result.push(std::mem::take(&mut word));
            }
        }
    }
    if !word.is_empty() {
        result.push(word);
    }
    result
}

pub fn bm25_scores(query: &str, entries: &[MemoryEntry]) -> Vec<f64> {
    let query = tokens(query).into_iter().collect::<BTreeSet<_>>();
    let docs = entries.iter().map(|m| tokens(&m.text)).collect::<Vec<_>>();
    let avg = (docs.iter().map(Vec::len).sum::<usize>() as f64 / docs.len().max(1) as f64).max(1.0);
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
            // Common corpus vocabulary alone is not evidence for an answer.
            // Small partitions have too little data for a document-frequency stop rule.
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
                    idf * tf * (K1 + 1.0) / (tf + K1 * (1.0 - B + B * doc.len() as f64 / avg))
                })
                .sum()
        })
        .collect()
}

/// No lexical match means no fallback. Popular unrelated memories cannot enter.
/// Each dimension is max-normalized within the relevant candidates before weighting.
pub fn rank(
    query: &str,
    entries: &[MemoryEntry],
    hybrid: bool,
    now: i64,
    limit: usize,
) -> Vec<MemoryEntry> {
    let scores = bm25_scores(query, entries);
    let max_bm25 = scores.iter().copied().fold(0.0_f64, f64::max);
    let max_log = entries
        .iter()
        .zip(&scores)
        .filter(|(_, s)| **s > 0.0)
        .map(|(m, _)| memory::log_score(m, now))
        .fold(f64::NEG_INFINITY, f64::max);
    let mut ranked = entries
        .iter()
        .zip(scores)
        .filter_map(|(m, bm25)| {
            if bm25 <= 0.0 {
                return None;
            }
            let score = if hybrid {
                0.7 * bm25 / max_bm25 + 0.3 * (memory::log_score(m, now) - max_log).exp()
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

/// Only resolve one explicit textual substitution in otherwise near-identical
/// facts. Do not require lexical overlap for general semantic paraphrases.
pub fn disambiguate(query: &str, selected: &mut Vec<MemoryEntry>, candidates: &[MemoryEntry]) {
    let query = query.to_lowercase();
    let mentions = |part: &str| {
        if part.is_ascii() {
            query.match_indices(part).any(|(i, _)| {
                !query[..i]
                    .chars()
                    .next_back()
                    .is_some_and(|c| c.is_alphanumeric())
                    && !query[i + part.len()..]
                        .chars()
                        .next()
                        .is_some_and(|c| c.is_alphanumeric())
            })
        } else {
            query.contains(part)
        }
    };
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

/// Return the single short changed span in otherwise near-identical facts.
/// This is textual ambiguity evidence, not a semantic entity classifier.
pub(crate) fn near_identical_substitution(a: &str, b: &str) -> Option<(String, String)> {
    let a = a.to_lowercase().chars().collect::<Vec<_>>();
    let b = b.to_lowercase().chars().collect::<Vec<_>>();
    let prefix = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let suffix = a[prefix..]
        .iter()
        .rev()
        .zip(b[prefix..].iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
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

/// Twenty lexical hits plus ten distinct usage-score candidates (at most thirty).
pub fn candidates(query: &str, entries: &[MemoryEntry], now: i64) -> Vec<MemoryEntry> {
    let mut chosen = rank(query, entries, false, now, 20);
    let mut remaining = entries
        .iter()
        .filter(|m| !chosen.iter().any(|c| c.id == m.id))
        .collect::<Vec<_>>();
    remaining.sort_by(|a, b| memory::compare(b, a, now));
    chosen.extend(remaining.into_iter().take(10).cloned());
    chosen
}

/// A destructive operation needs an anchor beyond vocabulary shared by every
/// memory in the partition. This is a conservative precondition, not proof of entailment.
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
