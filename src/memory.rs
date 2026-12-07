//! One memory collection; deterministic usage scores, capacity and source inheritance.
use crate::contract::*;

pub fn last_used(m: &MemoryEntry) -> i64 {
    m.last_accessed_at_ms
        .max(m.created_at_ms)
        .max(m.usage.last_recalled_at_ms.unwrap_or(0))
}
pub fn log_score(m: &MemoryEntry, now: i64) -> f64 {
    score(m, now).ln()
}
pub fn score(m: &MemoryEntry, now: i64) -> f64 {
    // Frequency saturates at 4x and time decays with a 30-day half-life to a
    // 0.25 floor; old facts therefore remain eligible without dominating.
    frequency_factor(m.usage.access_count) * time_factor(m, now)
}
pub fn frequency_factor(access_count: u64) -> f64 {
    const CAP: f64 = 4.0;
    const SCALE: f64 = 8.0;
    1.0 + (CAP - 1.0) * (1.0 - (-((access_count.max(1) - 1) as f64 / SCALE)).exp())
}
pub fn time_factor(m: &MemoryEntry, now: i64) -> f64 {
    const HALF_LIFE_DAYS: f64 = 30.0;
    const FLOOR: f64 = 0.25;
    let days = now.saturating_sub(last_used(m)).max(0) as f64 / 86_400_000.0;
    FLOOR.max(2.0_f64.powf(-days / HALF_LIFE_DAYS))
}
pub fn compare(a: &MemoryEntry, b: &MemoryEntry, now: i64) -> std::cmp::Ordering {
    log_score(a, now)
        .total_cmp(&log_score(b, now))
        .then_with(|| last_used(a).cmp(&last_used(b)))
        .then_with(|| a.created_at_ms.cmp(&b.created_at_ms))
        .then_with(|| a.id.cmp(&b.id))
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
pub fn enforce_at(snapshot: &mut MemorySnapshot, now: i64) {
    snapshot.entries.sort_by(|a, b| compare(b, a, now));
    snapshot.entries.truncate(MEMORY_ITEMS);
    snapshot.entries.sort_by(|a, b| a.id.cmp(&b.id));
}
