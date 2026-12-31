use agent_session_service::{
    contract::{
        MemoryEntry, MemoryKind, MemoryUsage, Message, MessageInput, Role, Scope, Turn,
    },
    dates::{extract_event_time_metadata, Calendar},
    error::{Error, Result},
    lang::Lang,
    lifecycle::{Maintenance, MaintenanceConfig},
    memory,
    model::Model,
    private_policy,
    recall::{Recall, RecallConfig},
    retrieval,
    shared::{Operation, Policy, PublicProposal},
    store::Store,
};
use chrono::NaiveDate;
use serde_json::{json, Value};
use async_trait::async_trait;
use std::{
    collections::{BTreeSet, VecDeque},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::Notify;

struct QueuedModel {
    calls: Mutex<Vec<(String, Value)>>,
    replies: Mutex<VecDeque<(&'static str, Result<Value>)>>,
}

impl QueuedModel {
    fn new(items: Vec<(&'static str, Result<Value>)>) -> Arc<Self> {
        Arc::new(Self {
            calls: Mutex::new(Vec::new()),
            replies: Mutex::new(items.into()),
        })
    }
}

#[async_trait]
impl Model for QueuedModel {
    async fn complete(&self, task: &str, input: Value, _timeout: Duration) -> Result<Value> {
        self.calls.lock().unwrap().push((task.to_owned(), input));
        match self.replies.lock().unwrap().pop_front() {
            Some((expected_task, res)) => {
                assert_eq!(task, expected_task, "unexpected model task");
                res
            }
            None => Err(Error::Model),
        }
    }
}

struct FailingModel;

#[async_trait]
impl Model for FailingModel {
    async fn complete(&self, _task: &str, _input: Value, _timeout: Duration) -> Result<Value> {
        Err(Error::Model)
    }
}

fn mk_entry(id: &str, text: &str, triggers: &[&str], now: i64) -> MemoryEntry {
    let (ev_s, ev_e, ev_k) = extract_event_time_metadata(text);
    MemoryEntry {
        id: id.into(),
        kind: MemoryKind::Memory,
        text: text.into(),
        created_at_ms: now,
        create_time: "2026/12/01".into(),
        validity_date: String::new(),
        updated_at_ms: now,
        last_accessed_at_ms: now,
        source_thread_id: "thr-1".into(),
        source_turn_id: "turn-1".into(),
        user_asserted: true,
        evidence: text.into(),
        recall_triggers: triggers.iter().map(|s| (*s).to_owned()).collect(),
        usage: MemoryUsage {
            access_count: 1,
            ..Default::default()
        },
        namespace: String::new(),
        memory_key: String::new(),
        row_revision: 1,
        event_start_ymd: ev_s,
        event_end_ymd: ev_e,
        temporal_kind: ev_k,
    }
}

#[test]
fn reg_p0_1_private_policy_prunes_device_command_regex_mountain_and_closes_prompt() {
    let rules = private_policy::rules().unwrap();
    for must_pass in [
        "把灯总预算调到三十万。",
        "把装修总预算调到三十万。",
        "把股票止损线调到150。",
        "把信用卡境外支付关闭。",
        "开始装修厨房。",
        "开销主要在改造厨房。",
        "开关备用盒在玄关高柜里。",
        "把客厅空调调到26度。",
    ] {
        assert!(
            !rules.no_information(must_pass),
            "PrivatePolicy must never regex-kill `{must_pass}`"
        );
    }
    for pure_noise in ["你好！", "谢谢，晚安！", "Good morning!", "Hola, gracias!"] {
        assert!(rules.no_information(pure_noise), "expected pure noise on `{pure_noise}`");
    }

    let zh_prompt = include_str!("../prompts/v2/extract_private_memory.md");
    let en_prompt = include_str!("../prompts/v2/en/extract_private_memory.md");
    assert!(zh_prompt.contains("单次即时设备控制/播控指令"));
    assert!(en_prompt.contains("one-off immediate device/media control commands"));
}

#[test]
fn reg_p0_2_soft_alnum_damping_recalls_cross_device_floor_vitamin_quarter_and_blocks_single_noun_clash() {
    let now = 1_767_139_200_000_i64;
    let entries = vec![
        mk_entry(
            "m_router",
            "家里客厅 AX86U WiFi6 路由器后台管理地址是 192.168.50.1",
            &["网络配置", "网关"],
            now,
        ),
        mk_entry(
            "m_parking",
            "家里地下车库固定车位在 B2 层 A08",
            &["停车", "车库"],
            now,
        ),
        mk_entry(
            "m_vitamin",
            "每天早餐后服用维生素 D3 和辅酶 Q10 保健品",
            &["营养补充"],
            now,
        ),
        mk_entry(
            "m_flight_nh",
            "2026-11-12 乘坐 NH968 航班去东京出差",
            &[],
            now,
        ),
        mk_entry(
            "m_cam_r5",
            "佳能 R5 的电池放在书房防潮箱第二层",
            &[],
            now,
        ),
    ];

    let (r_iphone, _) = retrieval::rank_fallback_with_context_trace_for_lang(
        "我的 iPhone15 连家里路由器后台管理地址是多少？",
        None,
        &entries,
        now,
        3,
        Some(Lang::ZhHans),
    );
    assert!(
        r_iphone.iter().any(|m| m.id == "m_router"),
        "iPhone15 -> AX86U/WiFi6 router must recall: {r_iphone:?}"
    );

    let (r_pixel, _) = retrieval::rank_fallback_with_context_trace_for_lang(
        "我的 Pixel8 连家里路由器后台管理地址是多少？",
        None,
        &entries,
        now,
        3,
        Some(Lang::ZhHans),
    );
    assert!(
        r_pixel.iter().any(|m| m.id == "m_router"),
        "Pixel8 -> AX86U router with strong multi-term overlap must recall under soft damping: {r_pixel:?}"
    );

    let (r_car, _) = retrieval::rank_fallback_with_context_trace_for_lang(
        "我开 Model3 回家停哪个固定车位？",
        None,
        &entries,
        now,
        3,
        Some(Lang::ZhHans),
    );
    assert!(
        r_car.iter().any(|m| m.id == "m_parking"),
        "Model3 -> B2/A08 parking spot must recall: {r_car:?}"
    );

    let (r_vit, _) = retrieval::rank_fallback_with_context_trace_for_lang(
        "吃维生素 B12 和每天早餐后的保健品冲突吗？",
        None,
        &entries,
        now,
        3,
        Some(Lang::ZhHans),
    );
    assert!(
        r_vit.iter().any(|m| m.id == "m_vitamin"),
        "Vitamin B12 -> D3/Q10 supplement must recall: {r_vit:?}"
    );

    let (r_wrong_flight, _) = retrieval::rank_fallback_with_context_trace_for_lang(
        "SQ832 航班",
        None,
        &entries,
        now,
        3,
        Some(Lang::ZhHans),
    );
    assert!(
        !r_wrong_flight.iter().any(|m| m.id == "m_flight_nh"),
        "SQ832 flight must not falsely hit NH968 on single noun 航班: {r_wrong_flight:?}"
    );

    let q3_turn = Turn {
        turn_id: "t_q3".into(),
        completed_at_ms: now - 86_400_000,
        messages: vec![Message {
            seq: 1,
            created_at_ms: now - 86_400_000,
            memory_extracted: true,
            input: MessageInput {
                message_id: "m_q3".into(),
                turn_id: "t_q3".into(),
                role: Role::User,
                content: "星海项目 Q3 预算方案核定为 50 万元".into(),
                lang: "zh-Hans".into(),
            },
        }],
    };
    let (q4_turns, _) = retrieval::rank_context_turns_fallback_with_trace(
        "星海项目 Q4 怎么延续之前的预算方案？",
        "星海项目 Q4 怎么延续之前的预算方案？",
        None,
        &BTreeSet::new(),
        vec![q3_turn],
        Vec::new(),
        10,
        3,
        Some(Lang::ZhHans),
    );
    assert_eq!(q4_turns.len(), 1);
    assert_eq!(q4_turns[0].turn_id, "t_q3");
}

#[test]
fn reg_p0_3_bare_date_guards_and_ongoing_since_retention_protection() {
    let cal = Calendar::new().unwrap();
    let today = NaiveDate::from_ymd_opt(2026, 12, 20).unwrap();

    for non_date_q in [
        "家里遥控器是用7号电池吗？",
        "坐地铁10号线怎么换乘？",
        "我的工位在3号楼几层？",
        "车停在A-12号车位了吗？",
        "系统升级了 v8.2.1 与 v8.2. 版本配置",
        "路由器地址 192.168.1.1. 连不上",
    ] {
        let ext = cal.extract_fallback_dates_for_lang(non_date_q, today, Some(Lang::ZhHans));
        assert!(
            ext.windows.is_empty(),
            "`{non_date_q}` must not lock context search to a false calendar date: {:?}",
            ext.windows
        );
    }

    for non_date_en in [
        "Should I keep the basil plants in direct sun?",
        "We sat on the balcony and talked about books.",
    ] {
        let ext = cal.extract_fallback_dates_for_lang(non_date_en, today, Some(Lang::En));
        assert!(
            ext.windows.is_empty(),
            "`{non_date_en}` must not trigger bare 3-letter weekday lock: {:?}",
            ext.windows
        );
    }

    let real_zh = cal.extract_fallback_dates_for_lang("7号我们聊了什么？", today, Some(Lang::ZhHans));
    assert_eq!(real_zh.windows.len(), 1);
    assert_eq!(real_zh.windows[0].start.to_string(), "2026-12-07");

    let real_en = cal.extract_fallback_dates_for_lang("What did we decide on Mon?", today, Some(Lang::En));
    assert_eq!(real_en.windows.len(), 1);

    let (_, end_buffet, kind_buffet) = extract_event_time_metadata("2026-05-01 和家人去吃了自助餐");
    assert_eq!(kind_buffet, "point");
    assert_eq!(end_buffet, "2026-05-01");

    let now = 1_766_200_000_000_i64;
    let old_created = now - 90 * 86_400_000;
    for durable_text in [
        "User has been playing cello since 2015",
        "用户自2015年起一直在拉大提琴",
        "用户从2018年开始定居上海",
        "2025-03-01 起坚持戒辣低嘌呤饮食",
        "用户是1992年出生的",
        "User was born in 1992 in Munich",
    ] {
        let mut entry = mk_entry("dur", durable_text, &[], old_created);
        let tier = memory::retention_tier_at(&entry, now, today);
        assert!(
            tier >= 2,
            "`{durable_text}` must stay in durable tier >= 2 (got tier={tier}, meta=({}, {}, {}))",
            entry.event_start_ymd,
            entry.event_end_ymd,
            entry.temporal_kind
        );
        entry.event_start_ymd = "2015-01-01".into();
        entry.event_end_ymd = "2015-12-31".into();
        entry.temporal_kind = "range".into();
        let legacy_tier = memory::retention_tier_at(&entry, now, today);
        assert!(
            legacy_tier >= 2,
            "legacy persisted range on `{durable_text}` must still be rescued by ongoing_since_regex (got tier={legacy_tier})"
        );
    }
}

#[tokio::test]
async fn reg_p0_4_public_false_blocks_deleted_and_xxxx_mm_dd_birthday_preserved() {
    let policy = Policy::defaults().unwrap();
    for (utterance, expected_cat, prop_val) in [
        (
            "以后默认用英文回复我，如果不清楚再问我。",
            "locale_preference",
            json!({"locale": "en"}),
        ),
        (
            "以后回复尽量简短，比如控制在三句话以内。",
            "reply_preferences",
            json!({"text": "回复尽量简短，比如控制在三句话以内"}),
        ),
        (
            "以后我说“观影模式”，默认打开客厅投影仪。",
            "clarification_defaults",
            json!({"command": "观影模式", "clarify": "打开客厅投影仪"}),
        ),
        (
            "以后把默认音量上限设为40，可以吗？",
            "volume_preference",
            json!({"defaultVolumeCap": "40"}),
        ),
        (
            "以后音箱放歌我都只听古典音乐呢",
            "media_preferences",
            json!({"music_like": ["古典音乐"], "music_dislike": [], "video_like": [], "video_dislike": []}),
        ),
        (
            "Could you please call me Alex from now on?",
            "reply_preferences",
            json!({"text": "Call user Alex"}),
        ),
        (
            "把门厅密码门锁叫做入户锁",
            "device_aliases",
            json!({"alias": "入户锁", "map": "门厅密码门锁"}),
        ),
        (
            "以后我说唤醒口令就默认打开玄关灯",
            "clarification_defaults",
            json!({"command": "唤醒口令", "clarify": "打开玄关灯"}),
        ),
    ] {
        let cats = policy.eligible_upserts(&[utterance]);
        assert!(
            cats.contains(&expected_cat),
            "`{utterance}` must pass eligible_upserts for `{expected_cat}`, got {cats:?}"
        );
        let prop = PublicProposal {
            operation: Operation::Insert,
            category: expected_cat.into(),
            id: String::new(),
            value: prop_val,
            evidence: utterance.into(),
        };
        assert!(
            policy.admits(&prop, &[utterance]),
            "`{utterance}` must pass Policy::admits"
        );
    }

    assert!(policy.user_allows_delete(&["不要删我的语言偏好，把旧的音量上限删掉"]));
    assert!(policy.forget_is_asserted(
        "把旧的音量上限删掉",
        &["不要删我的语言偏好，把旧的音量上限删掉"],
    ));
    assert!(!policy.user_allows_delete(&["不要删掉旧的音量上限"]));

    let store = Store::open(":memory:").await.unwrap();
    let s = Scope {
        owner_id: "usr:bday".into(),
        home_id: "h1".into(),
        thread_id: "thr-bday".into(),
        agent_id: "uclaw".into(),
    };
    store
        .append(
            s.clone(),
            MessageInput {
                message_id: "m1".into(),
                turn_id: "t1".into(),
                role: Role::User,
                content: "我妻子的生日是5月20日".into(),
                lang: "zh-Hans".into(),
            },
        )
        .await
        .unwrap();
    let model = QueuedModel::new(vec![(
        "extract_private_memory",
        Ok(json!({
            "private": [{
                "evidence": "我妻子的生日是5月20日",
                "operation": "insert",
                "target_ids": [],
                "text": "用户妻子的生日是 XXXX-05-20",
                "recall_triggers": ["纪念日", "礼物"]
            }]
        })),
    )]);
    let worker = Maintenance {
        store: store.clone(),
        model,
        policy: Arc::new(Policy::defaults().unwrap()),
        config: MaintenanceConfig::default(),
        wake: Arc::new(Notify::new()),
    };
    let job = store.claim_job_kind("memory").await.unwrap().unwrap();
    let upd = worker.process(&job).await.unwrap();
    store.finish_job(job, upd).await.unwrap();
    let saved = store.private(s).await.unwrap();
    assert_eq!(saved.entries.len(), 1);
    assert_eq!(saved.entries[0].text, "用户妻子的生日是 05-20");
}

#[tokio::test]
async fn pipe_p0_1_streaming_user_and_assistant_both_enqueue_memory_jobs_and_maintain_independently() {
    let store = Store::open(":memory:").await.unwrap();
    let s = Scope {
        owner_id: "usr:stream".into(),
        home_id: "h1".into(),
        thread_id: "thr-stream".into(),
        agent_id: "uclaw".into(),
    };

    store
        .append_batch_with_options_and_refs(
            s.clone(),
            vec![MessageInput {
                message_id: "u1".into(),
                turn_id: "turn-stream-1".into(),
                role: Role::User,
                content: "周末出行就订方案B吧，顺便记一下我改喝燕麦奶了。".into(),
                lang: "zh-Hans".into(),
            }],
            true,
            None,
        )
        .await
        .unwrap();

    let model = QueuedModel::new(vec![
        (
            "extract_private_memory",
            Ok(json!({
                "private": [{
                    "evidence": "我改喝燕麦奶了",
                    "operation": "insert",
                    "target_ids": [],
                    "text": "用户改喝燕麦奶",
                    "recall_triggers": ["早餐", "饮品"]
                }]
            })),
        ),
        (
            "extract_private_memory",
            Ok(json!({
                "private": [{
                    "evidence": "已为您确认预订周日莫干山竹海民宿（方案B）",
                    "operation": "insert",
                    "target_ids": [],
                    "text": "用户选定方案B，预订了周日莫干山竹海民宿出行",
                    "recall_triggers": ["度假", "住宿"]
                }]
            })),
        ),
    ]);
    let worker = Maintenance {
        store: store.clone(),
        model: model.clone(),
        policy: Arc::new(Policy::defaults().unwrap()),
        config: MaintenanceConfig::default(),
        wake: Arc::new(Notify::new()),
    };

    let job_user = store
        .claim_job_kind("memory")
        .await
        .unwrap()
        .expect("User message must enqueue a memory job");
    let upd_user = worker.process(&job_user).await.unwrap();
    store.finish_job(job_user, upd_user).await.unwrap();
    assert_eq!(store.private(s.clone()).await.unwrap().entries.len(), 1);

    store
        .append_batch_with_options_and_refs(
            s.clone(),
            vec![
                MessageInput {
                    message_id: "tool1".into(),
                    turn_id: "turn-stream-1".into(),
                    role: Role::Tool,
                    content: "{\"booking\":\"moganshan\"}".into(),
                    lang: "zh-Hans".into(),
                },
                MessageInput {
                    message_id: "a1".into(),
                    turn_id: "turn-stream-1".into(),
                    role: Role::Assistant,
                    content: "已为您确认预订周日莫干山竹海民宿（方案B），入住两晚。".into(),
                    lang: "zh-Hans".into(),
                },
            ],
            true,
            None,
        )
        .await
        .unwrap();

    let job_asst = store
        .claim_job_kind("memory")
        .await
        .unwrap()
        .expect("Streaming Assistant message must enqueue its own memory job");
    let upd_asst = worker.process(&job_asst).await.unwrap();
    store.finish_job(job_asst, upd_asst).await.unwrap();

    let mems = store.private(s.clone()).await.unwrap().entries;
    assert_eq!(mems.len(), 2);
    assert!(mems.iter().any(|m| m.text.contains("燕麦奶")));
    assert!(mems.iter().any(|m| m.text.contains("莫干山竹海民宿")));

    {
        let calls = model.calls.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[1].1["messages"].as_array().unwrap().len(), 1);
        assert_eq!(calls[1].1["messages"][0]["role"], "assistant");
        assert!(
            calls[1].1["recent_context"]
                .as_array()
                .is_some_and(|rc| rc.iter().any(|x| x["content"].as_str().unwrap_or("").contains("方案B"))),
            "standalone assistant job must receive same-turn user message in recent_context"
        );
    }

    let s_asst_only = Scope {
        owner_id: "usr:asst-only".into(),
        home_id: "h1".into(),
        thread_id: "thr-asst-only".into(),
        agent_id: "uclaw".into(),
    };
    store
        .append_with_options(
            s_asst_only.clone(),
            MessageInput {
                message_id: "uo1".into(),
                turn_id: "t-ao1".into(),
                role: Role::User,
                content: "帮我查一下周六去杭州的高铁出票结果".into(),
                lang: "zh-Hans".into(),
            },
            false,
        )
        .await
        .unwrap();
    assert!(
        store.claim_job_kind("memory").await.unwrap().is_none(),
        "manage_memory=false user message must not enqueue a job"
    );
    store
        .append_with_options(
            s_asst_only.clone(),
            MessageInput {
                message_id: "ao1".into(),
                turn_id: "t-ao1".into(),
                role: Role::Assistant,
                content: "已确认您周六前往杭州东站的高铁为 G7311 次，09:15 发车，04车06F座。".into(),
                lang: "zh-Hans".into(),
            },
            true,
        )
        .await
        .unwrap();
    let model_ao = QueuedModel::new(vec![(
        "extract_private_memory",
        Ok(json!({
            "private": [{
                "evidence": "已确认您周六前往杭州东站的高铁为 G7311 次，09:15 发车，04车06F座。",
                "operation": "insert",
                "target_ids": [],
                "text": "用户周六乘 G7311 次高铁（09:15发车，04车06F座）前往杭州东站",
                "recall_triggers": ["火车票", "出行"]
            }]
        })),
    )]);
    let worker_ao = Maintenance {
        store: store.clone(),
        model: model_ao.clone(),
        policy: Arc::new(Policy::defaults().unwrap()),
        config: MaintenanceConfig::default(),
        wake: Arc::new(Notify::new()),
    };
    let job_ao = store
        .claim_job_kind("memory")
        .await
        .unwrap()
        .expect("Assistant message with manage_memory=true must enqueue standalone job");
    let upd_ao = worker_ao.process(&job_ao).await.unwrap();
    store.finish_job(job_ao, upd_ao).await.unwrap();
    let ao_mems = store.private(s_asst_only).await.unwrap().entries;
    assert_eq!(ao_mems.len(), 1);
    assert!(ao_mems[0].text.contains("G7311"));
    let ao_calls = model_ao.calls.lock().unwrap();
    assert_eq!(ao_calls.len(), 1);
    assert_eq!(ao_calls[0].1["messages"].as_array().unwrap().len(), 1);
    assert_eq!(ao_calls[0].1["messages"][0]["role"], "assistant");
}

#[test]
fn pipe_p0_3_chinese_and_vs_disjunctive_comparison_splits_and_interleaves_both_events() {
    for (q, lang) in [
        ("我是先去京都还是先去北海道的？", Lang::ZhHans),
        ("京都和北海道哪个先去的？", Lang::ZhHans),
        ("小美跟阿杰谁先到的？", Lang::ZhHans),
        ("Kyoto trip vs. Hokkaido trip, which was earlier?", Lang::En),
    ] {
        let mode = retrieval::classify_query_mode(q, Some(lang));
        assert!(
            mode.is_disjunctive_comparison && mode.disjunctive_subqueries.is_some(),
            "`{q}` must split into two disjunctive subqueries, got {mode:?}"
        );
    }

    let non_comp = retrieval::classify_query_mode("我平时比较喜欢喝什么咖啡？", Some(Lang::ZhHans));
    assert!(
        !non_comp.is_disjunctive_comparison && non_comp.disjunctive_subqueries.is_none(),
        "bare adverb 比较 must not trigger disjunctive comparison: {non_comp:?}"
    );

    let now = 1_767_139_200_000_i64;
    let mut entries = Vec::new();
    for i in 1..=5 {
        entries.push(mk_entry(
            &format!("kyoto_{i}"),
            &format!("2025-04-1{i} 用户去京都参观清水寺与岚山行程记录第{i}天"),
            &["日本旅行"],
            now,
        ));
    }
    entries.push(mk_entry(
        "hokkaido_1",
        "2025-02-08 用户去北海道札幌看雪祭",
        &["日本旅行"],
        now,
    ));

    let (selected, _) = retrieval::rank_fallback_with_context_trace_for_lang(
        "我是先去京都还是先去北海道的？",
        None,
        &entries,
        now,
        3,
        Some(Lang::ZhHans),
    );
    assert!(
        selected.iter().any(|m| m.id.starts_with("kyoto_"))
            && selected.iter().any(|m| m.id == "hokkaido_1"),
        "balanced A/B interleaving must recall BOTH Kyoto and Hokkaido despite 5:1 skew: {selected:?}"
    );
}

#[tokio::test]
async fn pipe_p1_3_pure_historical_date_browse_is_not_hijacked_by_today_context_and_supports_last_month() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("date_browse.db");
    let store = Store::open(&db_path).await.unwrap();
    let s = Scope {
        owner_id: "usr:browse".into(),
        home_id: "h1".into(),
        thread_id: "thr-browse".into(),
        agent_id: "uclaw".into(),
    };

    let append_turn = |tid: &'static str, user_txt: &'static str, asst_txt: &'static str| {
        let store = store.clone();
        let s = s.clone();
        async move {
            store
                .append_batch_with_options_and_refs(
                    s,
                    vec![
                        MessageInput {
                            message_id: format!("{tid}_u"),
                            turn_id: tid.into(),
                            role: Role::User,
                            content: user_txt.into(),
                            lang: "zh-Hans".into(),
                        },
                        MessageInput {
                            message_id: format!("{tid}_a"),
                            turn_id: tid.into(),
                            role: Role::Assistant,
                            content: asst_txt.into(),
                            lang: "zh-Hans".into(),
                        },
                    ],
                    false,
                    None,
                )
                .await
                .unwrap();
        }
    };

    append_turn(
        "t_last_month",
        "车库顶棚防水施工合同定在 18000 元。",
        "好的，已记录车库顶棚防水合同金额 18000 元。",
    )
    .await;
    append_turn(
        "t_yesterday",
        "屋顶天窗维修报价单核对下来是 4200 元。",
        "收到，屋顶天窗维修报价为 4200 元。",
    )
    .await;
    append_turn(
        "t_today",
        "今天帮我看看客厅路由器固件升级包。",
        "好的，正在检查客厅路由器固件版本。",
    )
    .await;

    let now_local = chrono::Local::now();
    let yesterday_ms = (now_local - chrono::Duration::days(1)).timestamp_millis();
    let last_month_date = now_local
        .date_naive()
        .with_day(15)
        .unwrap()
        .checked_sub_months(chrono::Months::new(1))
        .unwrap();
    let last_month_ms = last_month_date
        .and_hms_opt(14, 0, 0)
        .unwrap()
        .and_local_timezone(chrono::Local)
        .earliest()
        .unwrap()
        .timestamp_millis();

    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute(
            "UPDATE private_messages SET created_at_ms=?1 WHERE turn_id='t_yesterday'",
            [yesterday_ms],
        )
        .unwrap();
        conn.execute(
            "UPDATE turns SET created_at_ms=?1, completed_at_ms=?1 WHERE turn_id='t_yesterday'",
            [yesterday_ms],
        )
        .unwrap();
        conn.execute(
            "UPDATE private_messages SET created_at_ms=?1 WHERE turn_id='t_last_month'",
            [last_month_ms],
        )
        .unwrap();
        conn.execute(
            "UPDATE turns SET created_at_ms=?1, completed_at_ms=?1 WHERE turn_id='t_last_month'",
            [last_month_ms],
        )
        .unwrap();
    }

    use chrono::Datelike;
    let recall = Recall::new(store, Arc::new(FailingModel), RecallConfig::default()).unwrap();

    let y_res = recall
        .search_private_context(
            s.clone(),
            "昨天我们都聊了什么？",
            5,
            8192,
        )
        .await
        .unwrap();
    let y_turns = y_res["turns"].as_array().unwrap();
    assert_eq!(
        y_turns.len(),
        1,
        "pure yesterday date browse must not be hijacked to empty by today's unrelated router turn: {y_res}"
    );
    assert_eq!(y_turns[0]["turn_id"], "t_yesterday");

    let m_res = recall
        .search_private_context(
            s,
            "上个月我们聊了什么？",
            5,
            8192,
        )
        .await
        .unwrap();
    let m_turns = m_res["turns"].as_array().unwrap();
    assert_eq!(
        m_turns.len(),
        1,
        "monthly date browse must return last month's turns instead of []: {m_res}"
    );
    assert_eq!(m_turns[0]["turn_id"], "t_last_month");
}
