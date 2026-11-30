use agent_session_service::{contract::*, memory, retrieval};

fn item(id: &str, text: &str, count: u64, last: i64) -> MemoryEntry {
    MemoryEntry {
        id: id.into(),
        text: text.into(),
        kind: MemoryKind::Memory,
        created_at_ms: 1,
        updated_at_ms: 1,
        last_accessed_at_ms: last,
        source_thread_id: "source".into(),
        source_turn_id: "turn".into(),
        evidence: text.into(),
        user_asserted: true,
        usage: MemoryUsage {
            access_count: count,
            ..Default::default()
        },
    }
}

#[test]
fn recall_combines_twenty_lexical_and_ten_distinct_usage_candidates() {
    let entries = (0..50)
        .map(|n| {
            item(
                &format!("m{n:02}"),
                if n < 25 {
                    "bicycle receipt location"
                } else {
                    "unrelated music preference"
                },
                if n >= 25 { 100 } else { 1 },
                1,
            )
        })
        .collect::<Vec<_>>();
    let candidates = retrieval::candidates("bicycle receipt", &entries, 1);
    assert_eq!(candidates.len(), 30);
    assert_eq!(
        candidates
            .iter()
            .filter(|m| m.text.contains("bicycle"))
            .count(),
        20
    );
    let unique = candidates
        .iter()
        .map(|m| &m.id)
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(unique.len(), 30);
}

#[test]
fn capacity_is_two_hundred_memories_not_a_two_kib_window() {
    let mut snapshot = MemorySnapshot {
        entries: (0..201)
            .map(|n| item(&format!("m{n:03}"), &"内容".repeat(40), n + 1, 1))
            .collect(),
        ..Default::default()
    };
    memory::enforce_at(&mut snapshot, 1);
    assert_eq!(snapshot.entries.len(), MEMORY_ITEMS);
    assert!(!snapshot.entries.iter().any(|m| m.id == "m000"));
    assert!(snapshot.entries.iter().map(|m| m.text.len()).sum::<usize>() > 2048);
}

#[test]
fn corpus_wide_metadata_words_cannot_create_a_fallback_answer() {
    let entries = (0..200)
        .map(|n| {
            item(
                &format!("m{n}"),
                &format!("资料编号 {n} 归档说明保存在文档袋"),
                1,
                1,
            )
        })
        .collect::<Vec<_>>();
    assert!(retrieval::rank("我的保险合同编号是什么", &entries, true, 1, 5).is_empty());
    // A distinguishing entity remains retrievable in the same large corpus.
    let mut entries = entries;
    entries[10].text = "用户保险合同编号 AX876".into();
    let result = retrieval::rank("保险合同编号", &entries, true, 1, 5);
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].id, "m10");
}

#[test]
fn score_capacity_matches_full_order_after_hundreds_of_writes() {
    let now = 200 * 86_400_000;
    let all = (0..350)
        .map(|i| {
            item(
                &format!("m{i:03}"),
                &format!("独立事实编号{i}"),
                (i % 17) + 1,
                now - (i % 60) as i64 * 86_400_000,
            )
        })
        .collect::<Vec<_>>();
    let mut expected = all.clone();
    expected.sort_by(|a, b| memory::compare(b, a, now));
    expected.truncate(200);
    expected.sort_by(|a, b| a.id.cmp(&b.id));
    let mut snapshot = MemorySnapshot::default();
    for entry in all {
        snapshot.entries.push(entry);
        memory::enforce_at(&mut snapshot, now);
        assert!(snapshot.entries.len() <= 200);
    }
    assert_eq!(snapshot.entries, expected);
}

#[test]
fn shared_subject_prefix_is_not_an_anchor_for_destructive_cleanup() {
    let entries = vec![
        item("a", "用户过敏信息是花生", 1, 1),
        item("b", "用户相机存放在书房", 1, 1),
    ];
    assert!(!retrieval::has_partition_anchor(
        "用户相机资料",
        &entries,
        0
    ));
    assert!(retrieval::has_partition_anchor("用户相机资料", &entries, 1));
}
