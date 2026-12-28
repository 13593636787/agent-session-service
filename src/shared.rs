use crate::{
    contract::SharedCategory,
    error::{Error, Result},
};
use regex::Regex;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

pub const CATEGORIES: [&str; 6] = [
    "device_aliases",
    "clarification_defaults",
    "media_preferences",
    "volume_preference",
    "locale_preference",
    "reply_preferences",
];

pub fn restore_evidence(candidate: &str, messages: &[&str]) -> Result<String> {
    if candidate.trim().is_empty() || candidate.len() > 16384 {
        return Err(Error::ModelOutput);
    }
    if messages.iter().any(|message| message.contains(candidate)) {
        return Ok(candidate.into());
    }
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
        if let Some(original) = slice_by_folded_match(message, &source, &spans, &folded) {
            return Ok(original);
        }
    }
    let (folded_loose, _) = evidence_folded_spans(candidate);
    if !folded_loose.is_empty() {
        for message in messages {
            let (source, spans) = evidence_folded_spans(message);
            if let Some(original) = slice_by_folded_match(message, &source, &spans, &folded_loose) {
                return Ok(original);
            }
        }
    }
    Err(Error::ModelOutput)
}

fn slice_by_folded_match(
    message: &str,
    source: &str,
    spans: &[(usize, usize)],
    needle: &str,
) -> Option<String> {
    if needle.is_empty() {
        return None;
    }
    let start = source.find(needle)?;
    let first = source[..start].chars().count();
    let count = needle.chars().count();
    let &(begin, _) = spans.get(first)?;
    let &(_, end) = spans.get(first + count.saturating_sub(1))?;
    let original = &message[begin..end];
    (original.len() <= 16384).then(|| original.to_owned())
}

fn map_evidence_char(ch: char) -> char {
    match ch {
        '。' => '.',
        '，' => ',',
        '；' => ';',
        '：' => ':',
        '！' => '!',
        '？' => '?',
        '’' | '‘' => '\'',
        '“' | '”' | '«' | '»' | '„' => '"',
        '–' | '—' => '-',
        other => other,
    }
}

fn evidence_typography(text: &str) -> (String, Vec<(usize, usize)>) {
    let han = |c: char| {
        matches!(
            c,
            '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}' | '\u{20000}'..='\u{2fa1f}'
        )
    };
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
            if left.zip(right).is_some_and(|(a, b)| {
                han(a) && b.is_ascii_alphanumeric() || a.is_ascii_alphanumeric() && han(b)
            }) {
                index = next;
                continue;
            }
        }
        folded.push(map_evidence_char(ch));
        spans.push((start, start + ch.len_utf8()));
        index += 1;
    }
    (folded, spans)
}

