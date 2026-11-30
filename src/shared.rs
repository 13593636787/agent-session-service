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

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublicProposal {
    pub category: String,
    pub operation: Operation,
    pub value: Value,
    pub evidence: String,
    #[serde(default)]
    pub replaces: Vec<String>,
}
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Operation {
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
            && matching
                .iter()
                .any(|m| !self.deny.is_match(m) && !self.temporary.is_match(m))
            && self
                .domains
                .get(&proposal.category)
                .is_none_or(|domain| domain.is_match(evidence))
            && (proposal.operation == Operation::Delete
                || proposal.category != "locale_preference"
                || proposal.value["locale"].as_str().is_some_and(|locale| {
                    self.locales
                        .get(locale)
                        .is_some_and(|rule| rule.is_match(evidence))
                }))
            && (if proposal.operation == Operation::Delete {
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
                    !self.deny.is_match(message)
                        && !self.temporary.is_match(message)
                        && self
                            .eligible
                            .get(*category)
                            .is_some_and(|rule| rule.is_match(message))
                        && self
                            .domains
                            .get(*category)
                            .is_none_or(|domain| domain.is_match(message))
                        && (*category != "locale_preference"
                            || self.locales.values().any(|rule| rule.is_match(message)))
                })
            })
            .collect()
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
        messages
            .iter()
            .any(|message| message.contains(evidence) && self.forget.is_match(message))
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

    /// Sparse media proposals are deltas: omitted lists mean no change, not
    /// deletion. Persisted categories still require all four canonical keys.
    pub fn canonicalize_proposal(&self, proposal: &mut PublicProposal) -> Result<()> {
        if [
            "device_aliases",
            "clarification_defaults",
            "reply_preferences",
        ]
        .contains(&proposal.category.as_str())
            && proposal.value.is_object()
        {
            proposal.value = Value::Array(vec![proposal.value.take()]);
        }
        if proposal.category == "media_preferences" {
            let object = proposal.value.as_object_mut().ok_or(Error::ModelOutput)?;
            if object.is_empty() || object.keys().any(|k| !MEDIA_KEYS.contains(&k.as_str())) {
                return Err(Error::ModelOutput);
            }
            for key in MEDIA_KEYS {
                object.entry(key).or_insert_with(|| json!([]));
            }
        }
        if proposal.category == "volume_preference" {
            if let Some(value) = proposal.value.get_mut("defaultVolumeCap") {
                if let Some(number) = value.as_u64().filter(|n| *n <= 100) {
                    *value = Value::String(number.to_string());
                }
            }
        }
        validate_category(&proposal.category, &proposal.value)
    }

    /// Bind polarity and deletion scope to the actual assertion, rather than
    /// accepting an entity merely because its name occurs somewhere in a turn.
    pub fn consistent_assertion(&self, proposal: &PublicProposal, messages: &[&str]) -> bool {
        if proposal.operation == Operation::Delete {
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
        match proposal.category.as_str() {
            "media_preferences" => MEDIA_KEYS.iter().all(|key| {
                proposal.value[*key].as_array().is_some_and(|items| {
                    items.iter().all(|item| {
                        item.as_str().and_then(last_clause).is_some_and(|clause| {
                            self.media_negative.is_match(clause) == key.ends_with("dislike")
                        })
                    })
                })
            }),
            "locale_preference" => proposal.value["locale"]
                .as_str()
                .and_then(|locale| self.locales.get(locale))
                .is_some_and(|locale| {
                    clauses
                        .iter()
                        .rev()
                        .find(|clause| locale.is_match(clause))
                        .is_some_and(|clause| !self.negation.is_match(clause))
                }),
            "device_aliases" => proposal.value.as_array().is_some_and(|items| {
                items.iter().all(|item| {
                    item["map"]
                        .as_str()
                        .and_then(last_clause)
                        .is_some_and(|clause| !self.negation.is_match(clause))
                })
            }),
            "volume_preference" => proposal.value["defaultVolumeCap"]
                .as_str()
                .and_then(last_clause)
                .is_some_and(|clause| !self.negation.is_match(clause)),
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
    // Null is an explicit category tombstone, not a model-authored free-form field.
    if value.is_null() {
        return Ok(());
    }
    if value.to_string().len() > 16384 {
        return Err(Error::Capacity);
    }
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
        "media_preferences" => {
            object_keys(value, &MEDIA_KEYS)
                && MEDIA_KEYS.iter().all(|key| {
                    value[*key]
                        .as_array()
                        .is_some_and(|a| a.len() <= 64 && a.iter().all(|v| valid_text(v, 256)))
                })
                && [
                    ("music_like", "music_dislike"),
                    ("video_like", "video_dislike"),
                ]
                .iter()
                .all(|(yes, no)| {
                    let liked = value[*yes].as_array();
                    let disliked = value[*no].as_array();
                    match (liked, disliked) {
                        (Some(a), Some(b)) => {
                            !a.iter().any(|v| b.iter().any(|other| same_value(v, other)))
                        }
                        _ => false,
                    }
                })
        }
        "volume_preference" => {
            object_keys(value, &["defaultVolumeCap"])
                && value["defaultVolumeCap"].as_str().is_some_and(|s| {
                    s.parse::<u8>()
                        .is_ok_and(|v| v <= 100 && v.to_string() == s)
                })
        }
        "locale_preference" => {
            object_keys(value, &["locale"])
                && value["locale"]
                    .as_str()
                    .is_some_and(|s| ["zh-Hans", "en", "de"].contains(&s))
        }
        _ => false,
    };
    if valid {
        Ok(())
    } else {
        Err(Error::Invalid("memory_schema_invalid"))
    }
}
pub fn empty_category(category: &str) -> Value {
    match category {
        "device_aliases" | "clarification_defaults" | "reply_preferences" => json!([]),
        "media_preferences" => {
            json!({"music_like":[],"music_dislike":[],"video_like":[],"video_dislike":[]})
        }
        _ => Value::Null,
    }
}
// Values identifying real entities must occur in the user's evidence. Locale is
// a closed normalized enum; reply prose is retained exactly to avoid paraphrase drift.
fn grounded(proposal: &PublicProposal) -> bool {
    let value = &proposal.value;
    let has = |v: &Value| {
        v.as_str()
            .is_some_and(|s| proposal.evidence.to_lowercase().contains(&s.to_lowercase()))
    };
    if proposal.operation == Operation::Delete {
        return match proposal.category.as_str() {
            "device_aliases" => value
                .as_array()
                .is_some_and(|a| a.iter().all(|v| has(&v["alias"]))),
            "clarification_defaults" => value
                .as_array()
                .is_some_and(|a| a.iter().all(|v| has(&v["command"]))),
            "media_preferences" => MEDIA_KEYS
                .iter()
                .all(|key| value[*key].as_array().is_some_and(|a| a.iter().all(has))),
            "volume_preference" | "locale_preference" => true,
            "reply_preferences" => value
                .as_array()
                .is_some_and(|a| a.iter().all(|v| has(&v["text"]))),
            _ => false,
        };
    }
    match proposal.category.as_str() {
        "device_aliases" => value
            .as_array()
            .is_some_and(|a| a.iter().all(|v| has(&v["alias"]) && has(&v["map"]))),
        "clarification_defaults" => value
            .as_array()
            .is_some_and(|a| a.iter().all(|v| has(&v["command"]) && has(&v["clarify"]))),
        "media_preferences" => MEDIA_KEYS
            .iter()
            .all(|key| value[*key].as_array().is_some_and(|a| a.iter().all(has))),
        "volume_preference" => value["defaultVolumeCap"].as_str().is_some_and(|expected| {
            proposal
                .evidence
                .split(|c: char| !c.is_ascii_digit())
                .any(|number| number == expected)
        }),
        "reply_preferences" => value
            .as_array()
            .is_some_and(|a| a.iter().all(|v| has(&v["text"]))),
        "locale_preference" => true,
        _ => false,
    }
}
pub fn merge_proposal(
    previous: Option<&SharedCategory>,
    proposal: &PublicProposal,
) -> Result<Value> {
    validate_category(&proposal.category, &proposal.value)?;
    if proposal.value.is_null() || !grounded(proposal) {
        return Err(Error::Invalid("memory_evidence_mismatch"));
    }
    if proposal.replaces.len() > 64
        || (!proposal.replaces.is_empty() && proposal.category != "reply_preferences")
    {
        return Err(Error::ModelOutput);
    }
    let mut result = previous
        .map(|v| v.value.clone())
        .unwrap_or_else(|| empty_category(&proposal.category));
    let deleting = proposal.operation == Operation::Delete;
    match proposal.category.as_str() {
        "device_aliases" | "clarification_defaults" | "reply_preferences" => {
            let key = match proposal.category.as_str() {
                "device_aliases" => "alias",
                "clarification_defaults" => "command",
                _ => "text",
            };
            let additions = proposal.value.as_array().ok_or(Error::ModelOutput)?;
            if result.is_null() {
                result = json!([]);
            }
            let items = result.as_array_mut().ok_or(Error::ModelOutput)?;
            for replaced in &proposal.replaces {
                if !items.iter().any(|i| i["text"].as_str() == Some(replaced)) {
                    return Err(Error::ModelOutput);
                }
            }
            items.retain(|i| {
                !proposal
                    .replaces
                    .iter()
                    .any(|r| i["text"].as_str() == Some(r))
            });
            for v in additions {
                items.retain(|old| !same_value(&old[key], &v[key]));
                if !deleting {
                    items.push(v.clone());
                }
            }
        }
        "media_preferences" => {
            if result.is_null() {
                result = empty_category("media_preferences");
            }
            for (key, opposite) in [
                ("music_like", "music_dislike"),
                ("music_dislike", "music_like"),
                ("video_like", "video_dislike"),
                ("video_dislike", "video_like"),
            ] {
                for v in proposal.value[key].as_array().ok_or(Error::ModelOutput)? {
                    if !deleting {
                        result[opposite]
                            .as_array_mut()
                            .ok_or(Error::ModelOutput)?
                            .retain(|old| !same_value(old, v));
                    }
                    let items = result[key].as_array_mut().ok_or(Error::ModelOutput)?;
                    items.retain(|old| !same_value(old, v));
                    if !deleting {
                        items.push(v.clone());
                    }
                }
            }
        }
        _ => {
            result = if deleting {
                Value::Null
            } else {
                proposal.value.clone()
            };
        }
    }
    validate_category(&proposal.category, &result)?;
    Ok(result)
}
