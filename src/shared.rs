//! Fixed public-memory schema and deterministic evidence/merge admission.
use crate::{
    contract::SharedCategory,
    error::{Error, Result},
};
use regex::Regex;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

pub const CATEGORIES: [&str; 6] = [
    "device_aliases",
    "clarification_defaults",
    "media_preferences",
    "volume_preference",
    "locale_preference",
    "reply_preferences",
];

/// Recover an exact original span after punctuation or CJK/ASCII typography
/// changes. Token boundaries, digits, polarity and word order never change.
pub fn restore_evidence(candidate: &str, messages: &[&str]) -> Result<String> {
    if candidate.trim().is_empty() || candidate.len() > 16384 {
        return Err(Error::ModelOutput);
    }
    if messages.iter().any(|message| message.contains(candidate)) {
        return Ok(candidate.into());
    }
    // Models often punctuate a complete unpunctuated utterance. Recover only
    // that whole original message: never strip a question mark, accept a
    // changed fact, or turn a sentence fragment into an asserted statement.
    if let Some(unpunctuated) = candidate
        .strip_suffix('。')
        .or_else(|| candidate.strip_suffix('.'))
    {
        if !unpunctuated.trim().is_empty() {
            let (plain, _) = evidence_typography(unpunctuated);
            if let Some(message) = messages.iter().find(|message| {
                !message.ends_with(['。', '.', '？', '?', '！', '!'])
                    && evidence_typography(message).0 == plain
            }) {
                return Ok((*message).to_owned());
            }
        }
    }
    let (folded, _) = evidence_typography(candidate);
    for message in messages {
        let (source, spans) = evidence_typography(message);
        if let Some(start) = source.find(&folded) {
            let first = source[..start].chars().count();
            let count = folded.chars().count();
            if let (Some(&(begin, _)), Some(&(_, end))) =
                (spans.get(first), spans.get(first + count.saturating_sub(1)))
            {
                let original = &message[begin..end];
                if original.len() <= 16384 {
                    return Ok(original.to_owned());
                }
            }
        }
    }
    Err(Error::ModelOutput)
}

fn evidence_typography(text: &str) -> (String, Vec<(usize, usize)>) {
    let han = |c: char| matches!(c, '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}' | '\u{20000}'..='\u{2fa1f}');
    let chars = text.char_indices().collect::<Vec<_>>();
    let mut folded = String::with_capacity(text.len());
    let mut spans = Vec::with_capacity(chars.len());
    let mut index = 0;
    while index < chars.len() {
        let (start, ch) = chars[index];
        if ch == ' ' {
            let mut next = index + 1;
            while next < chars.len() && chars[next].1 == ' ' {
                next += 1;
            }
            let left = index.checked_sub(1).map(|i| chars[i].1);
            let right = chars.get(next).map(|(_, c)| *c);
            // Only a script boundary has optional typesetting spaces. Do not
            // join ASCII words/digits, Han words, tabs or separate lines.
            if left.zip(right).is_some_and(|(a, b)| {
                han(a) && b.is_ascii_alphanumeric() || a.is_ascii_alphanumeric() && han(b)
            }) {
                index = next;
                continue;
            }
        }
        folded.push(match ch {
            '。' => '.',
            '，' => ',',
            '；' => ';',
            '：' => ':',
            '！' => '!',
            '？' => '?',
            other => other,
        });
        spans.push((start, start + ch.len_utf8()));
        index += 1;
    }
    (folded, spans)
}
const MEDIA_KEYS: [&str; 4] = ["music_like", "music_dislike", "video_like", "video_dislike"];

#[derive(Clone, Debug, Default, Deserialize)]
pub struct PublicProposal {
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub operation: Operation,
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub value: Value,
    #[serde(default)]
    pub evidence: String,
}
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Hash, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Operation {
    #[default]
    Insert,
    Update,
    /// Read-compatibility for clients and reviews written before insert/update were split.
    Upsert,
    Delete,
}

