use crate::{
    error::{Error, Result},
    rsi::profile::{
        CURRENT_RSI_SCHEMA_VERSION, HarnessProfile, PrefilterOverlayHarness, TextOverlayHarness,
    },
    shared::CATEGORIES,
    text_norm::{contains_cjk, fold_for_search, is_cjk_char},
};
use std::collections::BTreeSet;

const MAX_OVERLAY_ITEMS: usize = 64;
const MAX_PUBLIC_ELIGIBLE_PER_CATEGORY: usize = 32;

const FORBIDDEN_HIGH_FREQ_DESTRUCTIVE_PHRASES: &[&str] = &[
    "我的",
    "我们",
    "我有",
    "以后",
    "喜欢",
    "不要",
    "不能",
    "可以",
    "应该",
    "就是",
    "今天",
    "明天",
    "现在多少",
    "下雨",
    "几点",
    "the",
    "and",
    "for",
    "with",
    "from",
    "this",
    "that",
    "have",
    "want",
    "always",
    "never",
    "prefer",
];

fn check_version(version: &str) -> Result<()> {
    let trimmed = version.trim();
    if trimmed.is_empty()
        || trimmed.len() > 64
        || trimmed.contains("..")
        || !trimmed.as_bytes()[0].is_ascii_alphanumeric()
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(Error::Invalid("invalid_rsi_version"));
    }
    Ok(())
}

fn looks_like_bare_secret(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("sk-")
        || lower.contains("ghp_")
        || lower.contains("gho_")
        || lower.contains("ghs_")
        || lower.contains("pk-lf-")
        || lower.contains("akia")
        || lower.contains("bearer ")
        || lower.contains("basic ")
        || lower.contains("private key")
        || lower.contains("eyj")
        || lower.contains("api_key")
        || lower.contains("apikey")
        || lower.contains("secret_key")
        || lower.contains("password")
        || lower.contains("passwort")
        || lower.contains("mot de passe")
        || lower.contains("contrasena")
        || text.contains("密码")
        || text.contains("口令")
        || text.contains("验证码")
        || text.contains("密钥")
        || text.contains("秘钥")
        || text.contains("私钥")
        || text.contains("令牌")
}

fn check_no_credentials(phrase: &str) -> Result<()> {
    if looks_like_bare_secret(phrase) {
        return Err(Error::Invalid("rsi_overlay_touches_credentials"));
    }
    let policy = crate::shared::Policy::default_cached()?;
    if policy.contains_credentials(phrase) {
        return Err(Error::Invalid("rsi_overlay_touches_credentials"));
    }
    Ok(())
}

fn check_not_semantic_dos(phrase: &str) -> Result<()> {
    if FORBIDDEN_HIGH_FREQ_DESTRUCTIVE_PHRASES.contains(&phrase) {
        return Err(Error::Invalid("rsi_overlay_semantic_dos_phrase"));
    }
    Ok(())
}

fn normalize_cjk_phrases(items: &mut Vec<String>, max_items: usize) -> Result<()> {
    if items.len() > max_items {
        return Err(Error::Invalid("rsi_overlay_too_many_items"));
    }
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(items.len());
    for raw in items.drain(..) {
        if raw.chars().any(char::is_control) {
            return Err(Error::Invalid("rsi_overlay_invalid_phrase"));
        }
        let folded = fold_for_search(raw.trim());
        let char_len = folded.chars().count();
        let cjk_count = folded.chars().filter(|&c| is_cjk_char(c)).count();
        if !(2..=16).contains(&char_len) || cjk_count < 2 {
            return Err(Error::Invalid("rsi_overlay_invalid_phrase"));
        }
        check_no_credentials(&folded)?;
        check_not_semantic_dos(&folded)?;
        if seen.insert(folded.clone()) {
            out.push(folded);
        }
    }
    out.sort_by(|a, b| b.chars().count().cmp(&a.chars().count()).then_with(|| a.cmp(b)));
    *items = out;
    Ok(())
}

fn normalize_latin_phrases(items: &mut Vec<String>, max_items: usize) -> Result<()> {
    if items.len() > max_items {
        return Err(Error::Invalid("rsi_overlay_too_many_items"));
    }
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(items.len());
    for raw in items.drain(..) {
        if raw.chars().any(char::is_control) {
            return Err(Error::Invalid("rsi_overlay_invalid_phrase"));
        }
        let folded = fold_for_search(raw.trim());
        let len = folded.len();
        if !(3..=48).contains(&len)
            || !folded.is_ascii()
            || !folded.bytes().any(|b| b.is_ascii_alphabetic())
        {
            return Err(Error::Invalid("rsi_overlay_invalid_phrase"));
        }
        check_no_credentials(&folded)?;
        check_not_semantic_dos(&folded)?;
        if seen.insert(folded.clone()) {
            out.push(folded);
        }
    }
    out.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    *items = out;
    Ok(())
}

