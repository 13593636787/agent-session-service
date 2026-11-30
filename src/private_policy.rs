//! Deterministic admission and tier invariants. Model proposals never own capacity or identity updates.
use crate::{
    contract::*,
    error::{Error, Result},
};
use regex::Regex;
use serde::Deserialize;
use std::{collections::BTreeMap, sync::LazyLock};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rules {
    noise: String,
    device_command: String,
    no_recall: String,
    context_device_command: String,
    dialogue_reference: String,
    durable: String,
    recall_intent: String,
    conflict: String,
    conflict_fields: Vec<String>,
    entity: String,
    question: String,
}
pub struct PrivatePolicy {
    noise: Regex,
    device_command: Regex,
    no_recall: Regex,
    context_device_command: Regex,
    dialogue_reference: Regex,
    durable: Regex,
    recall_intent: Regex,
    conflict: Regex,
    conflict_fields: Vec<String>,
    entity: Regex,
    question: Regex,
}
static RULES: LazyLock<Result<PrivatePolicy>> =
    LazyLock::new(|| PrivatePolicy::parse(include_str!("../config/private_policy.toml")));
pub fn rules() -> Result<&'static PrivatePolicy> {
    RULES
        .as_ref()
        .map_err(|_| Error::Invalid("private_policy_invalid"))
}
impl PrivatePolicy {
    pub fn parse(text: &str) -> Result<Self> {
        let r: Rules =
            toml::from_str(text).map_err(|_| Error::Invalid("private_policy_invalid"))?;
        let regex = |s: &str| {
            if s.is_empty() || s.len() > 4096 {
                return Err(Error::Invalid("private_policy_regex"));
            }
            Regex::new(s).map_err(|_| Error::Invalid("private_policy_regex"))
        };
        if r.conflict_fields.is_empty()
            || r.conflict_fields.len() > 32
            || r.conflict_fields
                .iter()
                .any(|s| s.is_empty() || s.len() > 64)
        {
            return Err(Error::Invalid("conflict_fields"));
        }
        Ok(Self {
            noise: regex(&r.noise)?,
            device_command: regex(&r.device_command)?,
            no_recall: regex(&r.no_recall)?,
            context_device_command: regex(&r.context_device_command)?,
            dialogue_reference: regex(&r.dialogue_reference)?,
            durable: regex(&r.durable)?,
            recall_intent: regex(&r.recall_intent)?,
            conflict: regex(&r.conflict)?,
            conflict_fields: r.conflict_fields,
            entity: regex(&r.entity)?,
            question: regex(&r.question)?,
        })
    }
    pub fn noise_only(&self, text: &str) -> bool {
        let parts = text
            .split(['。', '！', '!', '；', ';', '，', ',', '\n'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>();
        !parts.is_empty() && parts.iter().all(|s| self.noise.is_match(s))
    }
    pub fn no_information(&self, text: &str) -> bool {
        let parts = text
            .split(['。', '！', '!', '；', ';', '，', ',', '\n'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>();
        !parts.is_empty()
            && parts.iter().all(|part| {
                self.noise.is_match(part)
                    || ((self.device_command.is_match(part)
                        || (self.context_device_command.is_match(part)
                            && !self.dialogue_reference.is_match(part)))
                        && !self.durable.is_match(part))
            })
    }
    pub fn skip_context_recall(&self, text: &str) -> bool {
        self.skip_recall(text)
            || (self.context_device_command.is_match(text)
                && !self.dialogue_reference.is_match(text))
    }
    pub fn skip_recall(&self, text: &str) -> bool {
        self.noise_only(text)
            || (!self.recall_intent.is_match(text)
                && (self.no_information(text) || self.no_recall.is_match(text)))
    }
    pub fn admits(&self, text: &str) -> bool {
        !self.question.is_match(text)
            && !self.noise_only(text)
            && (!self.device_command.is_match(text.trim()) || self.durable.is_match(text))
    }
    pub fn note_fact(&self, text: &str) -> bool {
        self.admits(text) && (self.entity.is_match(text) || self.durable.is_match(text))
    }
    pub fn fact_key(&self, text: &str) -> Option<String> {
        self.conflict
            .captures(text)
            .and_then(|c| c.name("key"))
            .map(|m| m.as_str().trim().to_lowercase())
    }
    pub fn compatible_correction(&self, old: &str, new: &str) -> bool {
        let grams = |t: &str| {
            t.chars()
                .collect::<Vec<_>>()
                .windows(2)
                .map(|w| w.iter().collect::<String>())
                .collect::<std::collections::BTreeSet<_>>()
        };
        grams(old).intersection(&grams(new)).count() >= 2
    }
    pub fn unaffected_clauses(&self, old: &str, new: &str) -> Vec<String> {
        if !self.same_subject_field(old, new) {
            return Vec::new();
        }
        let fields = self
            .conflict_fields
            .iter()
            .filter(|f| new.contains(f.as_str()))
            .collect::<Vec<_>>();
        old.split(['，', ',', '。', '；', ';', '\n'])
            .map(str::trim)
            .filter(|s| {
                !s.is_empty() && !fields.iter().any(|f| s.contains(f.as_str())) && self.note_fact(s)
            })
            .map(str::to_owned)
            .collect()
    }
    pub fn same_subject_field(&self, old: &str, new: &str) -> bool {
        let fields = |text: &str| {
            self.conflict_fields
                .iter()
                .filter(|f| text.contains(f.as_str()))
                .collect::<Vec<_>>()
        };
        let a = fields(old);
        let b = fields(new);
        if a.len() != 1 || b.len() != 1 || a != b {
            return false;
        }
        if self
            .fact_key(old)
            .zip(self.fact_key(new))
            .is_some_and(|(a, b)| a == b)
        {
            return true;
        }
        // Distinct field phrasing requires an exact >=4-character topic anchor
        // outside the field name (e.g. a named place), not just "budget" overlap.
        let cleaned = old.replace(a[0].as_str(), "|");
        let chars = cleaned.chars().collect::<Vec<_>>();
        chars
            .windows(4)
            .filter(|w| w.iter().all(|c| c.is_alphanumeric()))
            .any(|w| new.contains(&w.iter().collect::<String>()))
    }
    /// A scalar field update cannot erase other clauses in the same memory row.
    pub fn whole_field_replaced(&self, old: &str, new: &str) -> bool {
        let Some(key) = self.fact_key(new) else {
            return false;
        };
        old.split(['，', ',', '。', '；', ';', '\n'])
            .map(str::trim)
            .filter(|c| !c.is_empty())
            .all(|clause| {
                new.contains(clause) || self.fact_key(clause).as_deref() == Some(key.as_str())
            })
    }
    pub fn has_uncovered_clause(&self, old: &str, new: &str) -> bool {
        let clauses = old
            .split(['，', ',', '。', '；', ';', '\n'])
            .map(str::trim)
            .filter(|c| !c.is_empty())
            .collect::<Vec<_>>();
        // A compound row cannot be deleted just because its first field changed.
        // Preserve additional independent constraints unless retained verbatim.
        clauses.iter().skip(1).any(|clause| !new.contains(clause))
            || clauses.iter().any(|clause| {
                self.conflict_fields
                    .iter()
                    .any(|field| clause.contains(field.as_str()) && !new.contains(field.as_str()))
            })
    }
    /// Same field is a single current value; preserve previous sources cold for audit/forget propagation.
    pub fn reconcile(&self, snapshot: &mut MemorySnapshot) {
        let mut latest: BTreeMap<String, usize> = BTreeMap::new();
        let mut order = (0..snapshot.entries.len()).collect::<Vec<_>>();
        order.sort_by_key(|&i| {
            (
                snapshot.entries[i].created_at_ms,
                snapshot.entries[i].updated_at_ms,
                i,
            )
        });
        for i in order {
            let entry = &snapshot.entries[i];
            if entry.superseded_by.is_some()
                || !entry.user_asserted
                || entry.tier == MemoryTier::Profile
            {
                continue;
            }
            let Some(key) = self.fact_key(&entry.text) else {
                continue;
            };
            if let Some(old) = latest.insert(key.clone(), i) {
                if !self
                    .whole_field_replaced(&snapshot.entries[old].text, &snapshot.entries[i].text)
                {
                    continue;
                }
                let replacement = snapshot.entries[i].id.clone();
                snapshot.entries[old].tier = MemoryTier::Outdated;
                snapshot.entries[old].superseded_by = Some(replacement);
                snapshot.entries[old]
                    .usage
                    .cold_since_ms
                    .get_or_insert(now_ms());
            }
        }
        for entry in &mut snapshot.entries {
            if entry.tier == MemoryTier::Outdated {
                entry.usage.cold_since_ms.get_or_insert(now_ms());
            }
        }
    }
    /// Only new user facts reach public notes. Tool and assistant results remain in raw dialogue.
    pub fn note_turn(&self, turn: &Turn, previous: &str) -> Turn {
        let mut filtered = turn.clone();
        filtered.messages.retain_mut(|m| {
            if m.input.role != Role::User {
                return false;
            }
            let factual = m
                .input
                .content
                .split_inclusive(['，', ',', '。', '！', '!', '；', ';', '\n'])
                .filter(|part| !self.no_information(part.trim_matches(['，', ',', ' '])))
                .collect::<String>();
            let clauses = factual
                .split_inclusive(['。', '！', '!', '；', ';', '\n'])
                .filter(|s| {
                    self.note_fact(s)
                        && !previous
                            .contains(s.trim_matches(['。', '！', '!', '；', ';', '\n', ' ']))
                })
                .collect::<Vec<_>>();
            m.input.content = clauses.join("");
            !m.input.content.trim().is_empty()
        });
        filtered
    }
}
