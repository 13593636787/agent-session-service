//! Bounded fielded BM25F over a memory partition, with relevance-gated decay fallback.
use crate::{
    contract::{
        MemoryEntry, RECALL_TRIGGER_BYTES, RECALL_TRIGGER_ITEMS, RECALL_TRIGGER_TEXT_BYTES,
    },
    memory,
};
use std::collections::{BTreeMap, BTreeSet};

const K1: f64 = 1.2;
const B_TEXT: f64 = 0.75;
const B_TRIGGERS: f64 = 0.75;
const TEXT_FIELD_WEIGHT: f64 = 0.75;
const TRIGGER_FIELD_WEIGHT: f64 = 0.25;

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

fn average_length(docs: &[Vec<String>]) -> f64 {
    (docs.iter().map(Vec::len).sum::<usize>() as f64 / docs.len().max(1) as f64).max(1.0)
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

/// Calculate fielded BM25 (BM25F) over the memory text and recall-trigger
/// fields. A query term receives one document-level IDF based on whether it
/// occurs in either field, while the field-normalized term frequencies are
/// combined before BM25 saturation. This avoids independently normalizing the
/// two fields and then adding scores, which is not BM25F and can make a weak
/// trigger hit look as strong as a direct fact match.
pub fn bm25f_scores(query: &str, entries: &[MemoryEntry]) -> Vec<f64> {
    let text_docs = entries.iter().map(|m| tokens(&m.text)).collect::<Vec<_>>();
    let trigger_docs = entries
        .iter()
        .map(|m| {
            m.recall_triggers
                .iter()
                .flat_map(|t| tokens(t))
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    let query_terms = tokens(query).into_iter().collect::<BTreeSet<_>>();
    let document_count = entries.len();
    if document_count == 0 || query_terms.is_empty() {
        return vec![0.0; document_count];
    }
    let avg_text = average_length(&text_docs);
    let avg_triggers = average_length(&trigger_docs);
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
        .filter(|(_, df)| **df > 0 && **df * 2 <= document_count)
        .map(|(term, _)| *term)
        .collect::<Vec<_>>();

    (0..document_count)
        .map(|index| {
            // Common corpus vocabulary alone is not evidence for an answer.
            // Small partitions have too little data for a document-frequency stop rule.
            let has_specific = specific.is_empty()
                || specific.iter().any(|term| {
                    text_docs[index].contains(term) || trigger_docs[index].contains(term)
                });
            if (document_count >= 10 && specific.is_empty()) || !has_specific {
                return 0.0;
            }
            frequencies
                .iter()
                .map(|(term, df)| {
                    if *df == 0 {
                        return 0.0;
                    }
                    let text_tf = text_docs[index].iter().filter(|t| *t == *term).count() as f64;
                    let trigger_tf =
                        trigger_docs[index].iter().filter(|t| *t == *term).count() as f64;
                    let normalized_text_tf = text_tf
                        / (1.0 - B_TEXT + B_TEXT * text_docs[index].len() as f64 / avg_text);
                    let normalized_trigger_tf = trigger_tf
                        / (1.0 - B_TRIGGERS
                            + B_TRIGGERS * trigger_docs[index].len() as f64 / avg_triggers);
                    let fielded_tf = TEXT_FIELD_WEIGHT * normalized_text_tf
                        + TRIGGER_FIELD_WEIGHT * normalized_trigger_tf;
                    if fielded_tf == 0.0 {
                        return 0.0;
                    }
                    let idf = (1.0
                        + (document_count as f64 - *df as f64 + 0.5) / (*df as f64 + 0.5))
                        .ln();
                    idf * fielded_tf * (K1 + 1.0) / (fielded_tf + K1)
                })
                .sum()
        })
        .collect()
}

fn lexical_scores(query: &str, entries: &[MemoryEntry]) -> Vec<f64> {
    bm25f_scores(query, entries)
}

/// No lexical match means no fallback. Popular unrelated memories cannot enter.
/// `lexical_score` is the fielded BM25F score over text and recall triggers.
/// It is not a sum of independently max-normalized field scores.
pub fn rank(
    query: &str,
    entries: &[MemoryEntry],
    hybrid: bool,
    now: i64,
    limit: usize,
) -> Vec<MemoryEntry> {
    let scores = lexical_scores(query, entries);
    let max_decay = entries
        .iter()
        .zip(&scores)
        .filter(|(_, lexical)| **lexical > 0.0)
        .map(|(m, _)| memory::score(m, now))
        .fold(0.0, f64::max);
    let mut ranked = entries
        .iter()
        .zip(scores)
        .filter_map(|(m, bm25)| {
            if bm25 <= 0.0 {
                return None;
            }
            let score = if hybrid {
                let decay = if max_decay > 0.0 {
                    memory::score(m, now) / max_decay
                } else {
                    0.0
                };
                0.7 * bm25 + 0.3 * decay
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

pub const DEFAULT_BM25_CANDIDATES: usize = 20;
pub const DEFAULT_SCORE_CANDIDATES: usize = 10;

/// Lexical hits plus distinct usage-score candidates with configurable limits.
pub fn candidates_with_limits(
    query: &str,
    entries: &[MemoryEntry],
    now: i64,
    bm25_limit: usize,
    score_limit: usize,
) -> Vec<MemoryEntry> {
    let mut chosen = if bm25_limit == 0 {
        Vec::new()
    } else {
        rank(query, entries, false, now, bm25_limit)
    };
    if score_limit > 0 {
        let mut remaining = entries
            .iter()
            .filter(|m| !chosen.iter().any(|c| c.id == m.id))
            .collect::<Vec<_>>();
        remaining.sort_by(|a, b| memory::compare(b, a, now));
        chosen.extend(remaining.into_iter().take(score_limit).cloned());
    }
    chosen
}

/// Twenty lexical hits plus ten distinct usage-score candidates (at most thirty).
pub fn candidates(query: &str, entries: &[MemoryEntry], now: i64) -> Vec<MemoryEntry> {
    candidates_with_limits(
        query,
        entries,
        now,
        DEFAULT_BM25_CANDIDATES,
        DEFAULT_SCORE_CANDIDATES,
    )
}

/// Keep only bounded recall-only expansion terms. A trigger that already
/// occurs in the memory text adds no lexical field for BM25F and is therefore
/// removed. Semantic relevance is a model responsibility; the program does not
/// guess which locally meaningful words are "generic".
pub fn sanitize_triggers(text: &str, proposed: &[String]) -> Vec<String> {
    let text = text.to_lowercase();
    let mut result = Vec::new();
    let mut seen = BTreeSet::new();
    let mut total = 0usize;
    for raw in proposed {
        let trigger = raw.trim();
        let normalized = trigger.to_lowercase();
        if trigger.is_empty()
            || trigger.len() > RECALL_TRIGGER_TEXT_BYTES
            || trigger.chars().any(char::is_control)
            || text.contains(&normalized)
            || seen.contains(&normalized)
        {
            continue;
        }
        let next_total = total + trigger.len() + 1;
        if result.len() >= RECALL_TRIGGER_ITEMS || next_total > RECALL_TRIGGER_BYTES {
            continue;
        }
        seen.insert(normalized);
        total = next_total;
        result.push(trigger.to_owned());
    }
    result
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
