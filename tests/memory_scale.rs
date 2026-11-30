//! Capacity/aging tests use controlled timestamps; model extraction quality is
//! separately measured by evaluate_memory_scale.py against the NAS model.
use agent_session_service::{contract::*, lifecycle::enforce_capacity, private_policy::rules};
mod support;

fn fact(id: usize, text: String, time: i64) -> MemoryEntry {
    MemoryEntry {
        id: format!("fact-{id:03}"),
        text: text.clone(),
        evidence: text,
        tier: MemoryTier::Active,
        created_at_ms: time,
        updated_at_ms: time,
        last_accessed_at_ms: time,
        source_thread_id: format!("thread-{}", id / 20),
        source_turn_id: format!("turn-{id}"),
        user_asserted: true,
        superseded_by: None,
        usage: Default::default(),
    }
}
fn assert_bounds(state: &MemorySnapshot) {
    assert!(memory_bytes(&state.entries, MemoryTier::Profile) <= WINDOW_BYTES);
    assert!(memory_bytes(&state.entries, MemoryTier::Active) <= ACTIVE_MEMORY_BYTES);
    assert!(memory_bytes(&state.entries, MemoryTier::Outdated) <= OUTDATED_BYTES);
    assert!(state.entries.len() <= 256);
    assert!(
        state
            .entries
            .iter()
            .filter(|m| m.tier == MemoryTier::Profile)
            .count()
            <= 5
    );
}

#[test]
fn two_hundred_inserts_demote_then_evict_without_losing_recently_used_fact() {
    let now = now_ms();
    let mut state = MemorySnapshot::default();
    let mut demoted = false;
    let mut evicted = false;
    for i in 0..200 {
        let text = format!(
            "项目{i:03}每周整理一次，保留原始记录与核对清单，不删除未经确认的资料。{}。",
            "待核对资料".repeat(6)
        );
        state
            .entries
            .push(fact(i, text, now - 20 * 86400000 + i as i64 * 60000));
        if i == 1 {
            // This fact was actually recalled in the trace; creation remains old.
            state.entries[0].last_accessed_at_ms = now;
            state.entries[0].usage.recall_count = 1;
        }
        let before = state.entries.len();
        enforce_capacity(&mut state);
        demoted |= state.entries.iter().any(|m| m.tier == MemoryTier::Outdated);
        evicted |= state.entries.len() < before;
        assert_bounds(&state);
        assert_eq!(
            state
                .entries
                .iter()
                .find(|m| m.id == "fact-000")
                .unwrap()
                .tier,
            MemoryTier::Active
        );
        assert_eq!(
            state
                .entries
                .iter()
                .find(|m| m.id == format!("fact-{i:03}"))
                .unwrap()
                .tier,
            MemoryTier::Active
        );
    }
    assert!(demoted && evicted);
    assert!(!state.entries.iter().any(|m| m.id == "fact-001"));
    assert!(state
        .entries
        .iter()
        .filter(|m| m.tier == MemoryTier::Outdated)
        .all(|m| m.usage.cold_since_ms.is_some()));
}

