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
        namespace: String::new(),
        memory_key: String::new(),
        row_revision: 1,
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
fn usage_score_has_smooth_decay_baseline_and_frequency_saturation() {
    let mut recent = item("recent", "事实", 1, 1);
    let mut old = recent.clone();
    old.id = "old".into();
    old.last_accessed_at_ms = 180 * 86_400_000;
    let now = 180 * 86_400_000;
    let at_60d = memory::score(&old, now + 60 * 86_400_000);
    let at_180d = memory::score(&old, now + 180 * 86_400_000);
    let at_365d = memory::score(&old, now + 365 * 86_400_000);
    assert!(at_60d > at_180d);
    assert!(at_180d > at_365d);
    assert!(at_365d > memory::SCORE_BASELINE);
    recent.last_accessed_at_ms = now;
    recent.usage.access_count = 10_000;
    let high = memory::score(&recent, now);
    assert!(high <= memory::SCORE_MAX + 1e-9);
    assert!(high > 1.99);

    let mut confirmed = old.clone();
    confirmed.usage.last_confirmed_at_ms = Some(now + 180 * 86_400_000);
    assert!(memory::score(&confirmed, now + 180 * 86_400_000) >= 0.99);
}

#[test]
fn recall_combines_twelve_lexical_and_capped_three_usage_candidates() {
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
    assert_eq!(candidates.len(), 15);
    assert_eq!(
        candidates
            .iter()
            .filter(|m| m.text.contains("bicycle"))
            .count(),
        12
    );
    let unique = candidates
        .iter()
        .map(|m| &m.id)
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(unique.len(), 15);

    let zero_lexical = retrieval::candidates("quantum astronaut", &entries, 1);
    assert_eq!(zero_lexical.len(), 3);
}

#[test]
fn capacity_has_no_two_hundred_item_truncation_cap() {
    let mut snapshot = MemorySnapshot {
        entries: (0..250)
            .map(|n| item(&format!("m{n:03}"), &"内容".repeat(40), n + 1, 1))
            .collect(),
        ..Default::default()
    };
    memory::enforce_at(&mut snapshot, 1);
    assert_eq!(snapshot.entries.len(), 250);
    assert!(snapshot.entries.iter().any(|m| m.id == "m000"));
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
    let mut entries = entries;
    entries[10].text = "用户保险合同编号 AX876".into();
    let result = retrieval::rank("保险合同编号", &entries, true, 1, 5);
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].id, "m10");
}