pub(crate) fn evidence_folded_spans(text: &str) -> (String, Vec<(usize, usize)>) {
    let mut folded = String::with_capacity(text.len());
    let mut spans = Vec::with_capacity(text.len());
    for (start, ch) in text.char_indices() {
        if matches!(ch, '¿' | '¡') {
            continue;
        }
        let end = start + ch.len_utf8();
        let mapped = map_evidence_char(ch);
        let mut buf = [0u8; 4];
        let piece = crate::text_norm::fold_for_search(mapped.encode_utf8(&mut buf));
        for fc in piece.chars() {
            folded.push(fc);
            spans.push((start, end));
        }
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
    Upsert,
    Delete,
}

struct PublicRulePack {
    deny: Option<Regex>,
    negated_hypothesis: Option<Regex>,
    temporary: Option<Regex>,
    forget: Option<Regex>,
    negated_forget: Option<Regex>,
    retraction: Option<Regex>,
    credentials: Option<Regex>,
    eligible: BTreeMap<String, Regex>,
    domains: BTreeMap<String, Regex>,
    locales: BTreeMap<String, Regex>,
    media_negative: Option<Regex>,
    deletion_subjects: BTreeMap<String, Regex>,
}

#[derive(Deserialize)]
struct PackFile {
    #[serde(default)]
    public: BTreeMap<String, String>,
}

fn compile_bounded_regex(value: &str) -> Result<Regex> {
    if value.is_empty() || value.len() > 4096 {
        return Err(Error::Invalid("memory_policy_invalid"));
    }
    Regex::new(value).map_err(|_| Error::Invalid("memory_policy_regex"))
}

fn parse_optional_pack(mut values: BTreeMap<String, String>) -> Result<(PublicRulePack, Option<Regex>)> {
    let mut take_opt = |name: &str| -> Result<Option<Regex>> {
        match values.remove(name) {
            Some(v) => Ok(Some(compile_bounded_regex(&v)?)),
            None => Ok(None),
        }
    };
    let deny = take_opt("disallowed_context")?;
    let negated_hypothesis = take_opt("negated_hypothesis")?;
    let temporary = take_opt("temporary_context")?;
    let forget = take_opt("forget_intent")?;
    let negated_forget = take_opt("negated_forget_intent")?;
    let retraction = take_opt("retraction_intent")?;
    let _ = take_opt("correction_intent")?;
    let _ = take_opt("public_forget_subject")?;
    let credentials = take_opt("credential_terms")?;
    let clauses = take_opt("clause_boundaries")?;
    let _ = take_opt("private_fact_boundaries")?;
    let _ = take_opt("negated_relation")?;
    let media_negative = take_opt("negative_preference")?;

    let mut deletion_subjects = BTreeMap::new();
    for (category, field) in [
        ("device_aliases", "device_alias_delete_subject"),
        ("clarification_defaults", "clarification_delete_subject"),
        ("media_preferences", "media_delete_subject"),
        ("volume_preference", "volume_delete_subject"),
        ("locale_preference", "locale_delete_subject"),
        ("reply_preferences", "reply_delete_subject"),
    ] {
        if let Some(r) = take_opt(field)? {
            deletion_subjects.insert(category.into(), r);
        }
    }
    let mut eligible = BTreeMap::new();
    for name in CATEGORIES {
        if let Some(r) = take_opt(name)? {
            eligible.insert(name.to_owned(), r);
        }
    }
    let mut domains = BTreeMap::new();
    for (category, field) in [
        ("clarification_defaults", "clarification_domain"),
        ("media_preferences", "media_domain"),
        ("volume_preference", "volume_domain"),
        ("locale_preference", "locale_domain"),
        ("reply_preferences", "reply_domain"),
    ] {
        if let Some(r) = take_opt(field)? {
            domains.insert(category.into(), r);
        }
    }
    let mut locales = BTreeMap::new();
    for (locale, field) in [
        ("zh-Hans", "locale_zh"),
        ("en", "locale_en"),
        ("de", "locale_de"),
        ("it", "locale_it"),
        ("fr", "locale_fr"),
        ("es", "locale_es"),
    ] {
        if let Some(r) = take_opt(field)? {
            locales.insert(locale.into(), r);
        }
    }
    if !values.is_empty() {
        return Err(Error::Invalid("memory_policy_unknown_field"));
    }
    Ok((
        PublicRulePack {
            deny,
            negated_hypothesis,
            temporary,
            forget,
            negated_forget,
            retraction,
            credentials,
            eligible,
            domains,
            locales,
            media_negative,
            deletion_subjects,
        },
        clauses,
    ))
}

pub struct Policy {
    packs: Vec<PublicRulePack>,
    clauses: Regex,
}

impl Policy {
    pub fn parse(text: &str) -> Result<Self> {
        let mut values: BTreeMap<String, String> =
            toml::from_str(text).map_err(|_| Error::Invalid("memory_policy_invalid"))?;
        let mut take = |name: &str| -> Result<Regex> {
            let value = values
                .remove(name)
                .ok_or(Error::Invalid("memory_policy_missing_field"))?;
            compile_bounded_regex(&value)
        };
        let deny = take("disallowed_context")?;
        let negated_hypothesis = take("negated_hypothesis")?;
        let temporary = take("temporary_context")?;
        let forget = take("forget_intent")?;
        let negated_forget = take("negated_forget_intent")?;
        let _ = take("correction_intent")?;
        let _ = take("public_forget_subject")?;
        let credentials = take("credential_terms")?;
        let clauses = take("clause_boundaries")?;
        let _ = take("private_fact_boundaries")?;
        let _ = take("negated_relation")?;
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
        for (locale, field, fallback) in [
            (
                "it",
                "locale_it",
                r"(?i)(意文|意大利语|意大利文|\bitalian\b|\bitalienisch\b|\bitaliano\b|\bitalien\b)",
            ),
            (
                "fr",
                "locale_fr",
                r"(?i)(法文|法语|\bfrench\b|\bfranz[öo]sisch\b|\bfranzoesisch\b|\bfrancese\b|\bfran[çc]ais\b|\bfranc[ée]s\b)",
            ),
            (
                "es",
                "locale_es",
                r"(?i)(西文|西班牙语|西班牙文|\bspanish\b|\bspanisch\b|\bspagnolo\b|\bespagnol\b|\bespa[ñn]ol\b)",
            ),
        ] {
            let regex = match values.remove(field) {
                Some(v) => compile_bounded_regex(&v)?,
                None => compile_bounded_regex(fallback)?,
            };
            locales.insert(locale.into(), regex);
        }
        let retraction = match values.remove("retraction_intent") {
            Some(value) => Some(compile_bounded_regex(&value)?),
            None => None,
        };
        if !values.is_empty() {
            return Err(Error::Invalid("memory_policy_unknown_field"));
        }
        Ok(Self {
            packs: vec![PublicRulePack {
                deny: Some(deny),
                negated_hypothesis: Some(negated_hypothesis),
                temporary: Some(temporary),
                forget: Some(forget),
                negated_forget: Some(negated_forget),
                retraction,
                credentials: Some(credentials),
                eligible,
                domains,
                locales,
                media_negative: Some(media_negative),
                deletion_subjects,
            }],
            clauses,
        })
    }

    pub fn default_cached() -> Result<&'static Policy> {
        static CACHE: OnceLock<std::result::Result<Policy, ()>> = OnceLock::new();
        CACHE
            .get_or_init(|| Self::defaults().map_err(|_| ()))
            .as_ref()
            .map_err(|_| Error::Invalid("memory_policy_invalid"))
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
        let mut clauses = None;
        for src in sources {
            let file: PackFile =
                toml::from_str(src).map_err(|_| Error::Invalid("memory_policy_invalid"))?;
            let (pack, pack_clauses) = parse_optional_pack(file.public)?;
            if pack_clauses.is_some() {
                clauses = pack_clauses;
            }
            packs.push(pack);
        }
        let clauses = clauses.ok_or(Error::Invalid("memory_policy_missing_field"))?;
        Ok(Self { packs, clauses })
    }

    fn is_denied(&self, text: &str) -> bool {
        let cleaned = self.strip_negated_hypothesis(text);
        self.packs
            .iter()
            .any(|p| p.deny.as_ref().is_some_and(|r| r.is_match(&cleaned)))
    }
    fn strip_negated_hypothesis(&self, text: &str) -> String {
        let mut out = text.to_owned();
        for p in &self.packs {
            if let Some(r) = &p.negated_hypothesis {
                if r.is_match(&out) {
                    out = r.replace_all(&out, "").into_owned();
                }
            }
        }
        strip_zh_polite_request_tag(&out)
    }
    fn is_temporary(&self, text: &str) -> bool {
        self.packs
            .iter()
            .any(|p| p.temporary.as_ref().is_some_and(|r| r.is_match(text)))
            || crate::rsi::matches_extra_public_temporary(text)
    }
    fn matches_forget(&self, text: &str) -> bool {
        self.packs
            .iter()
            .any(|p| p.forget.as_ref().is_some_and(|r| r.is_match(text)))
    }
    fn matches_negated_forget(&self, text: &str) -> bool {
        self.packs
            .iter()
            .any(|p| p.negated_forget.as_ref().is_some_and(|r| r.is_match(text)))
    }
    fn matches_retraction(&self, text: &str) -> bool {
        self.packs
            .iter()
            .any(|p| p.retraction.as_ref().is_some_and(|r| r.is_match(text)))
    }
    fn matches_media_negative(&self, text: &str) -> bool {
        self.packs
            .iter()
            .any(|p| p.media_negative.as_ref().is_some_and(|r| r.is_match(text)))
    }
    fn has_category(&self, category: &str) -> bool {
        self.packs.iter().any(|p| p.eligible.contains_key(category))
    }
    fn matches_eligible(&self, category: &str, text: &str) -> bool {
        self.packs
            .iter()
            .any(|p| p.eligible.get(category).is_some_and(|r| r.is_match(text)))
            || crate::rsi::matches_extra_public_eligible(category, text)
    }
    fn has_domain(&self, category: &str) -> bool {
        self.packs.iter().any(|p| p.domains.contains_key(category))
    }
    fn matches_domain(&self, category: &str, text: &str) -> bool {
        self.packs
            .iter()
            .any(|p| p.domains.get(category).is_some_and(|r| r.is_match(text)))
    }
    fn matches_deletion_subject(&self, category: &str, text: &str) -> bool {
        self.packs.iter().any(|p| {
            p.deletion_subjects
                .get(category)
                .is_some_and(|r| r.is_match(text))
        })
    }
    fn matches_locale(&self, locale: &str, text: &str) -> bool {
        self.packs
            .iter()
            .any(|p| p.locales.get(locale).is_some_and(|r| r.is_match(text)))
    }
    fn matches_any_locale(&self, text: &str) -> bool {
        self.packs
            .iter()
            .any(|p| p.locales.values().any(|r| r.is_match(text)))
    }

    pub fn admits(&self, proposal: &PublicProposal, user_messages: &[&str]) -> bool {
        if proposal.operation == Operation::Delete {
            return self.has_category(&proposal.category)
                && self.user_allows_delete(user_messages);
        }
        if !self.has_category(&proposal.category) {
            return false;
        }
        let evidence = proposal.evidence.trim();
        let matching: Vec<_> = user_messages
            .iter()
            .filter(|m| m.contains(evidence))
            .collect();
        let matching_sentences: Vec<&str> = user_messages
            .iter()
            .flat_map(|m| self.sentences_with_boundaries(m))
            .filter(|sentence| {
                sentence.contains(evidence)
                    && !self.is_denied(sentence)
                    && !self.is_temporary(sentence)
            })
            .collect();
        let evidence_sub_sentences: Vec<&str> = self
            .sentences_with_boundaries(evidence)
            .into_iter()
            .filter(|sub| {
                !self.is_denied(sub)
                    && !self.is_temporary(sub)
                    && user_messages.iter().any(|m| {
                        self.sentences_with_boundaries(m).into_iter().any(|s| {
                            s.contains(sub) && !self.is_denied(s) && !self.is_temporary(s)
                        })
                    })
            })
            .collect();
        let has_blocked_sub_sentence = self
            .sentences_with_boundaries(evidence)
            .into_iter()
            .any(|s| self.is_denied(s) || self.is_temporary(s));
        let single_clean_evidence = !matching_sentences.is_empty()
            || (!has_blocked_sub_sentence
                && !self.is_denied(evidence)
                && !self.is_temporary(evidence));
        let sub_satisfies = |s: &str| {
            let dom = !self.has_domain(&proposal.category)
                || self.matches_domain(&proposal.category, s);
            let loc = proposal.category != "locale_preference"
                || self.locale_value(s, &proposal.value);
            let elig = if self.forgets(s) {
                matching
                    .iter()
                    .all(|message| !self.matches_negated_forget(message))
            } else {
                self.matches_eligible(&proposal.category, s)
            };
            dom && loc && elig
        };
        let content_ok = if single_clean_evidence {
            let domain_ok = !self.has_domain(&proposal.category)
                || self.matches_domain(&proposal.category, evidence)
                || matching_sentences
                    .iter()
                    .any(|s| self.matches_domain(&proposal.category, s))
                || evidence_sub_sentences
                    .iter()
                    .any(|s| self.matches_domain(&proposal.category, s));
            let locale_ok = proposal.category != "locale_preference"
                || self.locale_value(evidence, &proposal.value)
                || matching_sentences
                    .iter()
                    .any(|s| self.locale_value(s, &proposal.value))
                || evidence_sub_sentences
                    .iter()
                    .any(|s| self.locale_value(s, &proposal.value));
            let eligible_ok = if self.forgets(evidence) {
                matching
                    .iter()
                    .all(|message| !self.matches_negated_forget(message))
            } else {
                self.matches_eligible(&proposal.category, evidence)
                    || matching_sentences
                        .iter()
                        .any(|s| self.matches_eligible(&proposal.category, s))
                    || evidence_sub_sentences.iter().any(|s| sub_satisfies(s))
            };
            domain_ok && locale_ok && eligible_ok
        } else {
            evidence_sub_sentences.iter().any(|s| sub_satisfies(s))
        };
        !evidence.is_empty()
            && evidence.len() <= 16384
            && !matching.is_empty()
            && !user_messages
                .iter()
                .any(|message| self.contains_credentials(message))
            && (!matching_sentences.is_empty()
                || !evidence_sub_sentences.is_empty()
                || user_messages.iter().any(|message| {
                    if !message.contains(evidence) {
                        return false;
                    }
                    (!self.is_denied(message) && !self.is_temporary(message))
                        || self.clauses.split(message).any(|clause| {
                            clause.contains(evidence)
                                && !self.is_denied(clause)
                                && !self.is_temporary(clause)
                        })
                }))
            && content_ok
    }
    pub fn contains_credentials(&self, text: &str) -> bool {
        let candidate = if text.contains("密码锁") {
            std::borrow::Cow::Owned(text.replace("密码锁", "智能锁"))
        } else {
            std::borrow::Cow::Borrowed(text)
        };
        self.packs
            .iter()
            .any(|p| p.credentials.as_ref().is_some_and(|r| r.is_match(&candidate)))
    }

    fn locale_value(&self, evidence: &str, value: &Value) -> bool {
        let locale = value
            .as_array()
            .and_then(|items| items.first())
            .and_then(|item| item["locale"].as_str())
            .or_else(|| value["locale"].as_str());
        locale.is_some_and(|locale| self.matches_locale(locale, evidence)) || self.forgets(evidence)
    }
    pub fn eligible_upserts(&self, messages: &[&str]) -> Vec<&'static str> {
        if messages
            .iter()
            .any(|message| self.contains_credentials(message))
        {
            return vec![];
        }
        CATEGORIES
            .into_iter()
            .filter(|category| {
                messages.iter().any(|message| {
                    self.sentences_with_boundaries(message)
                        .into_iter()
                        .filter(|sentence| {
                            !self.is_denied(sentence)
                                && !(self.matches_negated_forget(sentence)
                                    && !sentence.contains(['，', ',', '；', ';']))
                        })
                        .any(|sentence| {
                            if !self.is_temporary(sentence)
                                && self.eligible_clause(sentence, category)
                            {
                                return true;
                            }
                            let mut start = 0;
                            for boundary in self.clauses.find_iter(sentence) {
                                let clause = &sentence[start..boundary.end()];
                                if self.eligible_clause(clause, category) {
                                    return true;
                                }
                                start = boundary.end();
                            }
                            self.eligible_clause(&sentence[start..], category)
                        })
                })
            })
            .collect()
    }

    fn eligible_clause(&self, clause: &str, category: &str) -> bool {
        if self.is_denied(clause)
            || self.is_temporary(clause)
            || self.matches_negated_forget(clause)
        {
            return false;
        }
        let has_cat_domain = !self.has_domain(category) || self.matches_domain(category, clause);
        let deletion = self.forgets(clause)
            && (self.matches_deletion_subject(category, clause)
                || (self.has_domain(category) && self.matches_domain(category, clause)));
        let regular = self.matches_eligible(category, clause) && has_cat_domain;
        let mut ok = (deletion || regular)
            && (category != "locale_preference"
                || self.matches_any_locale(clause)
                || self.matches_deletion_subject("locale_preference", clause));
        if ok && category == "media_preferences" {
            let is_alias_naming = self.matches_eligible("device_aliases", clause)
                && !self.matches_eligible("media_preferences", clause);
            if is_alias_naming {
                ok = false;
            }
        }
        if ok && category == "device_aliases" {
            let is_other_category_only = !self.matches_deletion_subject("device_aliases", clause)
                && ((self.matches_eligible("reply_preferences", clause)
                    && self.matches_domain("reply_preferences", clause))
                    || (self.matches_eligible("clarification_defaults", clause)
                        && self.matches_domain("clarification_defaults", clause)));
            if is_other_category_only {
                ok = false;
            }
        }
        ok
    }
    pub fn has_any_blocked_sentence(&self, text: &str) -> bool {
        let parts = self.sentences_with_boundaries(text);
        if parts.len() <= 1 {
            return self.is_denied(text) || self.is_temporary(text);
        }
        parts.iter().any(|s| self.is_denied(s) || self.is_temporary(s))
    }

    pub fn has_uncovered_private_clause(&self, text: &str) -> bool {
        let clauses: Vec<&str> = self
            .clauses
            .split(text)
            .map(str::trim)
            .filter(|c| !c.is_empty())
            .collect();
        if clauses.is_empty() {
            return false;
        }
        let priv_policy = crate::private_policy::rules().ok();
        for clause in clauses {
            if !self.eligible_upserts(&[clause]).is_empty() {
                continue;
            }
            if self.forgets(clause)
                && CATEGORIES.iter().any(|cat| {
                    self.matches_deletion_subject(cat, clause)
                        || (self.has_domain(cat) && self.matches_domain(cat, clause))
                })
            {
                continue;
            }
            if priv_policy
                .as_ref()
                .is_some_and(|p| p.no_information(clause))
            {
                continue;
            }
            return true;
        }
        false
    }

    pub fn blocked_context(&self, evidence: &str, messages: &[&str]) -> bool {
        if messages
            .iter()
            .any(|message| self.contains_credentials(message))
        {
            return true;
        }
        let matching: Vec<&&str> = messages.iter().filter(|m| m.contains(evidence)).collect();
        if matching.is_empty() {
            return true;
        }
        let has_valid_sentence = matching.iter().any(|m| {
            self.sentences_with_boundaries(m).into_iter().any(|s| {
                !self.is_denied(s)
                    && !self.is_temporary(s)
                    && (s.contains(evidence)
                        || self
                            .sentences_with_boundaries(evidence)
                            .into_iter()
                            .any(|sub| !self.is_denied(sub) && !self.is_temporary(sub) && s.contains(sub)))
            })
        });
        !has_valid_sentence && matching.iter().all(|m| self.is_denied(m) || self.is_temporary(m))
    }
    pub fn forgets(&self, evidence: &str) -> bool {
        self.matches_forget(evidence) && !self.matches_negated_forget(evidence)
    }
    pub fn negates_forget(&self, text: &str) -> bool {
        self.matches_negated_forget(text)
    }
    fn sentences_with_boundaries<'a>(&self, message: &'a str) -> Vec<&'a str> {
        let mut punctuated = Vec::new();
        let mut start = 0;
        let mut iter = message.char_indices().peekable();
        while let Some((idx, ch)) = iter.next() {
            let is_boundary = match ch {
                '。' | '！' | '？' | '!' | '?' | ';' | '；' | '\n' => true,
                '.' => match iter.peek() {
                    None => true,
                    Some(&(_, next_ch)) => !next_ch.is_alphanumeric(),
                },
                _ => false,
            };
            if is_boundary {
                let end = idx + ch.len_utf8();
                let sentence = &message[start..end];
                if !sentence.trim().is_empty() {
                    punctuated.push(sentence);
                }
                start = end;
            }
        }
        let tail = &message[start..];
        if !tail.trim().is_empty() {
            punctuated.push(tail);
        }
        let mut out = Vec::with_capacity(punctuated.len());
        for segment in punctuated {
            split_spoken_topic_pivots(segment, &mut out);
        }
        out
    }
    fn clauses_with_boundaries<'a>(&self, message: &'a str) -> Vec<&'a str> {
        let mut out = Vec::new();
        let mut start = 0;
        for boundary in self.clauses.find_iter(message) {
            let clause = &message[start..boundary.end()];
            if !clause.trim().is_empty() {
                out.push(clause);
            }
            start = boundary.end();
        }
        let tail = &message[start..];
        if !tail.trim().is_empty() {
            out.push(tail);
        }
        out
    }
    pub fn user_has_explicit_negation_or_retraction(&self, messages: &[&str]) -> bool {
        if !self.user_allows_delete(messages) {
            return false;
        }
        messages.iter().any(|message| {
            self.sentences_with_boundaries(message)
                .into_iter()
                .any(|sentence| {
                    self.clauses_with_boundaries(sentence)
                        .into_iter()
                        .any(|clause| {
                            if self.matches_negated_forget(clause) || self.is_temporary(clause) {
                                return false;
                            }
                            let cleaned = self.strip_negated_hypothesis(clause);
                            let allowed_ctx =
                                !self.is_denied(&cleaned) || is_polite_delete_request(clause);
                            allowed_ctx
                                && (self.forgets(clause)
                                    || is_polite_delete_request(clause)
                                    || is_explicit_negation_or_retraction_clause(clause))
                        })
                })
        })
    }
    pub fn user_allows_delete(&self, messages: &[&str]) -> bool {
        if messages.is_empty()
            || messages
                .iter()
                .any(|m| self.contains_credentials(m) || is_explicit_negated_delete(m))
        {
            return false;
        }
        let any_negated_forget = messages.iter().any(|m| self.matches_negated_forget(m));
        messages.iter().any(|message| {
            self.sentences_with_boundaries(message)
                .into_iter()
                .any(|sentence| {
                    if any_negated_forget {
                        self.clauses_with_boundaries(sentence)
                            .into_iter()
                            .any(|clause| {
                                if self.matches_negated_forget(clause) || self.is_temporary(clause)
                                {
                                    return false;
                                }
                                let cleaned = self.strip_negated_hypothesis(clause);
                                let allowed_ctx = !self.is_denied(&cleaned)
                                    || is_polite_delete_request(clause);
                                allowed_ctx
                                    && (self.forgets(clause)
                                        || self.matches_retraction(clause)
                                        || is_polite_delete_request(clause))
                            })
                    } else {
                        let cleaned = self.strip_negated_hypothesis(sentence);
                        !self.is_temporary(sentence)
                            && (!self.is_denied(&cleaned) || is_polite_delete_request(sentence))
                    }
                })
        })
    }
    pub fn forget_is_asserted(&self, evidence: &str, messages: &[&str]) -> bool {
        let evidence = evidence.trim();
        if evidence.is_empty()
            || !(self.matches_forget(evidence) || is_polite_delete_request(evidence))
        {
            return false;
        }
        let matching: Vec<&&str> = messages
            .iter()
            .filter(|message| message.contains(evidence))
            .collect();
        if matching.is_empty()
            || matching
                .iter()
                .any(|message| self.contains_credentials(message) || is_explicit_negated_delete(message))
        {
            return false;
        }
        matching.iter().any(|message| {
            let whole_message = evidence == message.trim();
            self.sentences_with_boundaries(message)
                .into_iter()
                .any(|sentence| {
                    let cleaned_sentence = self.strip_negated_hypothesis(sentence);
                    if self.is_temporary(sentence)
                        || (self.is_denied(&cleaned_sentence)
                            && !is_polite_delete_request(sentence))
                    {
                        return false;
                    }
                    if !self.matches_negated_forget(sentence) {
                        return if whole_message {
                            self.forgets(sentence) || is_polite_delete_request(sentence)
                        } else {
                            sentence.contains(evidence)
                        };
                    }
                    self.clauses_with_boundaries(sentence)
                        .into_iter()
                        .any(|clause| {
                            let clause_matches = if whole_message {
                                self.forgets(clause) || is_polite_delete_request(clause)
                            } else {
                                clause.contains(evidence)
                            };
                            if !clause_matches
                                || self.matches_negated_forget(clause)
                                || self.is_temporary(clause)
                            {
                                return false;
                            }
                            let cleaned_clause = self.strip_negated_hypothesis(clause);
                            !self.is_denied(&cleaned_clause) || is_polite_delete_request(clause)
                        })
                })
        })
    }
    pub fn media_item_asserted_with_polarity(
        &self,
        key: &str,
        item: &str,
        masked_compounds: &[&str],
        messages: &[&str],
    ) -> bool {
        let want_dislike = key.ends_with("dislike");
        let item_folded = crate::text_norm::fold_for_search(item.trim());
        if item_folded.is_empty() {
            return false;
        }
        let mut compounds: Vec<String> = masked_compounds
            .iter()
            .map(|c| crate::text_norm::fold_for_search(c.trim()))
            .filter(|c| c.len() > item_folded.len() && c.contains(&item_folded))
            .collect();
        compounds.sort_by_key(|c| std::cmp::Reverse(c.len()));
        messages
            .iter()
            .flat_map(|m| self.clauses_with_boundaries(m))
            .rev()
            .find(|clause| {
                let mut residual = crate::text_norm::fold_for_search(clause);
                for compound in &compounds {
                    residual = residual.replace(compound, " ");
                }
                residual.contains(&item_folded)
            })
            .is_some_and(|clause| self.matches_media_negative(clause) == want_dislike)
    }

    pub fn canonicalize_proposal(&self, proposal: &mut PublicProposal) -> Result<()> {
        if proposal.operation == Operation::Delete {
            proposal.value = json!({});
            return Ok(());
        }
        if proposal.value.is_array() {
            return canonicalize_category_value(&mut proposal.category, &mut proposal.value);
        }
        canonicalize_item_value(&mut proposal.category, &mut proposal.value)
    }
}

