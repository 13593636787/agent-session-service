use crate::{
    contract::*,
    error::{Error, Result},
};
use regex::Regex;
use serde::Deserialize;
use std::collections::BTreeMap;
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
    #[serde(default)]
    personal_query: String,
    entity: String,
    question: String,
}

#[derive(Deserialize)]
struct PackFile {
    #[serde(default)]
    private: BTreeMap<String, String>,
}

struct PrivateRulePack {
    noise: Option<Regex>,
    device_command: Option<Regex>,
    no_recall: Option<Regex>,
    context_device_command: Option<Regex>,
    dialogue_reference: Option<Regex>,
    durable: Option<Regex>,
    recall_intent: Option<Regex>,
    personal_query: Option<Regex>,
    entity: Option<Regex>,
    question: Option<Regex>,
    credentials: Option<Regex>,
}

pub struct PrivatePolicy {
    packs: Vec<PrivateRulePack>,
}

static RULES: LazyLock<Result<PrivatePolicy>> = LazyLock::new(PrivatePolicy::defaults);

pub fn rules() -> Result<&'static PrivatePolicy> {
    RULES
        .as_ref()
        .map_err(|_| Error::Invalid("private_policy_invalid"))
}

fn compile_private_regex(s: &str) -> Result<Regex> {
    if s.is_empty() || s.len() > 4096 {
        return Err(Error::Invalid("private_policy_regex"));
    }
    Regex::new(s).map_err(|_| Error::Invalid("private_policy_regex"))
}

fn default_credentials_regex() -> Regex {
    Regex::new(
        r"(?i)(密码|口令|私钥|验证码|password|passcode|pin\s*code|api.?key|access.?token|auth.?token|private.?key|secret.?key|verification\s*code|otp\s*code|wifi\s*(?:password|key|passcode)|passwort|wlan.?passwort|kennwort|pin.?code|geheimschl[üu]ssel|best[äa]tigungscode|mot\s+de\s+passe|code\s+de\s+v[ée]rification|code\s*pin|cl[ée]\s*(?:api|secr[èe]te|wifi)|codice\s+di\s+verifica|codice\s*pin|chiave\s*(?:api|segreta|wifi)|contrase[ñn]a|c[óo]digo\s+de\s+verificaci[óo]n|c[óo]digo\s*pin|clave\s*(?:api|secreta|wifi))",
    )
    .expect("static credential regex must compile")
}

impl PrivatePolicy {
    pub fn parse(text: &str) -> Result<Self> {
        let r: Rules =
            toml::from_str(text).map_err(|_| Error::Invalid("private_policy_invalid"))?;
        Ok(Self {
            packs: vec![PrivateRulePack {
                noise: Some(compile_private_regex(&r.noise)?),
                device_command: Some(compile_private_regex(&r.device_command)?),
                no_recall: Some(compile_private_regex(&r.no_recall)?),
                context_device_command: Some(compile_private_regex(&r.context_device_command)?),
                dialogue_reference: Some(compile_private_regex(&r.dialogue_reference)?),
                durable: Some(compile_private_regex(&r.durable)?),
                recall_intent: Some(compile_private_regex(&r.recall_intent)?),
                personal_query: if r.personal_query.is_empty() {
                    None
                } else {
                    Some(compile_private_regex(&r.personal_query)?)
                },
                entity: Some(compile_private_regex(&r.entity)?),
                question: Some(compile_private_regex(&r.question)?),
                credentials: Some(default_credentials_regex()),
            }],
        })
    }

    pub fn defaults() -> Result<Self> {
        let sources = [
            include_str!("../config/policies/common.toml"),
            include_str!("../config/policies/zh.toml"),
            include_str!("../config/policies/en.toml"),
            include_str!("../config/policies/de.toml"),
            include_str!("../config/policies/it.toml"),
            include_str!("../config/policies/fr.toml"),
            include_str!("../config/policies/es.toml"),
        ];
        let mut packs = Vec::with_capacity(sources.len());
        for src in sources {
            let mut file: PackFile =
                toml::from_str(src).map_err(|_| Error::Invalid("private_policy_invalid"))?;
            let mut take_opt = |k: &str| -> Result<Option<Regex>> {
                match file.private.remove(k) {
                    Some(v) => Ok(Some(compile_private_regex(&v)?)),
                    None => Ok(None),
                }
            };
            let pack = PrivateRulePack {
                noise: take_opt("noise")?,
                device_command: take_opt("device_command")?,
                no_recall: take_opt("no_recall")?,
                context_device_command: take_opt("context_device_command")?,
                dialogue_reference: take_opt("dialogue_reference")?,
                durable: take_opt("durable")?,
                recall_intent: take_opt("recall_intent")?,
                personal_query: take_opt("personal_query")?,
                entity: take_opt("entity")?,
                question: take_opt("question")?,
                credentials: take_opt("credential_terms")?,
            };
            if !file.private.is_empty() {
                return Err(Error::Invalid("private_policy_invalid"));
            }
            packs.push(pack);
        }
        Ok(Self { packs })
    }