#[test]
fn one_hundred_identity_assertions_remain_bounded_until_semantic_dream_review() {
    let now = now_ms();
    let mut state = MemorySnapshot::default();
    for generation in 0..20 {
        for (field, text) in [
            format!("我叫用户{generation}"),
            format!(
                "我的性别是{}",
                if generation % 2 == 0 {
                    "女性"
                } else {
                    "男性"
                }
            ),
            format!("我的职业是第{generation}研究所工程师"),
            format!("我住在第{generation}街区"),
            format!(
                "我的性格{}",
                if generation % 2 == 0 {
                    "内向"
                } else {
                    "开朗"
                }
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let i = generation * 5 + field;
            state.entries.push(fact(i, text, now + i as i64));
            rules().unwrap().reconcile(&mut state);
            enforce_capacity(&mut state);
            assert_bounds(&state);
            assert!(state.entries.iter().all(|m| m.tier != MemoryTier::Profile));
        }
    }
    assert!(state.entries.iter().all(|m| m.tier != MemoryTier::Profile));
    assert_bounds(&state);
}

#[test]
fn decay_uses_global_access_age_and_promotion_alone_does_not_protect_cold_entry() {
    let now = now_ms();
    let mut state = MemorySnapshot::default();
    for i in 0..12 {
        let mut item = fact(
            i,
            "可延续的旧任务资料".repeat(45),
            now - (20 - i) as i64 * 86400000,
        );
        item.tier = MemoryTier::Outdated;
        item.usage.cold_since_ms = Some(now - 8 * 86400000);
        state.entries.push(item);
    }
    state.entries[0].usage.last_promoted_at_ms = Some(now - 86400000);
    state.entries[1].last_accessed_at_ms = now - 86400000;
    enforce_capacity(&mut state);
    assert_bounds(&state);
    assert!(!state.entries.iter().any(|m| m.id == "fact-000"));
    assert!(state.entries.iter().any(|m| m.id == "fact-001"));
    assert!(!state.entries.iter().any(|m| m.id == "fact-002"));
    // No pressure: a 20-day unused cold fact remains searchable (not a TTL).
    let mut item = fact(100, "去年旅行的注意事项".into(), now - 20 * 86400000);
    item.tier = MemoryTier::Outdated;
    let mut small = MemorySnapshot {
        entries: vec![item],
        ..Default::default()
    };
    enforce_capacity(&mut small);
    assert_eq!(small.entries.len(), 1);
}

#[test]
fn similar_fragments_are_compacted_only_after_support_review_and_retain_sources() {
    let state = MemorySnapshot {
        entries: vec![
            fact(0, "我每周三参加游泳训练".into(), 1),
            fact(1, "每到周三我都会去游泳练习".into(), 2),
        ],
        ..Default::default()
    };
    let before = memory_bytes(&state.entries, MemoryTier::Active);
    let next = support::compact(&state, &["fact-000", "fact-001"], "用户每周三游泳", true).unwrap();
    assert!(memory_bytes(&next.entries, MemoryTier::Active) < before);
    assert_eq!(
        next.entries
            .iter()
            .filter(|m| m.superseded_by.is_some())
            .count(),
        2
    );
    assert!(support::compact(&state, &["fact-000", "fact-001"], "用户每周三跑步", false).is_err());
}

#[test]
fn active_capacity_is_bytes_not_forty_entries() {
    let mut short = MemorySnapshot {
        entries: (0..80)
            .map(|i| fact(i, format!("资料{i:03}存书柜"), i as i64))
            .collect(),
        ..Default::default()
    };
    assert!(memory_bytes(&short.entries, MemoryTier::Active) < ACTIVE_MEMORY_BYTES);
    enforce_capacity(&mut short);
    assert_eq!(short.entries.len(), 80);
    assert!(short.entries.iter().all(|m| m.tier == MemoryTier::Active));

    let mut long = MemorySnapshot {
        entries: (0..3)
            .map(|i| fact(i, format!("{i}{}", "资料".repeat(170)), i as i64))
            .collect(),
        ..Default::default()
    };
    enforce_capacity(&mut long);
    assert_eq!(long.entries.len(), 3);
    assert_eq!(
        long.entries
            .iter()
            .filter(|m| m.tier == MemoryTier::Active)
            .count(),
        2
    );
    assert_bounds(&long);
}

#[test]
fn active_two_kib_boundary_counts_utf8_and_separator_without_changing_profile() {
    let mut state = MemorySnapshot {
        entries: vec![fact(0, format!("{}ab", "中".repeat(681)), 1)],
        ..Default::default()
    };
    assert_eq!(memory_bytes(&state.entries, MemoryTier::Active), 2046);
    state.entries.push(fact(1, "x".into(), 2));
    enforce_capacity(&mut state);
    assert_eq!(memory_bytes(&state.entries, MemoryTier::Active), 2048);
    state.entries.push(fact(2, "y".into(), 3));
    enforce_capacity(&mut state);
    assert_eq!(
        state
            .entries
            .iter()
            .find(|m| m.id == "fact-000")
            .unwrap()
            .tier,
        MemoryTier::Outdated
    );
    assert_eq!(memory_bytes(&state.entries, MemoryTier::Active), 4);
    assert_eq!(
        state
            .entries
            .iter()
            .find(|m| m.id == "fact-000")
            .unwrap()
            .text
            .len(),
        2045
    );
    let mut profile = fact(3, "p".repeat(3000), 4);
    profile.tier = MemoryTier::Profile;
    state.entries.push(profile);
    enforce_capacity(&mut state);
    assert_eq!(
        state
            .entries
            .iter()
            .find(|m| m.id == "fact-003")
            .unwrap()
            .tier,
        MemoryTier::Profile
    );
}

#[tokio::test]
async fn v3_database_migrates_active_to_two_kib_once_and_preserves_cold_facts() {
    use agent_session_service::store::Store;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v3.sqlite");
    {
        let c = rusqlite::Connection::open(&path).unwrap();
        c.execute_batch(
            &include_str!("../evaluation/schema_v5.sql")
                .replace(" document_json TEXT NOT NULL DEFAULT '{}',\n", ""),
        )
        .unwrap();
        c.execute_batch("PRAGMA user_version=3; INSERT INTO private_state(owner_id,home_id,agent_id,revision) VALUES('o','h','a',7);").unwrap();
        for i in 0..4 {
            c.execute("INSERT INTO private_memories(owner_id,home_id,agent_id,id,text,tier,created_at_ms,updated_at_ms,last_accessed_at_ms,source_thread_id,source_turn_id,user_asserted,evidence) VALUES('o','h','a',?1,?2,'active',?3,?3,?3,'t','turn',1,?2)", rusqlite::params![format!("m{i}"), "中".repeat(341), i]).unwrap();
        }
    }
    let scope = Scope {
        owner_id: "o".into(),
        home_id: "h".into(),
        agent_id: "a".into(),
        thread_id: "t".into(),
    };
    let store = Store::open(&path).await.unwrap();
    let state = store.private(scope.clone()).await.unwrap();
    assert_eq!(memory_bytes(&state.entries, MemoryTier::Active), 2048);
    assert_eq!(state.entries.len(), 4);
    assert_eq!(
        state
            .entries
            .iter()
            .filter(|e| e.tier == MemoryTier::Active)
            .map(|e| e.id.as_str())
            .collect::<std::collections::BTreeSet<_>>(),
        ["m2", "m3"].into_iter().collect()
    );
    assert!(state
        .entries
        .iter()
        .filter(|e| e.tier == MemoryTier::Outdated)
        .all(|e| e.usage.cold_since_ms.is_some()));
    let revision = state.revision;
    drop(store);
    let reopened = Store::open(&path).await.unwrap();
    assert_eq!(reopened.private(scope).await.unwrap().revision, revision);
    let c = rusqlite::Connection::open(path).unwrap();
    assert_eq!(
        c.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        9
    );
}