fn is_explicit_negation_or_retraction_clause(text: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    static COMP_FR_IT_RE: OnceLock<Regex> = OnceLock::new();
    static FR_IT_PLUS_RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(concat!(
            r"(?i)",
            r"(?:不再|不怎么|没再|没有再|不用再|不要再|别再|不打算|不准备|不再是|不是.{0,12}了|没(?:有)?在做|已经没(?:有)?(?:养|住|用|过敏|忌口|参加|上))",
            r"|(?:不喜欢|不爱|不吃|不喝|不抽|不玩|不看|不听|不住|不用|不做|不去|不买|不养|不过敏|不忌口).{0,20}了",
            r"|(?:没养|没宠物|没有宠物|没住|无宠物|不养猫|不养狗)",
            r"|(?:戒(?:烟|酒|糖|咖啡|掉|了)|放弃|退(?:出|掉|课|订|卡|会)|取消|撤销|作废|无效|不生效|停(?:止|掉|用|课)|过敏.{0,8}好了)",
            r"|(?:卖(?:了|掉)|送(?:走|人|给.{0,12}(?:寄养|养))|丢(?:了|掉)|去世了|走失了|搬走|离职|辞职|分手|删(?:掉|除)|忘(?:记|掉)|不用了|不限了|恢复默认)",
            r"|\b(?:no\s+longer|anymore|any\s+more|(?:don['’]?t|do\s+not)\s+(?:have|own|keep)\s+(?:a\s+|any\s+)?(?:pets?|cats?|dogs?)|stopped|quit|resigned|moved\s+out|not\s+allergic|gave\s+up|cancelled|canceled|called\s+off|sold|gave\s+away|no\s+pets?|no\s+cats?|no\s+dogs?|delete|remove|forget|erase|revoke|not\s+into|not\s+a\s+fan|never\s+mind)\b",
            r"|\b(?:nicht\s+mehr|kein(?:e|en|em|er|es)?\s+(?:\S+\s+){1,3}mehr|aufgeh[öo]rt|aufgehoert|gek[üu]ndigt|weggezogen|abgesagt|beendet|storniert|verkauft|weggegeben|vergiss|l[öo]sche|loesche|entferne|streiche|aufheben)\b",
            r"|\b(?:erinnerung|ged[äa]chtnis|eintrag|allergie|termin|abo|vertrag|notiz|pr[äa]ferenz).{0,24}(?:l[öo]schen|loeschen|entfernen|streichen)\b",
            r"|\b(?:n['’]aime\s+plus|arr[êe]t[ée]e?s?|annul[ée]e?s?|supprim[ée]e?s?|vendue?s?|quitt[ée]|r[ée]sili[ée]e?s?|oublie|efface|je\s+retire|retire(?:r|z)?\s+(?:le|la|les|mon|ma|mes|ce|cette|cet))\b",
            r"|\b(?:smesso\s+di|ho\s+smesso|ho\s+regalato|basta\s+con|annullat[oiae]|cancellat[oiae]|vendut[oiae]|dimentica|elimina|rimuovi)\b",
            r"|\b(?:ya\s+no|dej[ée]\s+de|dejado\s+de|cancelad[oa]s?|anulad[oa]s?|vend[íi]|vendid[oa]s?|renunci[ée]|olvida|borra|elimina|quita)\b",
        ))
        .expect("valid explicit negation/retraction regex")
    });
    if re.is_match(text) {
        return true;
    }
    let fr_it_plus = FR_IT_PLUS_RE.get_or_init(|| {
        Regex::new(r"(?i)\b(?:(?:ne\s+|n['’])\S.{0,20}\s+plus|non\s+.{0,20}\s+pi[ùu])\b")
            .expect("valid fr/it plus regex")
    });
    let comp = COMP_FR_IT_RE.get_or_init(|| {
        Regex::new(r"(?i)\b(?:pas\s+plus\s+d(?:e\b|['’])|plus\s+d(?:e\s+\d|['’])|pi[ùu]\s+di\b)")
            .expect("valid fr/it comparative regex")
    });
    fr_it_plus.is_match(text) && !comp.is_match(text)
}
fn is_explicit_negated_delete(text: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(concat!(
            r"(?i)",
            r"(?:(?:不要|切勿|千万别|千万不要|一定别|一定不要|可别|可不要|不想|不准|不能|不可|无需|不必|不用|没让你|不是让你|不是要你)[^，,。.;；!！?？\n忘]{0,10}|(?:^|[^特分类级性区告个识辨差派])别(?:[^，,。.;；!！?？\n忘名的处家样人][^，,。.;；!！?？\n忘]{0,9})?)(?:删除|删掉|删|清除|清空|移除|抹掉|去掉|取消|撤销)",
            r"|(?:do\s+not|don[\x27’]?t|dont|never|please\s+don[\x27’]?t|please\s+do\s+not|must\s+not|should\s+not|shouldn[\x27’]?t|not\s+to)[^,.;!?]{0,24}(?:remove|delete|erase|clear|drop|cancel|purge|reset)",
            r"|(?:l[öo]sche|loesche|entferne|streiche)[^,.;!?]{0,64}(?:\b(?:nicht|nie|niemals|keinesfalls)\b|auf\s+keinen\s+fall)",
            r"|(?:nicht|niemals|nie|blo[ßs]\s+nicht|auf\s+keinen\s+fall)[^,.;!?]{0,24}(?:l[öo]schen|loeschen|entfernen|streichen|aufheben)",
            r"|\b(?:ne\s+supprime|n[\x27’]efface|ne\s+retire|n[\x27’]enl[èe]ve)\s+(?:surtout\s+|s[\x27’]il\s+te\s+pla[îi]t\s+)?(?:pas|jamais)\b",
            r"|\bne\s+jamais\s+(?:supprimer|effacer|retirer)\b",
            r"|\bnon\s+(?:cancellare|eliminare|rimuovere|togliere)\b",
            r"|\b(?:no\s+borres|no\s+elimines|no\s+quites|nunca\s+(?:borres|elimines))\b",
        ))
        .expect("valid explicit negated delete regex")
    });
    re.is_match(text)
}

