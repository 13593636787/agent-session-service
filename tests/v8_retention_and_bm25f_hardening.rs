use agent_session_service::{
    contract::{
        MaintenanceUpdate, MemoryEntry, MemoryKind, MemorySnapshot, MemoryUsage, MessageInput,
        Role, Scope,
    },
    error::{Error, Result},
    lang::Lang,
    memory,
    model::Model,
    recall::{Recall, RecallConfig},
    retrieval,
    store::Store,
};
use chrono::{NaiveDate, TimeZone};
use serde_json::Value;
use std::{collections::BTreeSet, sync::Arc, time::Duration};

struct FailingRecallModel;

#[async_trait::async_trait]
impl Model for FailingRecallModel {
    async fn complete(&self, _task: &str, _input: Value, _budget: Duration) -> Result<Value> {
        Err(Error::Model)
    }
}

fn local_ms(y: i32, m: u32, d: u32, h: u32) -> i64 {
    let dt = NaiveDate::from_ymd_opt(y, m, d)
        .unwrap()
        .and_hms_opt(h, 0, 0)
        .unwrap();
    chrono::Local
        .from_local_datetime(&dt)
        .earliest()
        .unwrap()
        .timestamp_millis()
}

fn mk_entry(
    id: &str,
    text: &str,
    triggers: &[&str],
    created_ms: i64,
    ev_start: &str,
    ev_end: &str,
    t_kind: &str,
) -> MemoryEntry {
    MemoryEntry {
        id: id.to_owned(),
        text: text.to_owned(),
        kind: MemoryKind::Memory,
        created_at_ms: created_ms,
        create_time: "2026/01/01".to_owned(),
        validity_date: String::new(),
        updated_at_ms: created_ms,
        last_accessed_at_ms: created_ms,
        source_thread_id: "thr-v8".to_owned(),
        source_turn_id: "turn-v8".to_owned(),
        user_asserted: true,
        evidence: text.to_owned(),
        recall_triggers: triggers.iter().map(|s| (*s).to_owned()).collect(),
        usage: MemoryUsage {
            access_count: 1,
            recall_count: 0,
            last_recalled_at_ms: None,
            last_confirmed_at_ms: None,
            last_reviewed_at_ms: None,
            retention_protected: false,
        },
        namespace: String::new(),
        memory_key: String::new(),
        row_revision: 1,
        event_start_ymd: ev_start.to_owned(),
        event_end_ymd: ev_end.to_owned(),
        temporal_kind: t_kind.to_owned(),
    }
}

