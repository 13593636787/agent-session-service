use crate::error::{Error, Result};
use regex::Regex;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::sync::LazyLock;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rules {
    noise: String,
}

#[derive(Deserialize)]
struct PackFile {
    #[serde(default)]
    private: BTreeMap<String, String>,
}

struct PrivateRulePack {
    noise: Option<Regex>,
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

impl PrivatePolicy {
    pub fn parse(text: &str) -> Result<Self> {
        let r: Rules =
            toml::from_str(text).map_err(|_| Error::Invalid("private_policy_invalid"))?;
        Ok(Self {
            packs: vec![PrivateRulePack {
                noise: Some(compile_private_regex(&r.noise)?),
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
            let noise = match file.private.remove("noise") {
                Some(v) => Some(compile_private_regex(&v)?),
                None => None,
            };
            if !file.private.is_empty() {
                return Err(Error::Invalid("private_policy_invalid"));
            }
            packs.push(PrivateRulePack { noise });
        }
        Ok(Self { packs })
    }

    fn matches_noise(&self, text: &str) -> bool {
        self.packs
            .iter()
            .any(|p| p.noise.as_ref().is_some_and(|r| r.is_match(text)))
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
        self.noise_only(text)
    }
}