fn is_polite_delete_request(text: &str) -> bool {
    static HYP_RE: OnceLock<Regex> = OnceLock::new();
    static REQ_RE: OnceLock<Regex> = OnceLock::new();
    let hyp_re = HYP_RE.get_or_init(|| {
        Regex::new(concat!(
            r"(?i)",
            r"(?:假如|假设|如果|例如|举例|比如|据说|他说|她说|助手建议|测试用|是不是|是否)",
            r"|\b(?:if|suppose|what\s+if|pretend|for\s+example|hypothetically|he\s+said|she\s+said|for\s+testing|falls|sofern|wenn|angenommen|zum\s+beispiel|si\s+(?:je|tu|il|elle|yo|t[úu])|supposons|par\s+exemple|se\s+(?:io|tu|per\s+caso)|supponiamo|per\s+esempio|supongamos|por\s+ejemplo)\b",
        ))
        .expect("valid polite delete hypothesis block regex")
    });
    if hyp_re.is_match(text) {
        return false;
    }
    let req_re = REQ_RE.get_or_init(|| {
        Regex::new(concat!(
            r"(?i)",
            r"^(?:请问|麻烦|请)?\s*(?:你\s*)?(?:能|可以|能不能|可不可以|能否|可否)?\s*(?:帮我|给我)?(?:(?:删除|删掉|忘掉|忘记|清除|清空|移除|取消).{1,48}|把.{1,36}(?:删除|删掉|忘掉|忘记|清除|清空|移除|取消)(?:了|掉)?)(?:吗|么|好吗|行吗)?[?？\s]*$",
            r"|^\s*(?:please\s+)?(?:can|could|would)\s+you\s+(?:please\s+)?(?:delete|remove|forget|clear|erase|drop|cancel)\b",
            r"|^\s*(?:kannst|k[öo]nntest|w[üu]rdest)\s+du\s+(?:bitte\s+)?.{1,64}\b(?:l[öo]schen|loeschen|vergessen|entfernen|streichen)\b",
            r"|^\s*(?:peux-tu|pourrais-tu|est-ce\s+que\s+tu\s+peux)\s+(?:s[\x27’]il\s+te\s+pla[îi]t\s+)?(?:supprimer|effacer|oublier|retirer|annuler)\b",
            r"|^\s*(?:puoi|potresti)\s+(?:per\s+favore\s+)?(?:cancellare|eliminare|dimenticare|rimuovere|togliere)\b",
            r"|^\s*[¿]?(?:puedes|podr[íi]as)\s+(?:por\s+favor\s+)?(?:borrar|eliminar|olvidar|quitar|retirar)\b",
        ))
        .expect("valid polite delete request regex")
    });
    req_re.is_match(text.trim())
}