#[test]
fn burst_flood_210_items_capped_by_tier3_window_preserves_durable_tier2_and_is_path_independent() {
    let now = local_ms(2026, 12, 30, 12);
    let one_year_ago = now - 365 * 86_400_000;
    let one_day_ago = now - 86_400_000;

    let mut all_entries = Vec::new();
    for i in 0..20 {
        let mut m = mk_entry(
            &format!("prot_{i:03}"),
            &format!("用户对海鲜严重过敏记录{i}，必须禁用虾蟹"),
            &[],
            one_year_ago,
            "",
            "",
            "standing",
        );
        m.usage.retention_protected = true;
        all_entries.push(m);
    }
    for i in 0..150 {
        all_entries.push(mk_entry(
            &format!("dur_{i:03}"),
            &format!("用户平时喜欢喝浅烘耶加雪菲咖啡偏好编号{i}"),
            &[],
            one_year_ago + (i as i64) * 1000,
            "",
            "",
            "standing",
        ));
    }
    for i in 0..210 {
        all_entries.push(mk_entry(
            &format!("burst_{i:03}"),
            &format!("2026-12-29 在便利店买了一瓶矿泉水流水记录{i}"),
            &[],
            one_day_ago + (i as i64) * 1000,
            "2026-12-29",
            "2026-12-29",
            "point",
        ));
    }

    let mut batch_snap = MemorySnapshot {
        entries: all_entries.clone(),
        ..Default::default()
    };
    memory::enforce_limit_at(&mut batch_snap, now, 200);
    assert_eq!(batch_snap.entries.len(), 200);

    let kept_prot = batch_snap
        .entries
        .iter()
        .filter(|m| m.id.starts_with("prot_"))
        .count();
    let kept_dur = batch_snap
        .entries
        .iter()
        .filter(|m| m.id.starts_with("dur_"))
        .count();
    let kept_burst = batch_snap
        .entries
        .iter()
        .filter(|m| m.id.starts_with("burst_"))
        .count();
    assert_eq!(kept_prot, 20);
    assert_eq!(kept_dur, 150, "all 150 year-old durable Tier 2 items must survive 2-day burst flood");
    assert_eq!(kept_burst, 30, "fresh burst items must be bounded by TIER3_WINDOW_CAP = 30");

    let mut stream_snap = MemorySnapshot::default();
    for entry in all_entries {
        stream_snap.entries.push(entry);
        memory::enforce_limit_at(&mut stream_snap, now, 200);
    }
    let batch_ids: Vec<&str> = batch_snap.entries.iter().map(|m| m.id.as_str()).collect();
    let stream_ids: Vec<&str> = stream_snap.entries.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(
        batch_ids, stream_ids,
        "enforce_limit_at must satisfy Matroid streaming-vs-batch path independence"
    );

    let mut heavy_t4 = Vec::new();
    for i in 0..180 {
        let mut m = mk_entry(
            &format!("t4_{i:03}"),
            &format!("严重药物过敏记录{i}"),
            &[],
            one_year_ago,
            "",
            "",
            "standing",
        );
        m.usage.retention_protected = true;
        heavy_t4.push(m);
    }
    for i in 0..25 {
        heavy_t4.push(mk_entry(
            &format!("t3_dur_{i:03}"),
            &format!("用户住在上海浦东新区长期地址{i}"),
            &[],
            one_day_ago + (i as i64) * 100,
            "",
            "",
            "standing",
        ));
    }
    for i in 0..25 {
        heavy_t4.push(mk_entry(
            &format!("t3_old_ep_{i:03}"),
            &format!("2022-04-01 在车站买了一份报纸{i}"),
            &[],
            one_day_ago + 50_000 + (i as i64) * 100,
            "2022-04-01",
            "2022-04-01",
            "point",
        ));
    }
    let mut heavy_batch = MemorySnapshot {
        entries: heavy_t4.clone(),
        ..Default::default()
    };
    memory::enforce_limit_at(&mut heavy_batch, now, 200);
    let mut heavy_stream = MemorySnapshot::default();
    for e in heavy_t4 {
        heavy_stream.entries.push(e);
        memory::enforce_limit_at(&mut heavy_stream, now, 200);
    }
    let hb_ids: Vec<&str> = heavy_batch.entries.iter().map(|m| m.id.as_str()).collect();
    let hs_ids: Vec<&str> = heavy_stream.entries.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(
        hb_ids, hs_ids,
        "base_tier tie-breaker in K_eff must preserve path independence even when #Tier4 > 170"
    );
}