pub struct Policy {
    deny: Regex,
    negated_hypothesis: Regex,
    temporary: Regex,
    forget: Regex,
    negated_forget: Regex,
    correction: Regex,
    public_forget_subject: Regex,
    credentials: Regex,
    eligible: BTreeMap<String, Regex>,
    domains: BTreeMap<String, Regex>,
    locales: BTreeMap<String, Regex>,
    clauses: Regex,
    private_boundaries: Regex,
    negation: Regex,
    media_negative: Regex,
    deletion_subjects: BTreeMap<String, Regex>,
}
impl Policy {
    pub fn parse(text: &str) -> Result<Self> {
        let mut values: BTreeMap<String, String> =
            toml::from_str(text).map_err(|_| Error::Invalid("memory_policy_invalid"))?;
        let mut take = |name: &str| -> Result<Regex> {
            let value = values
                .remove(name)
                .ok_or(Error::Invalid("memory_policy_missing_field"))?;
            if value.is_empty() || value.len() > 4096 {
                return Err(Error::Invalid("memory_policy_invalid"));
            }
            Regex::new(&value).map_err(|_| Error::Invalid("memory_policy_regex"))
        };
        let deny = take("disallowed_context")?;
        let negated_hypothesis = take("negated_hypothesis")?;
        let temporary = take("temporary_context")?;
        let forget = take("forget_intent")?;
        let negated_forget = take("negated_forget_intent")?;
        let correction = take("correction_intent")?;
        let public_forget_subject = take("public_forget_subject")?;
        let credentials = take("credential_terms")?;
        let clauses = take("clause_boundaries")?;
        let private_boundaries = take("private_fact_boundaries")?;
        let negation = take("negated_relation")?;
        let media_negative = take("negative_preference")?;
        let mut deletion_subjects = BTreeMap::new();
        for (category, field) in [
            ("device_aliases", "device_alias_delete_subject"),
            ("clarification_defaults", "clarification_delete_subject"),
            ("media_preferences", "media_delete_subject"),
            ("volume_preference", "volume_delete_subject"),
            ("locale_preference", "locale_delete_subject"),
            ("reply_preferences", "reply_delete_subject"),
        ] {
            deletion_subjects.insert(category.into(), take(field)?);
        }
        let mut eligible = BTreeMap::new();
        for name in CATEGORIES {
            eligible.insert(name.to_owned(), take(name)?);
        }
        let mut domains = BTreeMap::new();
        for (category, field) in [
            ("clarification_defaults", "clarification_domain"),
            ("media_preferences", "media_domain"),
            ("volume_preference", "volume_domain"),
            ("locale_preference", "locale_domain"),
            ("reply_preferences", "reply_domain"),
        ] {
            domains.insert(category.into(), take(field)?);
        }
        let mut locales = BTreeMap::new();
        for (locale, field) in [
            ("zh-Hans", "locale_zh"),
            ("en", "locale_en"),
            ("de", "locale_de"),
        ] {
            locales.insert(locale.into(), take(field)?);
        }
        if !values.is_empty() {
            return Err(Error::Invalid("memory_policy_unknown_field"));
        }
        Ok(Self {
            deny,
            negated_hypothesis,
            temporary,
            forget,
            negated_forget,
            correction,
            public_forget_subject,
            credentials,
            eligible,
            domains,
            locales,
            clauses,
            private_boundaries,
            negation,
            media_negative,
            deletion_subjects,
        })
    }
    pub fn defaults() -> Result<Self> {
        Self::parse(include_str!("../config/memory_policy.toml"))
    }
    pub fn admits(&self, proposal: &PublicProposal, user_messages: &[&str]) -> bool {
        let Some(rule) = self.eligible.get(&proposal.category) else {
            return false;
        };
        let evidence = proposal.evidence.trim();
        let matching: Vec<_> = user_messages
            .iter()
            .filter(|m| m.contains(evidence))
            .collect();
        !evidence.is_empty()
            && evidence.len() <= 16384
            && !matching.is_empty()
            && !user_messages
                .iter()
                .any(|message| self.credentials.is_match(message))
            && user_messages.iter().any(|message| {
                if !message.contains(evidence) {
                    return false;
                }
                (!self.deny.is_match(message) && !self.temporary.is_match(message))
                    || self.clauses.split(message).any(|clause| {
                        clause.contains(evidence)
                            && !self.deny.is_match(clause)
                            && !self.temporary.is_match(clause)
                    })
            })
            && self.domains.get(&proposal.category).is_none_or(|domain| {
                domain.is_match(evidence)
                    || (proposal.category == "media_preferences"
                        && self.media_negative.is_match(evidence))
            })
            && (proposal.category != "locale_preference"
                || self.locale_value(evidence, &proposal.value))
            && (if self.forgets(evidence) {
                self.forgets(evidence)
                    && matching
                        .iter()
                        .all(|message| !self.negated_forget.is_match(message))
            } else {
                rule.is_match(evidence)
            })
    }
    pub fn contains_credentials(&self, text: &str) -> bool {
        self.credentials.is_match(text)
    }