    fn matches_noise(&self, text: &str) -> bool {
        self.packs
            .iter()
            .any(|p| p.noise.as_ref().is_some_and(|r| r.is_match(text)))
            || crate::rsi::matches_extra_private_noise(text)
    }
    fn matches_device_command(&self, text: &str) -> bool {
        self.packs
            .iter()
            .any(|p| p.device_command.as_ref().is_some_and(|r| r.is_match(text)))
    }
    fn matches_no_recall(&self, text: &str) -> bool {
        self.packs
            .iter()
            .any(|p| p.no_recall.as_ref().is_some_and(|r| r.is_match(text)))
            || crate::rsi::matches_extra_private_no_recall(text)
    }
    fn matches_context_device_command(&self, text: &str) -> bool {
        self.packs.iter().any(|p| {
            p.context_device_command
                .as_ref()
                .is_some_and(|r| r.is_match(text))
        })
    }
    fn matches_dialogue_reference(&self, text: &str) -> bool {
        self.packs.iter().any(|p| {
            p.dialogue_reference
                .as_ref()
                .is_some_and(|r| r.is_match(text))
        })
    }
    fn matches_durable(&self, text: &str) -> bool {
        self.packs
            .iter()
            .any(|p| p.durable.as_ref().is_some_and(|r| r.is_match(text)))
            || crate::rsi::matches_extra_private_durable(text)
    }
    fn matches_recall_intent(&self, text: &str) -> bool {
        self.packs
            .iter()
            .any(|p| p.recall_intent.as_ref().is_some_and(|r| r.is_match(text)))
    }
    fn matches_personal_query(&self, text: &str) -> bool {
        self.packs
            .iter()
            .any(|p| p.personal_query.as_ref().is_some_and(|r| r.is_match(text)))
    }
    fn matches_entity(&self, text: &str) -> bool {
        self.packs
            .iter()
            .any(|p| p.entity.as_ref().is_some_and(|r| r.is_match(text)))
    }
    fn matches_question(&self, text: &str) -> bool {
        self.packs
            .iter()
            .any(|p| p.question.as_ref().is_some_and(|r| r.is_match(text)))
    }
    fn matches_credentials(&self, text: &str) -> bool {
        let candidate = if text.contains("密码锁") {
            std::borrow::Cow::Owned(text.replace("密码锁", "智能锁"))
        } else {
            std::borrow::Cow::Borrowed(text)
        };
        self.packs
            .iter()
            .any(|p| p.credentials.as_ref().is_some_and(|r| r.is_match(&candidate)))
    }

    fn split_private_clauses<'a>(&self, text: &'a str) -> Vec<&'a str> {
        let mut out = Vec::new();
        let mut start = 0;
        let mut iter = text.char_indices().peekable();
        while let Some((idx, ch)) = iter.next() {
            let is_boundary = match ch {
                '。' | '！' | '!' | '；' | ';' | '，' | ',' | '\n' => true,
                '.' => match iter.peek() {
                    None => true,
                    Some(&(_, next_ch)) => !next_ch.is_alphanumeric(),
                },
                _ => false,
            };
            if is_boundary {
                let piece = text[start..idx].trim();
                if !piece.is_empty() {
                    out.push(piece);
                }
                start = idx + ch.len_utf8();
            }
        }
        let tail = text[start..].trim();
        if !tail.is_empty() {
            out.push(tail);
        }
        out
    }

    pub fn noise_only(&self, text: &str) -> bool {
        let parts = self.split_private_clauses(text);
        !parts.is_empty() && parts.iter().all(|s| self.matches_noise(s))
    }
    pub fn no_information(&self, text: &str) -> bool {
        let parts = self.split_private_clauses(text);
        !parts.is_empty()
            && parts.iter().all(|part| {
                self.matches_noise(part)
                    || ((self.matches_device_command(part)
                        || (self.matches_context_device_command(part)
                            && !self.matches_dialogue_reference(part))
                        || crate::rsi::matches_extra_private_no_info(part))
                        && !self.matches_durable(part))
            })
    }
    pub fn skip_context_recall(&self, text: &str) -> bool {
        self.skip_recall(text)
            || (self.matches_context_device_command(text) && !self.matches_dialogue_reference(text))
    }
    pub fn skip_recall(&self, text: &str) -> bool {
        if self.noise_only(text) {
            return true;
        }
        let has_explicit_recall = (self.matches_recall_intent(text)
            && !self.matches_credentials(text))
            || self.matches_dialogue_reference(text);
        if self.no_information(text) {
            return !has_explicit_recall;
        }
        let has_personal_query = (self.matches_personal_query(text)
            || crate::text_norm::has_implicit_pronoun(text, crate::lang::detect_text_lang(text))
            || crate::text_norm::has_alnum_identifier(text))
            && !self.matches_credentials(text);
        self.matches_no_recall(text) && !has_explicit_recall && !has_personal_query
    }
    pub fn admits(&self, text: &str) -> bool {
        !self.matches_question(text)
            && !self.noise_only(text)
            && (!self.matches_device_command(text.trim()) || self.matches_durable(text))
    }
    pub fn note_fact(&self, text: &str) -> bool {
        self.admits(text) && (self.matches_entity(text) || self.matches_durable(text))
    }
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