fn normalize_latin_words(items: &mut Vec<String>, max_items: usize) -> Result<()> {
    if items.len() > max_items {
        return Err(Error::Invalid("rsi_overlay_too_many_items"));
    }
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(items.len());
    for raw in items.drain(..) {
        if raw.chars().any(char::is_control) {
            return Err(Error::Invalid("rsi_overlay_invalid_phrase"));
        }
        let folded = fold_for_search(raw.trim());
        if !(2..=24).contains(&folded.len())
            || !folded.bytes().all(|b| b.is_ascii_alphabetic())
        {
            return Err(Error::Invalid("rsi_overlay_invalid_phrase"));
        }
        check_no_credentials(&folded)?;
        check_not_semantic_dos(&folded)?;
        if seen.insert(folded.clone()) {
            out.push(folded);
        }
    }
    out.sort();
    *items = out;
    Ok(())
}

fn normalize_general_phrases(
    items: &mut Vec<String>,
    max_items: usize,
    strip_noise_edges: bool,
) -> Result<()> {
    if items.len() > max_items {
        return Err(Error::Invalid("rsi_overlay_too_many_items"));
    }
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(items.len());
    for raw in items.drain(..) {
        if raw.chars().any(char::is_control) {
            return Err(Error::Invalid("rsi_overlay_invalid_phrase"));
        }
        let folded = fold_for_search(raw.trim());
        let effective = if strip_noise_edges {
            crate::rsi::strip_clause_edge_punct(&folded).to_owned()
        } else {
            folded
        };
        let char_len = effective.chars().count();
        let has_cjk = contains_cjk(&effective);
        let min_chars = if has_cjk { 2 } else { 3 };
        let meaningful = effective
            .chars()
            .filter(|&c| is_cjk_char(c) || c.is_ascii_alphanumeric())
            .count();
        if char_len < min_chars || char_len > 48 || meaningful < 2 {
            return Err(Error::Invalid("rsi_overlay_invalid_phrase"));
        }
        check_no_credentials(&effective)?;
        check_not_semantic_dos(&effective)?;
        if seen.insert(effective.clone()) {
            out.push(effective);
        }
    }
    out.sort_by(|a, b| b.chars().count().cmp(&a.chars().count()).then_with(|| a.cmp(b)));
    *items = out;
    Ok(())
}

fn validate_text_overlay(t: &mut TextOverlayHarness) -> Result<()> {
    normalize_cjk_phrases(&mut t.extra_zh_recall_fillers, MAX_OVERLAY_ITEMS)?;
    normalize_latin_phrases(&mut t.extra_latin_recall_fillers, MAX_OVERLAY_ITEMS)?;
    normalize_latin_words(&mut t.extra_latin_recall_filler_words, MAX_OVERLAY_ITEMS)?;
    normalize_cjk_phrases(&mut t.extra_zh_phrase_stops, MAX_OVERLAY_ITEMS)?;
    normalize_latin_words(&mut t.extra_latin_stops, MAX_OVERLAY_ITEMS)?;
    Ok(())
}

fn validate_prefilter_overlay(p: &mut PrefilterOverlayHarness) -> Result<()> {
    normalize_general_phrases(&mut p.extra_private_noise_phrases, MAX_OVERLAY_ITEMS, true)?;
    normalize_general_phrases(&mut p.extra_private_no_info_phrases, MAX_OVERLAY_ITEMS, false)?;
    normalize_general_phrases(&mut p.extra_private_no_recall_phrases, MAX_OVERLAY_ITEMS, false)?;
    normalize_general_phrases(&mut p.extra_private_durable_phrases, MAX_OVERLAY_ITEMS, false)?;
    normalize_general_phrases(&mut p.extra_public_temporary_phrases, MAX_OVERLAY_ITEMS, false)?;
    for (category, phrases) in &mut p.extra_public_eligible_phrases {
        if !CATEGORIES.contains(&category.as_str()) {
            return Err(Error::Invalid("rsi_overlay_invalid_category"));
        }
        normalize_general_phrases(phrases, MAX_PUBLIC_ELIGIBLE_PER_CATEGORY, false)?;
    }
    Ok(())
}

pub fn normalize_and_validate_profile(profile: &mut HarnessProfile) -> Result<()> {
    if profile.schema_version == 0 {
        profile.schema_version = CURRENT_RSI_SCHEMA_VERSION;
    }
    if profile.schema_version > CURRENT_RSI_SCHEMA_VERSION {
        return Err(Error::Invalid("rsi_unsupported_schema_version"));
    }
    profile.version = profile.version.trim().to_owned();
    check_version(&profile.version)?;
    if let Some(parent) = profile.parent_version.as_mut() {
        *parent = parent.trim().to_owned();
        check_version(parent)?;
    }
    validate_text_overlay(&mut profile.text_overlay)?;
    validate_prefilter_overlay(&mut profile.prefilter_overlay)?;
    Ok(())
}