fn spoken_topic_pivot_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(concat!(
            r"(?i)",
            r"(?P<zh_prev>[，,。.;；!！?？\s吧啊呀哦呢哈啦嘛呗噢喔])(?:对了|另外(?:问一?下|说一?下)?)",
            r"|顺便(?:问一?下|问|查一?下|看一?下|提一?句|说一?下|聊一?下|记一?下|帮我)",
            r"|\b(?:by\s+the\s+way|[üu]brigens|apropos|au\s+fait|[àa]\s+propos|d['’]ailleurs|a\s+proposito|tra\s+l['’]altro|por\s+cierto|a\s+prop[óo]sito)\b",
        ))
        .expect("valid spoken topic pivot regex")
    })
}

fn inside_paired_quotes(text: &str, byte_offset: usize) -> bool {
    let mut double_open = false;
    let mut cn_double_depth = 0usize;
    let mut cn_corner_depth = 0usize;
    let mut guillemet_depth = 0usize;
    for (idx, ch) in text.char_indices() {
        if idx >= byte_offset {
            break;
        }
        match ch {
            '"' => double_open = !double_open,
            '“' => cn_double_depth += 1,
            '”' => cn_double_depth = cn_double_depth.saturating_sub(1),
            '「' => cn_corner_depth += 1,
            '」' => cn_corner_depth = cn_corner_depth.saturating_sub(1),
            '«' => guillemet_depth += 1,
            '»' => guillemet_depth = guillemet_depth.saturating_sub(1),
            _ => {}
        }
    }
    double_open || cn_double_depth > 0 || cn_corner_depth > 0 || guillemet_depth > 0
}