    fn locale_value(&self, evidence: &str, value: &Value) -> bool {
        let locale = value
            .as_array()
            .and_then(|items| items.first())
            .and_then(|item| item["locale"].as_str())
            .or_else(|| value["locale"].as_str());
        locale.is_some_and(|locale| {
            self.locales
                .get(locale)
                .is_some_and(|rule| rule.is_match(evidence))
        }) || self.forgets(evidence)
    }
    /// Pre-classification hints reuse the admission catalog, never grant writes.
    /// Actual proposals still require exact evidence, schema and value checks.
    pub fn eligible_upserts(&self, messages: &[&str]) -> Vec<&'static str> {
        if messages
            .iter()
            .any(|message| self.credentials.is_match(message))
        {
            return vec![];
        }
        CATEGORIES
            .into_iter()
            .filter(|category| {
                messages.iter().any(|message| {
                    let mut start = 0;
                    for boundary in self.clauses.find_iter(message) {
                        // Keep the boundary in the clause. Question marks and
                        // sentence-final particles are disallowed context;
                        // splitting without them would turn questions into
                        // apparent setting statements.
                        let clause = &message[start..boundary.end()];
                        if self.eligible_clause(clause, category) {
                            return true;
                        }
                        start = boundary.end();
                    }
                    self.eligible_clause(&message[start..], category)
                })
            })
            .collect()
    }

    fn eligible_clause(&self, clause: &str, category: &str) -> bool {
        if self.deny.is_match(clause) || self.temporary.is_match(clause) {
            return false;
        }
        let deletion = self.forgets(clause)
            && self
                .deletion_subjects
                .get(category)
                .is_some_and(|subject| subject.is_match(clause));
        let media_negative =
            category == "media_preferences" && self.media_negative.is_match(clause);
        let bypass = deletion || media_negative;
        let regular = self
            .eligible
            .get(category)
            .is_some_and(|rule| rule.is_match(clause))
            && self
                .domains
                .get(category)
                .is_none_or(|domain| domain.is_match(clause));
        (bypass || regular)
            && (category != "locale_preference"
                || deletion
                || self.locales.values().any(|rule| rule.is_match(clause)))
    }
    pub fn private_evidence(&self, evidence: &str, messages: &[&str]) -> bool {
        !evidence.trim().is_empty()
            && evidence.len() <= 16384
            && !messages
                .iter()
                .any(|message| self.credentials.is_match(message))
            && messages.iter().any(|m| {
                m.contains(evidence)
                    && !self
                        .deny
                        .is_match(&self.negated_hypothesis.replace_all(m, ""))
                    && !self.temporary.is_match(m)
            })
    }
    pub fn blocked_context(&self, evidence: &str, messages: &[&str]) -> bool {
        messages
            .iter()
            .any(|message| self.credentials.is_match(message))
            || messages
                .iter()
                .filter(|m| m.contains(evidence))
                .all(|m| self.deny.is_match(m) || self.temporary.is_match(m))
    }
    pub fn forgets(&self, evidence: &str) -> bool {
        self.forget.is_match(evidence) && !self.negated_forget.is_match(evidence)
    }
    pub fn private_forget_request<'a>(
        &self,
        messages: &[&'a str],
        shared: &[SharedCategory],
    ) -> Option<&'a str> {
        if messages.len() != 1 {
            return None;
        }
        let message = messages[0];
        (self.forget_is_asserted(message, messages)
            && self.private_evidence(message, messages)
            && !self.public_forget_subject.is_match(message)
            && !shared
                .iter()
                .any(|category| mentions_value(&message.to_lowercase(), &category.value)))
        .then_some(message)
    }
    pub fn explicitly_corrects(&self, evidence: &str, messages: &[&str]) -> bool {
        messages
            .iter()
            .flat_map(|message| message.split(['。', '！', '？', '!', '?', ';', '；', '\n', '.']))
            .any(|sentence| {
                sentence.contains(
                    evidence.trim_end_matches(['。', '！', '？', '!', '?', ';', '；', '\n', '.']),
                ) && self.correction.is_match(sentence)
            })
    }
    pub fn from_forget_request(&self, evidence: &str, messages: &[&str]) -> bool {
        messages.iter().any(|message| message.contains(evidence)) && self.forgets(evidence)
    }
    pub fn forget_is_asserted(&self, evidence: &str, messages: &[&str]) -> bool {
        self.forgets(evidence)
            && messages
                .iter()
                .filter(|message| message.contains(evidence))
                .all(|message| !self.negated_forget.is_match(message))
    }
    pub fn private_text(&self, evidence: &str, messages: &[&str]) -> Result<String> {
        let source = messages
            .iter()
            .find(|message| message.contains(evidence))
            .ok_or(Error::ModelOutput)?;
        let start = source.find(evidence).ok_or(Error::ModelOutput)?;
        let evidence =
            evidence.trim_end_matches(['。', '.', '！', '!', '？', '?', ';', '；', '\n']);
        let end = start + evidence.len();
        let boundaries = &self.private_boundaries;
        let lower = boundaries
            .find_iter(source)
            .filter(|b| b.end() <= start)
            .map(|b| b.end())
            .last()
            .unwrap_or(0);
        let upper = boundaries
            .find_iter(source)
            .find(|b| b.start() >= end)
            .map(|b| b.start())
            .unwrap_or(source.len());
        let text = source[lower..upper].trim();
        if text.is_empty() || text.len() > 2048 {
            return Err(Error::ModelOutput);
        }
        Ok(text.to_owned())
    }

    /// Normalize a model proposal to the six category snapshot contract.
    pub fn canonicalize_proposal(&self, proposal: &mut PublicProposal) -> Result<()> {
        if proposal.operation == Operation::Delete {
            proposal.value = json!({});
            return Ok(());
        }
        if proposal.value.is_array() {
            // Drain legacy snapshot producers while the new item contract is
            // rolled out. New prompts always emit an object.
            return canonicalize_category_value(&mut proposal.category, &mut proposal.value);
        }
        canonicalize_item_value(&mut proposal.category, &mut proposal.value)
    }

    /// Bind polarity and deletion scope to the actual assertion, rather than
    /// accepting an entity merely because its name occurs somewhere in a turn.
    pub fn consistent_assertion(
        &self,
        proposal: &PublicProposal,
        messages: &[&str],
        previous: Option<&Value>,
    ) -> bool {
        if proposal.value.is_object() && proposal.operation != Operation::Delete {
            let mut compatibility = proposal.clone();
            compatibility.value = Value::Array(vec![proposal.value.clone()]);
            return self.consistent_assertion(&compatibility, messages, previous);
        }
        if self.forgets(&proposal.evidence) {
            return self
                .deletion_subjects
                .get(&proposal.category)
                .is_none_or(|rule| rule.is_match(&proposal.evidence));
        }
        let clauses = messages
            .iter()
            .filter(|message| message.contains(&proposal.evidence))
            .flat_map(|message| self.clauses.split(message))
            .collect::<Vec<_>>();
        let last_clause = |value: &str| {
            clauses
                .iter()
                .rev()
                .copied()
                .find(|clause| clause.to_lowercase().contains(&value.to_lowercase()))
        };
        let previous_item = |key: &str, value: &Value| {
            previous
                .map(value_items)
                .and_then(|items| items.first().copied())
                .and_then(|item| item[key].as_array())
                .is_some_and(|items| items.iter().any(|old| same_value(old, value)))
        };
        match proposal.category.as_str() {
            "media_preferences" => proposal
                .value
                .as_array()
                .and_then(|items| items.first())
                .is_none_or(|item| {
                    MEDIA_KEYS.iter().all(|key| {
                        item[*key].as_array().is_some_and(|items| {
                            items.iter().all(|value| {
                                previous_item(key, value)
                                    || value.as_str().and_then(last_clause).is_some_and(|clause| {
                                        self.media_negative.is_match(clause)
                                            == key.ends_with("dislike")
                                    })
                            })
                        })
                    })
                }),
            "locale_preference" => {
                let current = proposal.value.as_array().and_then(|items| items.first());
                if current.is_none_or(|item| {
                    previous
                        .map(value_items)
                        .and_then(|items| items.first().copied())
                        .is_some_and(|old| old == item)
                }) {
                    true
                } else {
                    current
                        .and_then(|item| item["locale"].as_str())
                        .and_then(|locale| self.locales.get(locale))
                        .is_some_and(|locale| {
                            clauses
                                .iter()
                                .rev()
                                .find(|clause| locale.is_match(clause))
                                .is_some_and(|clause| !self.negation.is_match(clause))
                        })
                }
            }
            "device_aliases" => proposal.value.as_array().is_some_and(|items| {
                items.iter().all(|item| {
                    (previous.map(value_items).is_some_and(|old| {
                        old.iter()
                            .any(|candidate| item_equal("device_aliases", candidate, item))
                    })) || item["map"]
                        .as_str()
                        .and_then(last_clause)
                        .is_some_and(|clause| !self.negation.is_match(clause))
                })
            }),
            "volume_preference" => {
                let current = proposal.value.as_array().and_then(|items| items.first());
                if current.is_none_or(|item| {
                    previous
                        .map(value_items)
                        .and_then(|items| items.first().copied())
                        .is_some_and(|old| old == item)
                }) {
                    true
                } else {
                    current
                        .and_then(|item| item["defaultVolumeCap"].as_str())
                        .and_then(last_clause)
                        .is_some_and(|clause| {
                            let semantic_clause = clause
                                .replace("不要超过", "")
                                .replace("不能超过", "")
                                .replace("不应超过", "")
                                .replace("不超过", "")
                                .replace("do not exceed", "")
                                .replace("must not exceed", "")
                                .replace("not exceed", "")
                                .replace("nicht über", "");
                            !self.negation.is_match(&semantic_clause)
                        })
                }
            }
            "reply_preferences" => true,
            _ => true,
        }
    }
}