#[test]
fn orthogonal_durable_split_keeps_dated_hardware_in_tier2_and_dated_kinship_trivia_in_tier0() {
    let now = local_ms(2026, 12, 30, 12);
    let today = memory::today_for_retention(now);
    let created_60d_ago = now - 60 * 86_400_000;

    let ac_asset = mk_entry(
        "ac_asset",
        "客厅大金空调型号 FTXS35，2022-06-18 安装，保修六年",
        &[],
        created_60d_ago,
        "2022-06-18",
        "2022-06-18",
        "point",
    );
    let kinship_errand = mk_entry(
        "kinship_errand",
        "2025-03-10 老婆去干洗店取了外套",
        &[],
        created_60d_ago,
        "2025-03-10",
        "2025-03-10",
        "point",
    );
    let flight_trivia = mk_entry(
        "flight_trivia",
        "2025-03-10 乘坐 SQ832 航班去新加坡开会",
        &[],
        created_60d_ago,
        "2025-03-10",
        "2025-03-10",
        "point",
    );
    let kinship_profile = mk_entry(
        "kinship_profile",
        "老婆在协和医院担任心内科医生",
        &[],
        created_60d_ago,
        "",
        "",
        "",
    );

    assert_eq!(memory::retention_tier_at(&ac_asset, now, today), 2);
    assert_eq!(memory::retention_tier_at(&kinship_profile, now, today), 2);
    assert_eq!(memory::retention_tier_at(&kinship_errand, now, today), 0);
    assert_eq!(memory::retention_tier_at(&flight_trivia, now, today), 0);
    assert!(
        memory::retention_score(&ac_asset, now, today)
            > memory::retention_score(&kinship_errand, now, today),
        "dated core durable asset must decay with 60d half-life rather than 21d episodic half-life"
    );
}

