use crate::contract::*;
use regex::Regex;
use std::sync::OnceLock;

pub const SCORE_BASELINE: f64 = 0.10;
pub const SCORE_MAX: f64 = 2.0;
const FRESH_GRACE_MS: i64 = 7 * 86_400_000;

fn protected_fact_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(concat!(
            r"(?:",
            r"过敏|忌口|禁用|禁食|药物|用药|处方|哮喘|糖尿病|高血压|心脏病|血型|急救|手术|病史|生日|纪念日",
            r"|\b(?:allergy|allergies|allergic|intoleran\w*|medication|prescription|asthma|diabetes|hypertension|blood\s+type|emergency|birthday|anniversary)\b",
            r"|\b(?:allergie\w*|allergisch\w*|medikament\w*|rezept|blutdruck|notfall|geburtstag|jahrestag)\b",
            r"|\b(?:allergi[ae]|allergic[oaie]|farmac\w*|ricetta|emergenza|compleanno|anniversario)\b",
            r"|\b(?:allergique\w*|medicament\w*|ordonnance|urgence|anniversaire)\b",
            r"|\b(?:alergia\w*|alergic[oa]s?|medicamento\w*|receta|emergencia|cumpleanos|aniversario)\b",
            r")",
        ))
        .expect("valid protected_fact_regex")
    })
}

pub fn is_protected_memory(m: &MemoryEntry) -> bool {
    if m.usage.retention_protected {
        return true;
    }
    if !m.validity_date.is_empty() {
        return false;
    }
    let folded = crate::text_norm::fold_for_search(&m.text);
    !folded.is_empty() && protected_fact_regex().is_match(&folded)
}

pub fn last_used(m: &MemoryEntry) -> i64 {
    m.last_accessed_at_ms
        .max(m.created_at_ms)
        .max(m.usage.last_recalled_at_ms.unwrap_or(0))
        .max(m.usage.last_confirmed_at_ms.unwrap_or(0))
}

pub fn log_score(m: &MemoryEntry, now: i64) -> f64 {
    score(m, now).ln()
}

pub fn score(m: &MemoryEntry, now: i64) -> f64 {
    SCORE_BASELINE + (frequency_factor(m.usage.access_count) - SCORE_BASELINE) * time_factor(m, now)
}

pub fn normalized_hotness(m: &MemoryEntry, now: i64) -> f64 {
    ((score(m, now) - SCORE_BASELINE) / (SCORE_MAX - SCORE_BASELINE)).clamp(0.0, 1.0)
}

pub fn frequency_factor(access_count: u64) -> f64 {
    const CAP: f64 = SCORE_MAX;
    const SCALE: f64 = 6.0;
    1.0 + (CAP - 1.0) * (1.0 - (-((access_count.max(1) - 1) as f64 / SCALE)).exp())
}

pub fn time_factor(m: &MemoryEntry, now: i64) -> f64 {
    const HALF_LIFE_DAYS: f64 = 45.0;
    let days = now.saturating_sub(last_used(m)).max(0) as f64 / 86_400_000.0;
    2.0_f64.powf(-days / HALF_LIFE_DAYS)
}

pub fn compare(a: &MemoryEntry, b: &MemoryEntry, now: i64) -> std::cmp::Ordering {
    log_score(a, now)
        .total_cmp(&log_score(b, now))
        .then_with(|| last_used(a).cmp(&last_used(b)))
        .then_with(|| a.created_at_ms.cmp(&b.created_at_ms))
        .then_with(|| a.id.cmp(&b.id))
}

pub fn retention_tier(m: &MemoryEntry, now: i64) -> u8 {
    if m.is_kv_entry() {
        return 3;
    }
    if is_protected_memory(m) {
        return 2;
    }
    let anchor = m
        .created_at_ms
        .max(m.usage.last_confirmed_at_ms.unwrap_or(0));
    if now.saturating_sub(anchor) <= FRESH_GRACE_MS {
        return 1;
    }
    0
}

pub fn compare_for_retention(
    a: &MemoryEntry,
    b: &MemoryEntry,
    now: i64,
    today: chrono::NaiveDate,
) -> std::cmp::Ordering {
    let a_active = crate::dates::validity_expired(&a.validity_date, today).is_ok_and(|e| !e);
    let b_active = crate::dates::validity_expired(&b.validity_date, today).is_ok_and(|e| !e);
    a_active
        .cmp(&b_active)
        .then_with(|| retention_tier(a, now).cmp(&retention_tier(b, now)))
        .then_with(|| compare(a, b, now))
}

pub fn strongest<'a>(
    sources: impl Iterator<Item = &'a MemoryEntry>,
    now: i64,
) -> Option<&'a MemoryEntry> {
    sources.max_by(|a, b| compare(a, b, now))
}

pub fn enforce_capacity(snapshot: &mut MemorySnapshot) {
    enforce_at(snapshot, now_ms());
}

pub fn enforce_at(snapshot: &mut MemorySnapshot, _now: i64) {
    snapshot.entries.sort_by(|a, b| a.id.cmp(&b.id));
}