fn split_spoken_topic_pivots<'a>(segment: &'a str, out: &mut Vec<&'a str>) {
    let re = spoken_topic_pivot_regex();
    let mut start = 0;
    for caps in re.captures_iter(segment) {
        let Some(full) = caps.get(0) else {
            continue;
        };
        let split_at = caps
            .name("zh_prev")
            .map_or(full.start(), |prev| prev.end());
        if split_at > start && !inside_paired_quotes(segment, split_at) {
            let head = &segment[start..split_at];
            if !head.trim().is_empty() {
                out.push(head);
            }
            start = split_at;
        }
    }
    let rest = &segment[start..];
    if !rest.trim().is_empty() {
        out.push(rest);
    }
}

fn strip_zh_polite_request_tag(text: &str) -> String {
    static TAG_RE: OnceLock<Regex> = OnceLock::new();
    static BLOCK_RE: OnceLock<Regex> = OnceLock::new();
    static DIRECTIVE_RE: OnceLock<Regex> = OnceLock::new();
    let tag_re = TAG_RE.get_or_init(|| {
        Regex::new(r"(?i)(?:[,，\s]*(?:行吗|好吗|行么|好么|成吗|可以吗|行不行|好不好)[呀啊呢吧]?)\s*$")
            .expect("valid zh polite tag regex")
    });
    let Some(m) = tag_re.find(text) else {
        return text.to_owned();
    };
    let prefix = &text[..m.start()];
    if prefix.trim().is_empty() {
        return text.to_owned();
    }
    let block_re = BLOCK_RE.get_or_init(|| {
        Regex::new(r"(?i)(?:[?？]|是不是|是否|如果|假如|假设|请问|能不能|可不可以|能否|可否|要不要|会不会|难道|为什么|怎么会|你觉得|你看|你认为)")
            .expect("valid zh polite block regex")
    });
    if block_re.is_match(prefix) {
        return text.to_owned();
    }
    if prefix.ends_with(['还', '很', '够', '太', '算', '最', '挺', '真', '不', '这', '那', '你', '气'])
        || prefix.ends_with("这样")
        || prefix.ends_with("那样")
        || prefix.ends_with("天气")
    {
        return text.to_owned();
    }
    let directive_re = DIRECTIVE_RE.get_or_init(|| {
        Regex::new(r"(?i)(?:别|不要|不能|不再|别再|设为|设成|设在|控制在|保持在|调到|调低|改成|改为|改用|换成|叫我|叫做|叫作|称呼|回复|回答|打开|关闭|多推|少推|别推|别放|取消|恢复|以后|默认|先问|不超过|上限|[0-9]+)")
            .expect("valid zh directive regex")
    });
    if !directive_re.is_match(prefix) {
        return text.to_owned();
    }
    prefix.trim_end().to_owned()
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
    crate::text_norm::fold_for_search(value.as_str().unwrap_or_default().trim())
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
                            .is_some_and(|s| crate::lang::Lang::parse_strict(s).is_some())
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
fn truncate_clean_text(s: &str, max_bytes: usize) -> String {
    let cleaned = s.replace('\0', "");
    let trimmed = cleaned.trim();
    if trimmed.len() <= max_bytes {
        return trimmed.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !trimmed.is_char_boundary(end) {
        end -= 1;
    }
    trimmed[..end].trim().to_owned()
}

fn normalize_volume_value(val: &mut Value) {
    if let Some(number) = val.as_u64().filter(|n| *n <= 100) {
        *val = Value::String(number.to_string());
    } else if let Some(f) = val.as_f64() {
        if f.is_finite() && (0.0..=100.0).contains(&f) && (f - f.round()).abs() < 1e-6 {
            *val = Value::String((f.round() as u8).to_string());
        }
    } else if let Some(s) = val.as_str() {
        let stripped = s.trim().trim_end_matches(['%', '％']).trim();
        if let Ok(n) = stripped.parse::<u8>() {
            if n <= 100 {
                *val = Value::String(n.to_string());
            }
        }
    }
}

fn normalize_locale_value(val: &mut Value) {
    if let Some(s) = val.as_str() {
        if let Some(lang) = crate::lang::Lang::parse_relaxed(s) {
            *val = Value::String(lang.as_str().to_owned());
        }
    }
}

pub fn canonicalize_category_value(category: &mut String, value: &mut Value) -> Result<()> {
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
        if let Some(val) = value
            .as_array_mut()
            .and_then(|items| items.first_mut())
            .and_then(|item| item.get_mut("defaultVolumeCap"))
        {
            normalize_volume_value(val);
        }
    }
    if *category == "locale_preference" {
        if let Some(val) = value
            .as_array_mut()
            .and_then(|items| items.first_mut())
            .and_then(|item| item.get_mut("locale"))
        {
            normalize_locale_value(val);
        }
    }
    validate_category(category, value)
}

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
        object.retain(|k, _| MEDIA_KEYS.contains(&k.as_str()));
        if object.is_empty() {
            return Err(Error::ModelOutput);
        }
        for key in MEDIA_KEYS {
            let normalized = match object.get(key) {
                None | Some(Value::Null) => Value::Array(Vec::new()),
                Some(Value::String(text)) if text.trim().is_empty() => Value::Array(Vec::new()),
                Some(Value::String(text)) => {
                    Value::Array(vec![Value::String(truncate_clean_text(text, 256))])
                }
                Some(value) if value.is_array() => Value::Array(
                    value
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|item| {
                            item.as_str()
                                .map(|s| truncate_clean_text(s, 256))
                                .filter(|s| !s.is_empty())
                                .map(Value::String)
                        })
                        .take(64)
                        .collect(),
                ),
                Some(_) => return Err(Error::ModelOutput),
            };
            object.insert(key.to_owned(), normalized);
        }
    }
    if *category == "volume_preference" {
        if let Some(obj) = value.as_object_mut() {
            obj.retain(|k, _| k == "defaultVolumeCap");
            if let Some(val) = obj.get_mut("defaultVolumeCap") {
                normalize_volume_value(val);
            }
        }
    }
    if *category == "locale_preference" {
        if let Some(obj) = value.as_object_mut() {
            obj.retain(|k, _| k == "locale");
            if let Some(val) = obj.get_mut("locale") {
                normalize_locale_value(val);
            }
        }
    }
    if *category == "device_aliases" {
        if let Some(obj) = value.as_object_mut() {
            obj.retain(|k, _| matches!(k.as_str(), "alias" | "map"));
            for k in ["alias", "map"] {
                if let Some(s) = obj.get(k).and_then(Value::as_str).map(|v| truncate_clean_text(v, 512)) {
                    obj.insert(k.to_owned(), Value::String(s));
                }
            }
        }
    }
    if *category == "clarification_defaults" {
        if let Some(obj) = value.as_object_mut() {
            obj.retain(|k, _| matches!(k.as_str(), "command" | "clarify"));
            for k in ["command", "clarify"] {
                if let Some(s) = obj.get(k).and_then(Value::as_str).map(|v| truncate_clean_text(v, 512)) {
                    obj.insert(k.to_owned(), Value::String(s));
                }
            }
        }
    }
    if *category == "reply_preferences" {
        if let Some(obj) = value.as_object_mut() {
            obj.retain(|k, _| k == "text");
            if let Some(s) = obj.get("text").and_then(Value::as_str).map(|v| truncate_clean_text(v, 512)) {
                obj.insert("text".to_owned(), Value::String(s));
            }
        }
    }
    validate_category(category, value)
}

