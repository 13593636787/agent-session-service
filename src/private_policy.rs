//! Bounded noise gates for dialogue notes and retrieval. Memory semantics belong to extract and Dream.
use crate::{
    contract::*,
    error::{Error, Result},
};
use regex::Regex;
use serde::Deserialize;
use std::sync::LazyLock;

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
        Ok(Self {
            noise: regex(&r.noise)?,
            device_command: regex(&r.device_command)?,
            no_recall: regex(&r.no_recall)?,
            context_device_command: regex(&r.context_device_command)?,
            dialogue_reference: regex(&r.dialogue_reference)?,
            durable: regex(&r.durable)?,
            recall_intent: regex(&r.recall_intent)?,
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
                && !self.dialogue_reference.is_match(text)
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