#[tokio::test]
async fn pure_bm25f_5gate_reinforcement_and_6h_cooldown_and_10slot_touch_batch() {
    let store = Store::open(":memory:").await.unwrap();
    let scope = Scope {
        owner_id: "usr:v8-touch".into(),
        home_id: "home-v8".into(),
        thread_id: "thr-v8".into(),
        agent_id: "uclaw".into(),
    };
    store
        .append(
            scope.clone(),
            MessageInput {
                message_id: "m0".into(),
                turn_id: "t0".into(),
                role: Role::User,
                content: "初始化记忆分区".into(),
                lang: "en".into(),
            },
        )
        .await
        .unwrap();
    let job = store.claim_job_kind("memory").await.unwrap().unwrap();
    let now = local_ms(2026, 12, 30, 12);
    let mut entries = vec![mk_entry(
        "anchor_router",
        "Home MikroTik router RB5009 admin port is 8443 in the study",
        &["network gateway"],
        now - 10 * 86_400_000,
        "",
        "",
        "standing",
    )];
    for i in 0..7 {
        entries.push(mk_entry(
            &format!("weak_router_{i}"),
            &format!("Checked general home status log {i} for router uptime"),
            &[],
            now - 10 * 86_400_000,
            "",
            "",
            "",
        ));
    }
    for i in 0..14 {
        entries.push(mk_entry(
            &format!("pref_noise_{i}"),
            &format!("User prefers organic loose-leaf oolong tea variety {i}"),
            &[],
            now - 5 * 86_400_000,
            "",
            "",
            "standing",
        ));
    }
    store
        .finish_job(
            job,
            MaintenanceUpdate {
                private: Some(MemorySnapshot {
                    entries,
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    let recall = Recall::new(
        store.clone(),
        Arc::new(FailingRecallModel),
        RecallConfig::default(),
    )
    .unwrap();

    let r1 = recall
        .private_memory_with_timeout(
            scope.clone(),
            "What is the MikroTik RB5009 router admin port?",
            Some(0),
        )
        .await
        .unwrap();
    assert_eq!(r1["degraded"], true);
    assert_eq!(r1["access_recorded"], true);
    let r1_mems = r1["memories"].as_array().unwrap();
    assert!(!r1_mems.is_empty());
    assert_eq!(r1_mems[0]["id"], "anchor_router");

    store.flush_touches().await.unwrap();
    let snap1 = store.private(scope.clone()).await.unwrap();
    let anchor1 = snap1
        .entries
        .iter()
        .find(|m| m.id == "anchor_router")
        .unwrap();
    assert_eq!(anchor1.usage.recall_count, 1);
    assert_eq!(anchor1.usage.access_count, 2, "5-gate primary anchor must increment access_count");

    for m in &snap1.entries {
        if m.id.starts_with("weak_router_") && m.usage.recall_count > 0 {
            assert_eq!(
                m.usage.access_count, 1,
                "tail BM25F items must never increment access_count"
            );
        }
    }

    let r2 = recall
        .private_memory_with_timeout(
            scope.clone(),
            "What is the MikroTik RB5009 router admin port?",
            Some(0),
        )
        .await
        .unwrap();
    assert_eq!(r2["access_recorded"], true);
    store.flush_touches().await.unwrap();
    let snap2 = store.private(scope.clone()).await.unwrap();
    let anchor2 = snap2
        .entries
        .iter()
        .find(|m| m.id == "anchor_router")
        .unwrap();
    assert_eq!(anchor2.usage.recall_count, 2);
    assert_eq!(
        anchor2.usage.access_count, 2,
        "6-hour cooldown must block back-to-back pure-BM25F access_count inflation"
    );

    let advice = recall
        .private_memory_with_timeout(
            scope.clone(),
            "Can you recommend a tea gift box for me?",
            Some(0),
        )
        .await
        .unwrap();
    assert_eq!(advice["access_recorded"], true);
    let advice_mems = advice["memories"].as_array().unwrap();
    assert!(advice_mems.len() >= 4);
    store.flush_touches().await.unwrap();
    let snap3 = store.private(scope).await.unwrap();
    for m in &snap3.entries {
        if m.id.starts_with("pref_noise_") && m.usage.recall_count > 0 {
            assert_eq!(
                m.usage.access_count, 1,
                "standing_preference_supplement items must never self-reinforce access_count"
            );
        }
    }
}

#[test]
fn field_separated_primary_df_prevents_trigger_spam_from_killing_rare_text_match() {
    let now = local_ms(2026, 12, 30, 12);
    let mut entries = vec![mk_entry(
        "real_dinner",
        "Celebrated our wedding anniversary dinner at Osteria Mozza",
        &["italian restaurant"],
        now,
        "",
        "",
        "",
    )];
    for i in 0..29 {
        entries.push(mk_entry(
            &format!("spam_{i:02}"),
            &format!("Bought household paper towels pack {i} at supermarket"),
            &["dinner", "weekend"],
            now,
            "",
            "",
            "",
        ));
    }
    let (res, trace) = retrieval::rank_fallback_with_context_trace_for_lang(
        "dinner",
        None,
        &entries,
        now,
        5,
        Some(Lang::En),
    );
    assert_eq!(trace.branch, "current_primary");
    assert_eq!(res.len(), 1, "trigger-spammed 'dinner' (29/30 docs) must damp to 0 while rare text hit survives");
    assert_eq!(res[0].id, "real_dinner");
}

#[test]
fn nickname_expansion_handles_unicode_possessive_and_lowercase_without_common_word_collision() {
    let now = local_ms(2026, 12, 30, 12);
    let mut entries = vec![
        mk_entry(
            "mel_trip",
            "Went backcountry camping with Melanie in Yosemite valley",
            &[],
            now,
            "",
            "",
            "",
        ),
        mk_entry(
            "elo_piano",
            "Practiced classical piano duets with Élodie on Sunday",
            &[],
            now,
            "",
            "",
            "",
        ),
        mk_entry(
            "will_chess",
            "Played blitz chess with William at the community club",
            &[],
            now,
            "",
            "",
            "",
        ),
        mk_entry(
            "carol_garden",
            "Traded heirloom tomato seeds with Caroline",
            &[],
            now,
            "",
            "",
            "",
        ),
    ];
    for i in 0..12 {
        entries.push(mk_entry(
            &format!("pad_{i}"),
            &format!("Routine smart thermostat humidity log {i}"),
            &[],
            now,
            "",
            "",
            "",
        ));
    }

    let (r_poss, _) = retrieval::rank_fallback_with_context_trace_for_lang(
        "what is mel's hobby?",
        None,
        &entries,
        now,
        3,
        Some(Lang::En),
    );
    assert!(!r_poss.is_empty() && r_poss[0].id == "mel_trip");

    let (r_uni, _) = retrieval::rank_fallback_with_context_trace_for_lang(
        "What hobby does Élo have?",
        None,
        &entries,
        now,
        3,
        Some(Lang::En),
    );
    assert!(!r_uni.is_empty() && r_uni[0].id == "elo_piano");

    let (r_bill, _) = retrieval::rank_fallback_with_context_trace_for_lang(
        "how much was my electric bill?",
        None,
        &entries,
        now,
        3,
        Some(Lang::En),
    );
    assert!(
        !r_bill.iter().any(|m| m.id == "will_chess"),
        "common noun 'bill' or modal 'will' must not expand to William"
    );

    let (r_car, _) = retrieval::rank_fallback_with_context_trace_for_lang(
        "where did i park my car?",
        None,
        &entries,
        now,
        3,
        Some(Lang::En),
    );
    assert!(
        !r_car.iter().any(|m| m.id == "carol_garden"),
        "3-letter lowercase noun 'car' must not expand to Caroline"
    );
}

#[test]
fn implicit_context_routing_protects_demonstrative_nouns_blocks_unknown_codes_and_keeps_german_garantie() {
    let now = local_ms(2026, 12, 30, 12);
    let mut entries = vec![
        mk_entry(
            "m_tent",
            "挪客双人露营帐篷收纳在地下室二号储物柜底层",
            &["户外装备"],
            now,
            "",
            "",
            "standing",
        ),
        mk_entry(
            "m_printer",
            "书房兄弟激光打印机 HL-L2375DW 使用 TN-2412 原装碳粉盒，保修两年",
            &["打印耗材"],
            now,
            "",
            "",
            "standing",
        ),
        mk_entry(
            "m_de_washer",
            "Die Miele Waschmaschine im Keller hat fünf Jahre Garantie bis 2029",
            &["Kundendienst"],
            now,
            "",
            "",
            "standing",
        ),
    ];
    for i in 0..20 {
        entries.push(mk_entry(
            &format!("noise_{i}"),
            &format!("客厅温度传感器历史读数记录编号{i}"),
            &[],
            now,
            "",
            "",
            "",
        ));
    }

    let (res_tent, trace_tent) = retrieval::rank_fallback_with_context_trace_for_lang(
        "那个露营帐篷放在哪？",
        Some("书房那台兄弟激光打印机 HL-L2375DW 碳粉快用完了，准备换 TN-2412 碳粉盒"),
        &entries,
        now,
        3,
        Some(Lang::ZhHans),
    );
    assert!(!trace_tent.pronoun_zero_intersection_override);
    assert_eq!(trace_tent.branch, "current_primary");
    assert_eq!(res_tent[0].id, "m_tent");
    assert!(!res_tent.iter().any(|m| m.id == "m_printer"));

    let (res_code, trace_code) = retrieval::rank_fallback_with_context_trace_for_lang(
        "SQ832航班",
        Some("书房那台兄弟激光打印机 HL-L2375DW 碳粉快用完了"),
        &entries,
        now,
        3,
        Some(Lang::ZhHans),
    );
    assert!(
        res_code.is_empty(),
        "unknown standalone flight/model code must not fall back to unrelated context: {trace_code:?}"
    );

    let (res_de, trace_de) = retrieval::rank_fallback_with_context_trace_for_lang(
        "Garantie?",
        Some("Ich prüfe gerade die Miele Waschmaschine im Keller"),
        &entries,
        now,
        3,
        Some(Lang::De),
    );
    assert!(!res_de.is_empty());
    assert_eq!(res_de[0].id, "m_de_washer", "German capitalized noun 'Garantie?' must still allow elliptical context resolution: {trace_de:?}");
}

#[test]
fn temporal_query_mode_regex_and_tiered_date_window_overlap_work_without_today_pollution() {
    let m_enum = retrieval::classify_query_mode("How many camping trips did I take?", Some(Lang::En));
    assert!(m_enum.is_enumeration);

    let m_comp = retrieval::classify_query_mode(
        "Which happened first, the pottery workshop or the road trip?",
        Some(Lang::En),
    );
    assert!(m_comp.is_disjunctive_comparison);
    assert!(m_comp.disjunctive_subqueries.is_some());

    let m_ba = retrieval::classify_query_mode(
        "Did I adopt Max before moving to Seattle?",
        Some(Lang::En),
    );
    assert!(m_ba.is_disjunctive_comparison);
    assert_eq!(
        m_ba.disjunctive_subqueries,
        Some(("I adopt Max".to_owned(), "moving to Seattle".to_owned()))
    );

    let m_routine = retrieval::classify_query_mode(
        "Did I take magnesium before bed?",
        Some(Lang::En),
    );
    assert!(!m_routine.is_disjunctive_comparison);

    let now = local_ms(2026, 12, 30, 12);
    let mut entries = vec![
        mk_entry(
            "dali_range",
            "2026-05-01..2026-05-10 全家在云南大理洱海度假",
            &[],
            now - 100 * 86_400_000,
            "2026-05-01",
            "2026-05-10",
            "range",
        ),
        mk_entry(
            "today_milk",
            "2026-12-30 早上在超市买了一盒鲜牛奶",
            &[],
            now - 3_600_000,
            "2026-12-30",
            "2026-12-30",
            "point",
        ),
    ];
    for i in 0..14 {
        entries.push(mk_entry(
            &format!("pad_{i}"),
            &format!("阳台绿植浇水日常记录第{i}条"),
            &[],
            now - 10 * 86_400_000,
            "",
            "",
            "",
        ));
    }

    let (res_interior, _) = retrieval::rank_fallback_with_context_trace_for_lang(
        "2026年5月5日我在哪个城市？",
        None,
        &entries,
        now,
        5,
        Some(Lang::ZhHans),
    );
    assert!(
        res_interior.iter().any(|m| m.id == "dali_range"),
        "narrow historical date inside multi-day range must match via date window overlap"
    );

    let (res_today, _) = retrieval::rank_fallback_with_context_trace_for_lang(
        "今天家里千兆交换机为什么断网了？",
        None,
        &entries,
        now,
        5,
        Some(Lang::ZhHans),
    );
    assert!(
        !res_today.iter().any(|m| m.id == "today_milk"),
        "'今天' on a zero-overlap technical query must not pull unrelated same-day milk memory"
    );
}

#[test]
fn explicit_entity_2hop_bridges_gift_to_storage_without_false_room_hop() {
    let now = local_ms(2026, 12, 30, 12);
    let mut entries = vec![
        mk_entry(
            "gift_leica",
            "姐姐送了我一台徕卡 Q3 相机作为生日礼物",
            &[],
            now,
            "",
            "",
            "",
        ),
        mk_entry(
            "leica_box",
            "徕卡 Q3 平时锁在次卧防潮箱第二层",
            &[],
            now,
            "",
            "",
            "standing",
        ),
        mk_entry(
            "study_printer",
            "书房激光打印机必须使用原装碳粉盒",
            &[],
            now,
            "",
            "",
            "standing",
        ),
        mk_entry(
            "study_plant",
            "书房窗台摆了一盆虎皮兰绿植",
            &[],
            now,
            "",
            "",
            "",
        ),
    ];
    for i in 0..12 {
        entries.push(mk_entry(
            &format!("pad_{i}"),
            &format!("厨房净水器滤芯状态周报记录{i}"),
            &[],
            now,
            "",
            "",
            "",
        ));
    }

    let (res_hop, trace_hop) = retrieval::rank_fallback_with_context_trace_for_lang(
        "姐姐送的生日礼物现在放在哪？",
        None,
        &entries,
        now,
        6,
        Some(Lang::ZhHans),
    );
    let ids_hop: BTreeSet<&str> = res_hop.iter().map(|m| m.id.as_str()).collect();
    assert!(ids_hop.contains("gift_leica"));
    assert!(
        ids_hop.contains("leica_box"),
        "Top-1 explicit entity 'Q3'/'徕卡' must bridge to storage location: {trace_hop:?}"
    );
    assert!(trace_hop.hop2_triggered);

    let (res_single, trace_single) = retrieval::rank_fallback_with_context_trace_for_lang(
        "激光打印机用什么碳粉盒？",
        None,
        &entries,
        now,
        6,
        Some(Lang::ZhHans),
    );
    assert_eq!(res_single[0].id, "study_printer");
    assert!(
        !res_single.iter().any(|m| m.id == "study_plant"),
        "single-fact query must not hop via generic room '书房' to unrelated plant: {trace_single:?}"
    );
}

#[test]
fn open_recommendation_prioritizes_safety_and_domain_and_excludes_compiler_and_letter_queries() {
    assert!(!retrieval::is_open_recommendation_advice_query(
        "Rust compiler error: cannot borrow as mutable, any suggestions?"
    ));
    assert!(!retrieval::is_open_recommendation_advice_query(
        "Can you draft a recommendation letter for my colleague?"
    ));
    assert!(!retrieval::is_open_recommendation_advice_query(
        "What do doctors recommend for daily water intake?"
    ));
    assert!(retrieval::is_open_recommendation_advice_query(
        "Can you recommend a dinner spot for me tonight?"
    ));

    let now = local_ms(2026, 12, 30, 12);
    let mut entries = vec![
        mk_entry(
            "old_peanut_allergy",
            "User has a severe peanut allergy and must avoid nuts",
            &[],
            now - 200 * 86_400_000,
            "",
            "",
            "standing",
        ),
        mk_entry(
            "past_tense_noodles",
            "User loved spicy Sichuan dan-dan noodles and hand-pulled pasta",
            &[],
            now - 60 * 86_400_000,
            "",
            "",
            "standing",
        ),
        mk_entry(
            "general_indie",
            "User prefers smaller, independent brands over big chains",
            &[],
            now - 50 * 86_400_000,
            "",
            "",
            "standing",
        ),
        mk_entry(
            "false_glove",
            "User keeps winter cycling gloves in the hallway drawer",
            &[],
            now - 86_400_000,
            "",
            "",
            "standing",
        ),
    ];
    for i in 0..6 {
        entries.push(mk_entry(
            &format!("recent_tech_{i}"),
            &format!("User prefers open-source terminal CLI software tool {i}"),
            &[],
            now - (i as i64 + 1) * 3_600_000,
            "",
            "",
            "standing",
        ));
    }
    for i in 0..10 {
        entries.push(mk_entry(
            &format!("pad_{i}"),
            &format!("Living room air sensor reading {i}"),
            &[],
            now - 10 * 86_400_000,
            "",
            "",
            "",
        ));
    }

    let (res, _) = retrieval::rank_fallback_with_context_trace_for_lang(
        "Can you recommend a dinner spot for me tonight?",
        None,
        &entries,
        now,
        6,
        Some(Lang::En),
    );
    let ids: Vec<&str> = res.iter().map(|m| m.id.as_str()).collect();
    assert!(
        ids.contains(&"old_peanut_allergy"),
        "Tier-3 food allergy must never be displaced by 6 newer tech preferences: {ids:?}"
    );
    assert!(
        ids.contains(&"past_tense_noodles"),
        "inflected 'loved' food preference must match FOOD_DINING ahead of tech preferences: {ids:?}"
    );
    assert!(
        ids.contains(&"general_indie"),
        "cross-domain general principle 'smaller, independent brands' must fill remaining advice budget: {ids:?}"
    );
    assert!(
        !ids.contains(&"false_glove"),
        "'gloves' must not substring-match 'love': {ids:?}"
    );
    assert_eq!(ids[0], "old_peanut_allergy");
}