// A private-only recovery must not claim success for a request that names an
// existing public fact, even when the user omitted its category (e.g. alias).
fn mentions_value(message: &str, value: &Value) -> bool {
    match value {
        Value::String(text) => {
            !text.trim().is_empty() && message.contains(&text.trim().to_lowercase())
        }
        Value::Array(values) => values.iter().any(|value| mentions_value(message, value)),
        Value::Object(values) => values.values().any(|value| mentions_value(message, value)),
        _ => false,
    }
}
fn object_keys(value: &Value, keys: &[&str]) -> bool {
    value
        .as_object()
        .is_some_and(|v| v.len() == keys.len() && keys.iter().all(|k| v.contains_key(*k)))
}
fn valid_text(value: &Value, limit: usize) -> bool {
    value
        .as_str()
        .is_some_and(|s| !s.trim().is_empty() && s.len() <= limit && !s.contains('\0'))
}
fn normalized(value: &Value) -> String {
    value.as_str().unwrap_or_default().trim().to_lowercase()
}
fn same_value(left: &Value, right: &Value) -> bool {
    normalized(left) == normalized(right)
}
pub fn validate_category(category: &str, value: &Value) -> Result<()> {
    if !CATEGORIES.contains(&category) {
        return Err(Error::Invalid("unknown_memory_category"));
    }
    if value.to_string().len() > 16384 {
        return Err(Error::Capacity);
    }
    let value_owned = if value.is_object() {
        Value::Array(vec![value.clone()])
    } else {
        value.clone()
    };
    let value = &value_owned;
    let valid = match category {
        "device_aliases" | "clarification_defaults" | "reply_preferences" => {
            let keys: &[&str] = match category {
                "device_aliases" => &["alias", "map"],
                "clarification_defaults" => &["command", "clarify"],
                _ => &["text"],
            };
            let mut seen = BTreeSet::new();
            value.as_array().is_some_and(|items| {
                items.len() <= 64
                    && items.iter().all(|v| {
                        object_keys(v, keys)
                            && keys.iter().all(|k| valid_text(&v[*k], 512))
                            && seen.insert(normalized(&v[keys[0]]))
                    })
            })
        }
        "media_preferences" => value.as_array().is_some_and(|items| {
            items.len() <= 1
                && items.first().is_none_or(|item| {
                    object_keys(item, &MEDIA_KEYS)
                        && MEDIA_KEYS.iter().all(|key| {
                            item[*key].as_array().is_some_and(|a| {
                                a.len() <= 64 && a.iter().all(|v| valid_text(v, 256))
                            })
                        })
                        && [
                            ("music_like", "music_dislike"),
                            ("video_like", "video_dislike"),
                        ]
                        .iter()
                        .all(|(yes, no)| {
                            let liked = item[*yes].as_array();
                            let disliked = item[*no].as_array();
                            match (liked, disliked) {
                                (Some(a), Some(b)) => {
                                    !a.iter().any(|v| b.iter().any(|other| same_value(v, other)))
                                }
                                _ => false,
                            }
                        })
                })
        }),
        "volume_preference" => value.as_array().is_some_and(|items| {
            items.len() <= 1
                && items.first().is_none_or(|item| {
                    object_keys(item, &["defaultVolumeCap"])
                        && item["defaultVolumeCap"].as_str().is_some_and(|s| {
                            s.parse::<u8>()
                                .is_ok_and(|v| v <= 100 && v.to_string() == s)
                        })
                })
        }),
        "locale_preference" => value.as_array().is_some_and(|items| {
            items.len() <= 1
                && items.first().is_none_or(|item| {
                    object_keys(item, &["locale"])
                        && item["locale"]
                            .as_str()
                            .is_some_and(|s| ["zh-Hans", "en", "de"].contains(&s))
                })
        }),
        _ => false,
    };
    if valid {
        Ok(())
    } else {
        Err(Error::Invalid("memory_schema_invalid"))
    }
}
/// Deterministic compatibility normalization at an internal storage boundary.
/// Model output is still required to follow the array-valued prompt contract;
/// this helper only prevents old callers or old fixtures from persisting a
/// second, object-shaped representation.
pub fn canonicalize_category_value(category: &mut String, value: &mut Value) -> Result<()> {
    // Incremental item updates retain an object. Legacy snapshot callers
    // continue to pass arrays and are normalized by this compatibility helper.
    if *category == "media_preferences" {
        let items = value.as_array_mut().ok_or(Error::ModelOutput)?;
        if items.len() > 1 {
            return Err(Error::ModelOutput);
        }
        if let Some(object) = items.first_mut().and_then(Value::as_object_mut) {
            if object.is_empty() || object.keys().any(|k| !MEDIA_KEYS.contains(&k.as_str())) {
                return Err(Error::ModelOutput);
            }
            for key in MEDIA_KEYS {
                object.entry(key).or_insert_with(|| json!([]));
            }
        }
    }
    if *category == "volume_preference" {
        if let Some(value) = value
            .as_array_mut()
            .and_then(|items| items.first_mut())
            .and_then(|item| item.get_mut("defaultVolumeCap"))
        {
            if let Some(number) = value.as_u64().filter(|n| *n <= 100) {
                *value = Value::String(number.to_string());
            }
        }
    }
    validate_category(category, value)
}