#[test]
fn hundreds_of_writes_are_all_retained_in_deterministic_id_order() {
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
    expected.sort_by(|a, b| a.id.cmp(&b.id));
    let mut snapshot = MemorySnapshot::default();
    for entry in all {
        snapshot.entries.push(entry);
        memory::enforce_at(&mut snapshot, now);
    }
    assert_eq!(snapshot.entries.len(), 350);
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

#[test]
fn retention_tier_ranks_allergy_and_fresh_memories_without_truncating() {
    let now = 200 * 86_400_000;
    let mut snapshot = MemorySnapshot::default();
    for i in 0..200 {
        snapshot.entries.push(item(
            &format!("hot_{i:03}"),
            &format!("普通日常偏好编号{i}"),
            50,
            now - 10 * 86_400_000,
        ));
    }
    let mut allergy = item("allergy_old", "女儿对花生严重过敏", 1, now - 180 * 86_400_000);
    allergy.created_at_ms = now - 180 * 86_400_000;
    let mut brand_new = item("brand_new", "刚买的新咖啡机型号是飞利浦5400", 1, now);
    brand_new.created_at_ms = now;
    assert!(memory::retention_tier(&allergy, now) > memory::retention_tier(&brand_new, now));
    assert!(memory::retention_tier(&brand_new, now) > memory::retention_tier(&snapshot.entries[0], now));
    snapshot.entries.push(allergy);
    snapshot.entries.push(brand_new);

    memory::enforce_at(&mut snapshot, now);
    assert_eq!(snapshot.entries.len(), 202);
    assert!(snapshot.entries.iter().any(|m| m.id == "allergy_old"));
    assert!(snapshot.entries.iter().any(|m| m.id == "brand_new"));
}

#[test]
fn bounded_multiplicative_fallback_prevents_hot_trigger_override_and_max_decay_jitter() {
    let now = 200 * 86_400_000;
    let mut entries = (0..18)
        .map(|i| item(&format!("pad_{i}"), &format!("常规家庭记录第{i}条"), 1, now - 90 * 86_400_000))
        .collect::<Vec<_>>();
    let cold_body = item("cold_body", "用户住在杭州西湖区文三路", 1, now - 180 * 86_400_000);
    let mut hot_trigger = item("hot_trigger", "用户周末喜欢去西湖骑行", 100, now);
    hot_trigger.recall_triggers = vec!["杭州".into()];
    entries.push(cold_body);
    entries.push(hot_trigger);

    let ranked = retrieval::rank("杭州", &entries, true, now, 5);
    assert_eq!(ranked[0].id, "cold_body");

    let mut jitter_entries = entries.clone();
    let mut noisy_hot = item("noisy_hot", "无关记录提到一点点东西", 10_000, now);
    noisy_hot.recall_triggers = vec!["杭州".into()];
    jitter_entries.push(noisy_hot);
    let ranked_with_noisy = retrieval::rank("杭州", &jitter_entries, true, now, 5);
    assert_eq!(ranked_with_noisy[0].id, "cold_body");
}

#[test]
fn sanitize_triggers_splits_delimiter_packed_items_and_deduplicates() {
    let text = "Ich hole jedes Wochenende morgens Vollkorn-Sauerteigbrot beim Eckbäcker.";
    let sanitized = retrieval::sanitize_triggers(
        text,
        &[
            "Brot,Einkauf,Wochenende,Morgen,Bäckerei".into(),
            "Frühstück；Gebäck、Einkauf".into(),
        ],
    );
    assert_eq!(
        sanitized,
        vec!["Einkauf", "Bäckerei", "Frühstück", "Gebäck"]
    );
}

#[test]
fn partial_retraction_guard_rejects_whole_delete_and_allows_single_fact_delete() {
    use agent_session_service::{lifecycle::admit_extraction, shared::Policy};
    use serde_json::json;

    let policy = Policy::defaults().unwrap();
    let make_snap = |user_msg: &str, lang: &str, existing_text: &str| {
        let mut entry = item("m_old", existing_text, 1, 1000);
        entry.recall_triggers = vec!["hobby".into()];
        let private = MemorySnapshot {
            revision: 1,
            entries: vec![entry],
            ..Default::default()
        };
        JobSnapshot {
            dream: Default::default(),
            job: Job {
                id: 1,
                message_seq: 1,
                scope: Scope {
                    owner_id: "usr:test".into(),
                    home_id: "home:test".into(),
                    thread_id: "t1".into(),
                    agent_id: "uclaw".into(),
                },
                turn_id: "turn1".into(),
                kind: "memory".into(),
                generation: 1,
                attempts: 1,
            },
            turn: Turn {
                turn_id: "turn1".into(),
                completed_at_ms: 1000,
                messages: vec![Message {
                    seq: 1,
                    memory_extracted: false,
                    created_at_ms: 1000,
                    input: MessageInput {
                        message_id: "m1".into(),
                        turn_id: "turn1".into(),
                        ordinal: 0,
                        role: Role::User,
                        content: user_msg.into(),
                        lang: lang.into(),
                    },
                }],
            },
            recent_turns: vec![],
            summary: Summary::default(),
            shared: vec![],
            private,
        }
    };

    let compound_cases = [
        ("时间太紧了，油画班我已经退掉了，不学油画了。", "zh-Hans", "用户平时周末练习油画，自学德语"),
        ("I completely gave up restoring vintage watches.", "en", "User restores vintage watches and practices calligraphy in free time"),
        ("Ich sammle keine Schallplatten mehr.", "de", "Benutzer schnitzt Holzfiguren und sammelt alte Schallplatten."),
        ("J'ai arrêté l'apiculture définitivement.", "fr", "L'utilisateur pratique l'apiculture amateur et restaure des vélos anciens."),
        ("Ho venduto tutti i modellini di treni.", "it", "L'utente costruisce modellini di treni e studia astronomia nel tempo libero."),
        ("Vendí el acordeón y dejé de tocarlo.", "es", "Usuario toca el acordeón por las noches y traduce poesía portuguesa."),
    ];
    for (msg, lang, old_text) in compound_cases {
        let snap = make_snap(msg, lang, old_text);
        let del_res = admit_extraction(
            &snap,
            json!({"private":[{"operation":"delete","target_ids":["m_old"],"text":"","recall_triggers":[],"validity_date":"","evidence":msg}]}),
            &policy,
        );
        assert!(del_res.is_err(), "partial retraction delete must be rejected for {lang}");

        let empty_upd_res = admit_extraction(
            &snap,
            json!({"private":[{"operation":"update","target_ids":["m_old"],"text":"","recall_triggers":[],"validity_date":"","evidence":msg}]}),
            &policy,
        );
        assert!(empty_upd_res.is_err(), "partial retraction empty update must be rejected for {lang}");
    }

    let forget_partial_snap = make_snap(
        "请忘掉我报名周末油画班的计划。",
        "zh-Hans",
        "用户打算报一个周末油画班，平时夜里也常喝浓茶",
    );
    let forget_upd = admit_extraction(
        &forget_partial_snap,
        json!({"private":[{"operation":"update","target_ids":["m_old"],"text":"用户平时夜里常喝浓茶","recall_triggers":["茶饮","晚间","饮品"],"validity_date":"","evidence":"请忘掉我报名周末油画班的计划"}]}),
        &policy,
    )
    .unwrap();
    assert_eq!(forget_upd.private.as_ref().unwrap().entries.len(), 1);
    assert!(forget_upd.private.as_ref().unwrap().entries[0].text.contains("浓茶"));

    let single_snap = make_snap(
        "The neighborhood bike repair co-op shut down, so I stopped volunteering there on Tuesdays.",
        "en",
        "Every Tuesday at 6 PM user volunteers at the neighborhood bike repair co-op",
    );
    let single_del = admit_extraction(
        &single_snap,
        json!({"private":[{"operation":"delete","target_ids":["m_old"],"text":"","recall_triggers":[],"validity_date":"","evidence":"stopped volunteering there on Tuesdays"}]}),
        &policy,
    )
    .unwrap();
    assert!(single_del.private.as_ref().unwrap().entries.is_empty());
}

#[test]
fn update_inherits_previous_triggers_across_single_multi_partial_existing_and_detachment() {
    use agent_session_service::{lifecycle::admit_extraction, shared::Policy};
    use serde_json::json;

    let policy = Policy::defaults().unwrap();
    let make_snap = |user_msg: &str, lang: &str, entries: Vec<MemoryEntry>| JobSnapshot {
        dream: Default::default(),
        job: Job {
            id: 1,
            message_seq: 1,
            scope: Scope {
                owner_id: "usr:test".into(),
                home_id: "home:test".into(),
                thread_id: "t1".into(),
                agent_id: "uclaw".into(),
            },
            turn_id: "turn1".into(),
            kind: "memory".into(),
            generation: 1,
            attempts: 1,
        },
        turn: Turn {
            turn_id: "turn1".into(),
            completed_at_ms: 2000,
            messages: vec![Message {
                seq: 1,
                memory_extracted: false,
                created_at_ms: 2000,
                input: MessageInput {
                    message_id: "m1".into(),
                    turn_id: "turn1".into(),
                    ordinal: 0,
                    role: Role::User,
                    content: user_msg.into(),
                    lang: lang.into(),
                },
            }],
        },
        recent_turns: vec![],
        summary: Summary::default(),
        shared: vec![],
        private: MemorySnapshot {
            revision: 1,
            entries,
            ..Default::default()
        },
    };

    let mut es_entry = item(
        "m_es",
        "Me llamo Diego Navarro, soy diseñador industrial y vivo en Valencia.",
        2,
        1000,
    );
    es_entry.recall_triggers = vec!["nombre".into(), "profesión".into(), "ubicación".into()];
    let snap_single = make_snap("Me mudé a Sevilla.", "es", vec![es_entry]);
    let res_single = admit_extraction(
        &snap_single,
        json!({"private":[{"operation":"update","target_ids":["m_es"],"text":"Me llamo Diego Navarro, soy diseñador industrial y vivo en Sevilla.","recall_triggers":["Sevilla"],"validity_date":"","evidence":"Me mudé a Sevilla."}]}),
        &policy,
    )
    .unwrap();
    let updated_es = &res_single.private.as_ref().unwrap().entries[0];
    assert_eq!(
        updated_es.recall_triggers,
        vec!["nombre", "profesión", "ubicación"]
    );

    let mut e1 = item("m_1", "用户住杭州", 2, 1000);
    e1.recall_triggers = vec!["城市".into(), "居住".into()];
    let mut e2 = item("m_2", "用户是软件工程师", 2, 1000);
    e2.recall_triggers = vec!["职业".into(), "工作".into()];
    let snap_multi = make_snap("我在杭州做软件工程师，刚搬到西湖区。", "zh-Hans", vec![e1, e2]);
    let res_multi = admit_extraction(
        &snap_multi,
        json!({"private":[{"operation":"update","target_ids":["m_1","m_2"],"text":"用户住杭州西湖区，是软件工程师","recall_triggers":[],"validity_date":"","evidence":"我在杭州做软件工程师，刚搬到西湖区。"}]}),
        &policy,
    )
    .unwrap();
    let merged_multi = &res_multi.private.as_ref().unwrap().entries[0];
    assert_eq!(
        merged_multi.recall_triggers,
        vec!["城市", "居住", "职业", "工作"]
    );

    let mut partial = item("m_part", "用户平时周末练习油画，自学德语", 2, 1000);
    partial.recall_triggers = vec!["油画班".into(), "绘画".into(), "外语".into(), "学习".into()];
    let snap_partial = make_snap("时间太紧了，油画班我已经退掉了，不学油画了。", "zh-Hans", vec![partial]);
    let res_partial = admit_extraction(
        &snap_partial,
        json!({"private":[{"operation":"update","target_ids":["m_part"],"text":"用户平时周末自学德语","recall_triggers":[],"validity_date":"","evidence":"油画班我已经退掉了"}]}),
        &policy,
    )
    .unwrap();
    let upd_partial = &res_partial.private.as_ref().unwrap().entries[0];
    assert!(!upd_partial.recall_triggers.iter().any(|t| t.contains("油画")));
    assert!(upd_partial.recall_triggers.contains(&"外语".to_owned()));
    assert!(upd_partial.recall_triggers.contains(&"学习".to_owned()));

    let mut src = item("m_src", "用户喜欢喝浅烘咖啡", 1, 1000);
    src.recall_triggers = vec!["手冲".into()];
    let mut dst = item("m_dst", "用户喜欢喝深烘咖啡", 3, 1500);
    dst.recall_triggers = vec!["饮品".into(), "早晨".into()];
    let snap_existing = make_snap("我其实喜欢喝深烘咖啡。", "zh-Hans", vec![src, dst]);
    let res_existing = admit_extraction(
        &snap_existing,
        json!({"private":[{"operation":"update","target_ids":["m_src"],"text":"用户喜欢喝深烘咖啡","recall_triggers":[],"validity_date":"","evidence":"我其实喜欢喝深烘咖啡。"}]}),
        &policy,
    )
    .unwrap();
    let kept_dst = res_existing
        .private
        .as_ref()
        .unwrap()
        .entries
        .iter()
        .find(|e| e.id == "m_dst")
        .unwrap();
    assert_eq!(kept_dst.recall_triggers, vec!["手冲", "饮品", "早晨"]);

    let mut perm = item("m_perm", "家里养了一只叫团子的橘猫", 2, 1000);
    perm.recall_triggers = vec!["宠物".into(), "猫咪".into()];
    let snap_detach = make_snap("明天要带团子去打疫苗。", "zh-Hans", vec![perm]);
    let res_detach = admit_extraction(
        &snap_detach,
        json!({"private":[{"operation":"update","target_ids":["m_perm"],"text":"明天要带团子去打疫苗","recall_triggers":[],"validity_date":"2099/12/31","evidence":"明天要带团子去打疫苗。"}]}),
        &policy,
    )
    .unwrap();
    let entries_detach = &res_detach.private.as_ref().unwrap().entries;
    assert_eq!(entries_detach.len(), 2);
    let temp = entries_detach.iter().find(|e| !e.validity_date.is_empty()).unwrap();
    assert!(temp.recall_triggers.is_empty());
}