fn value_items(value: &Value) -> Vec<&Value> {
    match value {
        Value::Array(items) => items.iter().collect(),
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
        let folded_val = crate::text_norm::fold_for_search(text.trim());
        !folded_val.is_empty() && crate::text_norm::fold_for_search(evidence).contains(&folded_val)
    })
}
fn locale_evidence_grounded(locale: &str, evidence: &str) -> bool {
    let folded = crate::text_norm::fold_for_search(evidence);
    match locale {
        "zh-Hans" => [
            "中文",
            "汉语",
            "普通话",
            "chinese",
            "chinesisch",
            "cinese",
            "chinois",
            "chino",
            "mandarin",
            "mandarino",
        ]
        .iter()
        .any(|k| folded.contains(k)),
        "en" => [
            "英文", "英语", "english", "englisch", "inglese", "anglais", "ingles",
        ]
        .iter()
        .any(|k| folded.contains(k)),
        "de" => [
            "德文", "德语", "german", "deutsch", "tedesco", "allemand", "aleman",
        ]
        .iter()
        .any(|k| folded.contains(k)),
        "it" => [
            "意文",
            "意大利语",
            "意大利文",
            "italian",
            "italienisch",
            "italiano",
            "italien",
        ]
        .iter()
        .any(|k| folded.contains(k)),
        "fr" => [
            "法文",
            "法语",
            "french",
            "franzosisch",
            "franzoesisch",
            "francese",
            "francais",
            "frances",
        ]
        .iter()
        .any(|k| folded.contains(k)),
        "es" => [
            "西文",
            "西班牙语",
            "西班牙文",
            "spanish",
            "spanisch",
            "spagnolo",
            "espagnol",
            "espanol",
        ]
        .iter()
        .any(|k| folded.contains(k)),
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