/// Normalize one item in the incremental public-memory contract.
pub fn canonicalize_item_value(category: &mut String, value: &mut Value) -> Result<()> {
    if let Some(items) = value.as_array() {
        if items.len() != 1 {
            return Err(Error::Invalid("incremental_value_must_be_object"));
        }
        *value = items[0].clone();
    }
    if !value.is_object() {
        return Err(Error::Invalid("incremental_value_must_be_object"));
    }
    if *category == "media_preferences" {
        let object = value.as_object_mut().ok_or(Error::ModelOutput)?;
        if object.is_empty() || object.keys().any(|k| !MEDIA_KEYS.contains(&k.as_str())) {
            return Err(Error::ModelOutput);
        }
        for key in MEDIA_KEYS {
            let normalized = match object.get(key) {
                None | Some(Value::Null) => Value::Array(Vec::new()),
                Some(Value::String(text)) if text.trim().is_empty() => Value::Array(Vec::new()),
                Some(Value::String(text)) => Value::Array(vec![Value::String(text.clone())]),
                Some(value) if value.is_array() => Value::Array(
                    value
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter(|item| item.as_str().is_none_or(|text| !text.trim().is_empty()))
                        .cloned()
                        .collect(),
                ),
                Some(_) => return Err(Error::ModelOutput),
            };
            object.insert(key.to_owned(), normalized);
        }
    }
    if *category == "volume_preference" {
        if let Some(number) = value
            .get("defaultVolumeCap")
            .and_then(Value::as_u64)
            .filter(|n| *n <= 100)
        {
            value["defaultVolumeCap"] = Value::String(number.to_string());
        }
    }
    validate_category(category, value)
}

