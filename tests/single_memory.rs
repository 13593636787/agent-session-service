use agent_session_service::{contract::*, memory, retrieval};

fn item(id: &str, text: &str, count: u64, last: i64) -> MemoryEntry {
    MemoryEntry {
        id: id.into(),
        text: text.into(),
        kind: MemoryKind::Memory,
        created_at_ms: 1,
        create_time: "1970/01/01".into(),
        validity_date: String::new(),
        updated_at_ms: 1,
        last_accessed_at_ms: last,
        source_thread_id: "source".into(),
        source_turn_id: "turn".into(),
        evidence: text.into(),
        user_asserted: true,
        recall_triggers: vec![],
        usage: MemoryUsage {
            access_count: count,
            ..Default::default()
        },
    }
}

#[test]
fn trigger_bm25_recalls_a_fact_without_a_body_keyword_match() {
    let mut diabetes = item("health", "用户有糖尿病", 1, 1);
    diabetes.recall_triggers = vec!["饮食".into(), "控糖".into(), "血糖".into()];
    let entries = vec![diabetes, item("music", "用户喜欢民谣音乐", 20, 1)];
    let candidates = retrieval::candidates("给我推荐一些饮食", &entries, 1);
    assert_eq!(candidates.first().map(|m| m.id.as_str()), Some("health"));
}

#[test]
fn bm25f_uses_one_document_frequency_across_both_fields() {
    let mut trigger_only = item("trigger", "用户有糖尿病", 1, 1);
    trigger_only.recall_triggers = vec!["饮食".into()];
    let mut body_and_trigger = item("both", "用户的饮食需要控糖", 1, 1);
    body_and_trigger.recall_triggers = vec!["饮食".into()];
    let scores = retrieval::bm25f_scores("饮食", &[trigger_only, body_and_trigger]);
    assert!(scores[1] > scores[0]);
    assert!(scores.iter().all(|score| score.is_finite()));
}

#[test]
fn bm25f_normalizes_fields_before_combining_without_max_normalization() {
    let mut short = item("short", "用户有糖尿病", 1, 1);
    short.recall_triggers = vec!["饮食".into()];
    let mut long = item(
        "long",
        "用户有糖尿病以及其他健康信息和长期生活习惯记录",
        1,
        1,
    );
    long.recall_triggers = vec!["饮食".into()];
    let scores = retrieval::bm25f_scores("饮食", &[short, long]);
    assert!(scores[0] > 0.0);
    assert!(scores[1] > 0.0);
}

#[test]
fn bm25f_supports_trigger_only_recall_without_a_body_keyword_match() {
    let mut diabetes = item("health", "用户有糖尿病", 1, 1);
    diabetes.recall_triggers = vec!["饮食", "控糖", "血糖"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let scores = retrieval::bm25f_scores("推荐饮食", &[diabetes]);
    assert!(scores[0] > 0.0);
}

#[test]
fn trigger_sanitization_keeps_only_terms_absent_from_memory_text() {
    let got = retrieval::sanitize_triggers(
        "用户有糖尿病",
        &[
            "糖尿病".into(),
            "用户".into(),
            "饮食".into(),
            "血糖".into(),
            "血糖".into(),
        ],
    );
    assert_eq!(got, vec!["饮食", "血糖"]);
}

#[test]
fn trigger_sanitization_no_longer_uses_a_generic_word_blacklist() {
    let got = retrieval::sanitize_triggers("用户有糖尿病", &["这个".into(), "user".into()]);
    assert_eq!(got, vec!["这个", "user"]);
}

#[test]
fn trigger_absence_check_is_case_insensitive() {
    let got = retrieval::sanitize_triggers("用户喜欢吃 FOLK 音乐", &["folk".into(), "民谣".into()]);
    assert_eq!(got, vec!["民谣"]);
}

#[test]
fn usage_score_has_a_time_floor_and_frequency_saturation() {
    let mut recent = item("recent", "事实", 1, 1);
    let mut old = recent.clone();
    old.id = "old".into();
    old.last_accessed_at_ms = 180 * 86_400_000;
    let now = 180 * 86_400_000;
    let floor = memory::score(&old, now + 365 * 86_400_000);
    assert!(floor >= 0.25);
    recent.usage.access_count = 10_000;
    let high = memory::score(&recent, now);
    assert!(high < 4.1);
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
