//! Deterministic capacity and usage-based eviction; capacity decisions never depend on model scores.
use crate::contract::*;

pub fn enforce_capacity(snapshot: &mut MemorySnapshot) {
    enforce_at(snapshot, now_ms());
}

/// Tier transitions never reset global access age. Dream changes frequency only.
pub fn last_used(m: &MemoryEntry) -> i64 {
    m.last_accessed_at_ms
        .max(m.created_at_ms)
        .max(m.usage.last_recalled_at_ms.unwrap_or(0))
}
pub fn log_score(m: &MemoryEntry, now: i64) -> f64 {
    let days = (now.saturating_sub(last_used(m)).max(0) / 86_400_000) as f64;
    (m.usage.access_count.max(1) as f64).ln() - 0.1 * days
}
pub fn score(m: &MemoryEntry, now: i64) -> f64 {
    log_score(m, now).exp()
}
/// Log comparison preserves the required ordering even after exp underflows.
pub fn compare(a: &MemoryEntry, b: &MemoryEntry, now: i64) -> std::cmp::Ordering {
    log_score(a, now)
        .total_cmp(&log_score(b, now))
        .then_with(|| last_used(a).cmp(&last_used(b)))
        .then_with(|| a.created_at_ms.cmp(&b.created_at_ms))
        .then_with(|| a.id.cmp(&b.id))
}

pub fn enforce_at(snapshot: &mut MemorySnapshot, now: i64) {
    while snapshot
        .entries
        .iter()
        .filter(|m| m.tier == MemoryTier::Profile)
        .count()
        > PROFILE_ITEMS
        || memory_bytes(&snapshot.entries, MemoryTier::Profile) > WINDOW_BYTES
    {
        let candidate = snapshot
            .entries
            .iter()
            .enumerate()
            .filter(|(_, m)| m.tier == MemoryTier::Profile)
            .min_by(|(_, a), (_, b)| compare(a, b, now))
            .map(|(i, _)| i);
        if let Some(index) = candidate {
            snapshot.entries[index].tier = MemoryTier::Active;
        } else {
            break;
        }
    }
    // Lowest time-decayed access score yields first under pressure.
    while memory_bytes(&snapshot.entries, MemoryTier::Active) > ACTIVE_MEMORY_BYTES {
        let candidate = snapshot
            .entries
            .iter()
            .enumerate()
            .filter(|(_, m)| m.tier == MemoryTier::Active)
            .min_by(|(_, a), (_, b)| compare(a, b, now))
            .map(|(i, _)| i);
        if let Some(index) = candidate {
            snapshot.entries[index].tier = MemoryTier::Outdated;
            snapshot.entries[index].usage.demotion_count = snapshot.entries[index]
                .usage
                .demotion_count
                .saturating_add(1);
            snapshot.entries[index]
                .usage
                .cold_since_ms
                .get_or_insert(now);
        } else {
            break;
        }
    }
    while memory_bytes(&snapshot.entries, MemoryTier::Outdated) > OUTDATED_BYTES
        || snapshot.entries.len() > 256
    {
        let candidate = snapshot
            .entries
            .iter()
            .enumerate()
            .filter(|(_, m)| m.tier == MemoryTier::Outdated)
            .min_by(|(_, a), (_, b)| compare(a, b, now))
            .map(|(i, _)| i);
        if let Some(index) = candidate {
            snapshot.entries.remove(index);
        } else {
            break;
        }
    }
    while snapshot.entries.len() > 256 {
        let candidate = snapshot
            .entries
            .iter()
            .enumerate()
            .filter(|(_, m)| m.tier == MemoryTier::Active)
            .min_by(|(_, a), (_, b)| compare(a, b, now))
            .map(|(i, _)| i);
        if let Some(index) = candidate {
            snapshot.entries.remove(index);
        } else {
            break;
        }
    }
    // Evidence is a bounded provenance excerpt, never another unbounded memory
    // window. Preserve the newest sources while dropping cold old excerpts.
    let mut budget = 65536usize;
    snapshot
        .entries
        .sort_by_key(|m| std::cmp::Reverse(m.updated_at_ms));
    for entry in &mut snapshot.entries {
        if entry.evidence.len() <= budget {
            budget -= entry.evidence.len();
        } else {
            entry.evidence.clear();
        }
    }
}

/// An attempted warming that loses the capacity competition is not a promotion.
pub fn reconcile_promotions(before: &MemorySnapshot, after: &mut MemorySnapshot) {
    for m in &mut after.entries {
        if m.tier != MemoryTier::Outdated {
            continue;
        }
        if let Some(old) = before
            .entries
            .iter()
            .find(|old| old.id == m.id && old.tier == MemoryTier::Outdated)
        {
            m.usage.last_promoted_at_ms = old.usage.last_promoted_at_ms;
            m.usage.promotion_count = old.usage.promotion_count;
            m.usage.demotion_count = old.usage.demotion_count;
            m.usage.cold_since_ms = old.usage.cold_since_ms;
        }
    }
}