pub fn is_empty_delete_value(value: &Value) -> bool {
    value.is_null()
        || value.as_object().is_some_and(|v| v.is_empty())
        || value.as_str().is_some_and(|v| v.trim().is_empty())
}

fn value_items(value: &Value) -> Vec<&Value> {
    match value {
        Value::Array(items) => items.iter().collect(),
        // Existing rows may still contain a pre-migration singleton object.
        // New proposals are strict arrays, but reading the old row here keeps
        // an update from accidentally treating it as an empty snapshot.
        Value::Object(_) => vec![value],
        _ => Vec::new(),
    }
}
fn singleton_item(value: &Value) -> Option<&Value> {
    value_items(value).into_iter().next()
}
fn item_equal(category: &str, left: &Value, right: &Value) -> bool {
    match category {
        "device_aliases" => {
            same_value(&left["alias"], &right["alias"]) && same_value(&left["map"], &right["map"])
        }
        "clarification_defaults" => {
            same_value(&left["command"], &right["command"])
                && same_value(&left["clarify"], &right["clarify"])
        }
        "reply_preferences" => same_value(&left["text"], &right["text"]),
        _ => left == right,
    }
}
fn item_key<'a>(category: &str, item: &'a Value) -> Option<&'a str> {
    match category {
        "device_aliases" => item["alias"].as_str(),
        "clarification_defaults" => item["command"].as_str(),
        "reply_preferences" => item["text"].as_str(),
        _ => None,
    }
}
fn has_text(evidence: &str, value: &Value) -> bool {
    value.as_str().is_some_and(|text| {
        !text.is_empty() && evidence.to_lowercase().contains(&text.to_lowercase())
    })
}
fn locale_evidence_grounded(locale: &str, evidence: &str) -> bool {
    match locale {
        "zh-Hans" => {
            evidence.contains("中文") || evidence.contains("汉语") || evidence.contains("中文回复")
        }
        "en" => {
            evidence.contains("英文")
                || evidence.contains("英语")
                || evidence.to_lowercase().contains("english")
        }
        "de" => {
            evidence.contains("德文")
                || evidence.contains("德语")
                || evidence.to_lowercase().contains("german")
        }
        _ => false,
    }
}
fn snapshot_grounded(previous: Option<&SharedCategory>, proposal: &PublicProposal) -> bool {
    let previous = previous.map(|entry| &entry.value);
    match proposal.category.as_str() {
        "device_aliases" | "clarification_defaults" | "reply_preferences" => {
            let old = previous.map(value_items).unwrap_or_default();
            let current = value_items(&proposal.value);
            let additions_grounded = current.iter().all(|item| {
                old.iter()
                    .any(|candidate| item_equal(&proposal.category, candidate, item))
                    || match proposal.category.as_str() {
                        "device_aliases" => {
                            has_text(&proposal.evidence, &item["alias"])
                                && has_text(&proposal.evidence, &item["map"])
                        }
                        "clarification_defaults" => {
                            has_text(&proposal.evidence, &item["command"])
                                && has_text(&proposal.evidence, &item["clarify"])
                        }
                        _ => has_text(&proposal.evidence, &item["text"]),
                    }
            });
            let removed_grounded = current.is_empty()
                || old
                    .iter()
                    .filter(|item| {
                        !current
                            .iter()
                            .any(|candidate| item_equal(&proposal.category, item, candidate))
                    })
                    .all(|item| {
                        item_key(&proposal.category, item).is_some_and(|key| {
                            has_text(&proposal.evidence, &Value::String(key.into()))
                        })
                    });
            additions_grounded && removed_grounded
        }
        "media_preferences" => {
            let current = value_items(&proposal.value).first().copied();
            let old = previous.and_then(singleton_item);
            match (current, old) {
                (None, None) => true,
                (Some(candidate), Some(previous)) if candidate == previous => true,
                (Some(candidate), old) => {
                    let additions_grounded = MEDIA_KEYS.iter().all(|key| {
                        candidate[*key].as_array().is_some_and(|items| {
                            items.iter().all(|item| {
                                old.is_some_and(|previous| {
                                    previous[key].as_array().is_some_and(|values| {
                                        values.iter().any(|v| same_value(v, item))
                                    })
                                }) || has_text(&proposal.evidence, item)
                            })
                        })
                    });
                    let removals_grounded = old.is_none_or(|previous| {
                        MEDIA_KEYS.iter().all(|key| {
                            previous[key].as_array().is_some_and(|items| {
                                items
                                    .iter()
                                    .filter(|item| {
                                        !candidate[*key].as_array().is_some_and(|values| {
                                            values.iter().any(|v| same_value(v, item))
                                        })
                                    })
                                    .all(|item| has_text(&proposal.evidence, item))
                            })
                        })
                    });
                    additions_grounded && removals_grounded
                }
                (None, Some(_)) => true,
            }
        }
        "volume_preference" | "locale_preference" => {
            let current = value_items(&proposal.value).first().copied();
            let old = previous.and_then(singleton_item);
            current.is_none()
                || old.is_some_and(|old| current == Some(old))
                || current.is_some_and(|item| {
                    let key = if proposal.category == "volume_preference" {
                        "defaultVolumeCap"
                    } else {
                        "locale"
                    };
                    item[key].as_str().is_some_and(|value| {
                        if key == "locale" {
                            locale_evidence_grounded(value, &proposal.evidence)
                        } else {
                            has_text(&proposal.evidence, &item[key])
                        }
                    })
                })
        }
        _ => false,
    }
}
pub fn merge_proposal(
    previous: Option<&SharedCategory>,
    proposal: &PublicProposal,
) -> Result<Value> {
    validate_category(&proposal.category, &proposal.value)?;
    if !snapshot_grounded(previous, proposal) {
        return Err(Error::Invalid("memory_evidence_mismatch"));
    }
    Ok(proposal.value.clone())
}
