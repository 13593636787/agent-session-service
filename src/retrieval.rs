//! Bounded BM25 over a memory partition, with relevance-gated decay fallback.
use crate::{contract::MemoryEntry, tiering};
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
        .filter(|(_, df)| **df > 0 && **df * 2 < docs.len())
        .map(|(term, _)| *term)
        .collect::<Vec<_>>();
    docs.iter()
        .map(|doc| {
            if !specific.is_empty() && !specific.iter().any(|term| doc.contains(term)) {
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
    let eligible = entries
        .iter()
        .filter(|m| m.superseded_by.is_none())
        .cloned()
        .collect::<Vec<_>>();
    let entries = eligible.as_slice();
    let scores = bm25_scores(query, entries);
    let max_bm25 = scores.iter().copied().fold(0.0_f64, f64::max);
    let max_log = entries
        .iter()
        .zip(&scores)
        .filter(|(m, s)| **s > 0.0 && m.superseded_by.is_none())
        .map(|(m, _)| tiering::log_score(m, now))
        .fold(f64::NEG_INFINITY, f64::max);
    let mut ranked = entries
        .iter()
        .zip(scores)
        .filter_map(|(m, bm25)| {
            if bm25 <= 0.0 || m.superseded_by.is_some() {
                return None;
            }
            let score = if hybrid {
                0.7 * bm25 / max_bm25 + 0.3 * (tiering::log_score(m, now) - max_log).exp()
            } else {
                bm25
            };
            Some((m, score))
        })
        .collect::<Vec<_>>();
    ranked.sort_by(|(a, x), (b, y)| {
        y.total_cmp(x)
            .then_with(|| tiering::compare(b, a, now))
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
        !candidates
            .iter()
            .filter(|m| m.id != item.id && m.superseded_by.is_none())
            .any(|other| {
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
