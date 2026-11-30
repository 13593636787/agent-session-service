//! Regression intents from the removed all-layer dream, now at the active merge boundary.
mod support;
use agent_session_service::contract::*;
fn item(id: &str, text: &str) -> MemoryEntry {
    MemoryEntry {
        id: id.into(),
        text: text.into(),
        tier: MemoryTier::Active,
        created_at_ms: 1,
        updated_at_ms: 1,
        last_accessed_at_ms: 1,
        source_thread_id: "t".into(),
        source_turn_id: "one".into(),
        user_asserted: true,
        evidence: text.into(),
        superseded_by: None,
        usage: Default::default(),
    }
}
#[test]
fn generated_place_change_rejected_by_independent_support_review() {
    let s = MemorySnapshot {
        entries: vec![item("a", "用户周六去杭州"), item("b", "同行的是小姨")],
        ..Default::default()
    };
    assert!(support::compact(&s, &["a", "b"], "周六同小姨去北京", false).is_err());
    assert_eq!(s.entries.len(), 2);
}
#[test]
fn generated_negation_loss_rejected_without_mutation() {
    let s = MemorySnapshot {
        entries: vec![item("a", "用户不喝含糖咖啡"), item("b", "用户喝无糖拿铁")],
        ..Default::default()
    };
    assert!(support::compact(&s, &["a", "b"], "用户喜欢含糖拿铁", false).is_err());
    assert!(s.entries[0].text.contains("不喝"));
}
#[test]
fn oversized_proposal_is_rejected_and_sources_are_not_truncated() {
    let s = MemorySnapshot {
        entries: vec![item("a", &"甲".repeat(400)), item("b", &"乙".repeat(400))],
        ..Default::default()
    };
    assert!(support::compact(&s, &["a", "b"], &"字".repeat(700), true).is_err());
    assert_eq!(s.entries[0].text.len(), 1200);
}
#[test]
fn semantic_compression_reduces_bytes_with_full_source_lineage() {
    let s = MemorySnapshot {
        entries: vec![
            item("a", "用户每周三都会去游泳"),
            item("b", "用户每个周三参加游泳训练"),
        ],
        ..Default::default()
    };
    let r = support::compact(&s, &["a", "b"], "用户每周三游泳", true).unwrap();
    assert!(
        memory_bytes(&r.entries, MemoryTier::Active) < memory_bytes(&s.entries, MemoryTier::Active)
    );
    assert_eq!(
        r.entries
            .iter()
            .filter(|m| m.superseded_by.is_some())
            .count(),
        2
    );
}
#[test]
fn cross_owner_or_duplicate_ids_never_reach_a_merge() {
    let s = MemorySnapshot {
        entries: vec![item("a", "用户每周三游泳"), item("b", "用户每周三训练")],
        ..Default::default()
    };
    assert!(support::compact(&s, &["a", "foreign"], "用户游泳", true).is_err());
    assert!(support::compact(&s, &["a", "a"], "用户游泳", true).is_err());
}
