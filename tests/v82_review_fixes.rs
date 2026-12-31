use agent_session_service::{
    api::{self, ApiState},
    config::AgentSocket,
    contract::*,
    dates::{resolve_extraction_date_hints, Calendar},
    error::Result,
    lang::Lang,
    lifecycle::{Maintenance, MaintenanceConfig},
    memory,
    model::{Model, ModelConfig, QwenModel, TokenLimits},
    recall::{Recall, RecallConfig},
    retrieval,
    shared::Policy,
    store::{
        memory_crud::{UpsertPrivateMemoryInput, UpsertPublicMemoryInput},
        Store,
    },
    text_norm,
};
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    net::SocketAddr,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use tempfile::TempDir;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream, UnixListener},
    sync::Notify,
};

use chrono::NaiveDate;

fn mk_scope(agent: &str) -> Scope {
    Scope {
        owner_id: "usr:v82".into(),
        home_id: "home:v82".into(),
        thread_id: "thr_v82".into(),
        agent_id: agent.into(),
    }
}

fn mk_principal(agent: &str) -> CallerPrincipal {
    CallerPrincipal {
        owner_id: "usr:v82".into(),
        home_id: "home:v82".into(),
        agent_id: agent.into(),
        subject_kind: SubjectKind::User,
        security_tier: SecurityTier::Verified,
    }
}

fn mk_worker(store: Store, model: Arc<dyn Model>) -> Maintenance {
    Maintenance {
        store,
        model,
        policy: Arc::new(Policy::defaults().unwrap()),
        config: MaintenanceConfig::default(),
        wake: Arc::new(Notify::new()),
    }
}

fn mk_priv_upsert(id: &str, text: &str, triggers: Vec<String>) -> UpsertPrivateMemoryInput {
    UpsertPrivateMemoryInput {
        home_id: None,
        agent_id: None,
        id: Some(id.into()),
        namespace: None,
        memory_key: None,
        text: text.into(),
        recall_triggers: Some(triggers),
        validity_date: None,
        expected_revision: None,
        source_thread_id: None,
        source_turn_id: None,
        lang: Some("zh-Hans".into()),
    }
}

async fn post_http_json(
    addr: SocketAddr,
    path: &str,
    extra_headers: &[(&str, &str)],
    body: Value,
) -> (u16, Value) {
    let payload = body.to_string();
    let mut hdrs = String::new();
    for (k, v) in extra_headers {
        hdrs.push_str(&format!("{k}: {v}\r\n"));
    }
    let raw_req = format!(
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\n{hdrs}Content-Length: {}\r\nConnection: close\r\n\r\n{payload}",
        payload.len()
    );
    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream.write_all(raw_req.as_bytes()).await.unwrap();
    let mut resp = Vec::new();
    stream.read_to_end(&mut resp).await.unwrap();
    let text = String::from_utf8_lossy(&resp);
    let (head, rest) = text.split_once("\r\n\r\n").unwrap();
    let status: u16 = head
        .lines()
        .next()
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let parsed: Value = serde_json::from_str(rest.trim()).unwrap_or_else(|_| json!({"raw": rest}));
    (status, parsed)
}

fn mk_entry(id: &str, text: &str, triggers: &[&str], ts: i64) -> MemoryEntry {
    let (ev_s, ev_e, t_kind) = agent_session_service::dates::extract_event_time_metadata(text);
    MemoryEntry {
        id: id.into(),
        text: text.into(),
        kind: MemoryKind::Memory,
        created_at_ms: ts,
        create_time: "2026/12/20".into(),
        validity_date: String::new(),
        updated_at_ms: ts,
        last_accessed_at_ms: ts,
        source_thread_id: "thr_v82".into(),
        source_turn_id: "turn_seed".into(),
        user_asserted: true,
        evidence: String::new(),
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
        temporal_kind: t_kind,
    }
}

struct QueueModel {
    calls: Mutex<Vec<(String, Value)>>,
    replies: Mutex<VecDeque<(String, Result<Value>)>>,
    fallback: Value,
}

impl QueueModel {
    fn new(fallback: Value) -> Arc<Self> {
        Arc::new(Self {
            calls: Mutex::new(Vec::new()),
            replies: Mutex::new(VecDeque::new()),
            fallback,
        })
    }
    fn push(&self, expected_task: &str, res: Result<Value>) {
        self.replies
            .lock()
            .unwrap()
            .push_back((expected_task.to_owned(), res));
    }
}

#[async_trait::async_trait]
impl Model for QueueModel {
    async fn complete(&self, task: &str, input: Value, _budget: Duration) -> Result<Value> {
        self.calls
            .lock()
            .unwrap()
            .push((task.to_owned(), input));
        if let Some((exp, res)) = self.replies.lock().unwrap().pop_front() {
            assert_eq!(task, exp, "unexpected task order");
            return res;
        }
        Ok(self.fallback.clone())
    }
}

#[tokio::test]
async fn v82_01_full_model_trust_admission_and_item_salvage_and_length_recovery() {
    let old1 = mk_entry(
        "m_hobbies",
        "用户周末练习油画并自学德语",
        &["才艺"],
        1_766_000_000_000,
    );
    let old2 = mk_entry(
        "m_ep",
        "用户于 2026-05-07 参加了社区读书会",
        &["聚会"],
        1_766_000_000_000,
    );
    let snap = JobSnapshot {
        turn_memory_done_seq: 0,
        dream: Default::default(),
        job: Job {
            id: 1,
            message_seq: 1,
            scope: mk_scope("uclaw"),
            turn_id: "t1".into(),
            kind: "memory".into(),
            generation: 1,
            attempts: 2,
        },
        turn: Turn {
            turn_id: "t1".into(),
            completed_at_ms: 1_766_100_000_000,
            messages: vec![Message {
                seq: 1,
                memory_extracted: false,
                created_at_ms: 1_766_100_000_000,
                input: MessageInput {
                    message_id: "m1".into(),
                    turn_id: "t1".into(),
                    role: Role::User,
                    content: "油画班我不学了，下周要不要买新相机？".into(),
                    lang: "zh-Hans".into(),
                },
            }],
        },
        recent_turns: vec![],
        summary: Summary::default(),
        shared: vec![],
        private: MemorySnapshot {
            revision: 1,
            entries: vec![old1, old2],
            ..Default::default()
        },
    };

    let store = Store::open(":memory:").await.unwrap();
    let qmodel = QueueModel::new(json!({"private":[]}));
    qmodel.push(
        "extract_private_memory",
        Ok(json!({
            "private": [
                {
                    "evidence": "油画班我不学了",
                    "operation": "delete",
                    "target_ids": ["c0"],
                    "text": "",
                    "recall_triggers": []
                },
                {
                    "evidence": "下周要不要买新相机？",
                    "operation": "insert",
                    "target_ids": [],
                    "text": "用户正在纠结下周要不要买新相机？",
                    "recall_triggers": ["摄影器材"]
                },
                {
                    "evidence": "读书会改成了露营",
                    "operation": "update",
                    "target_ids": ["c1"],
                    "text": "用户于 2026-07-18 参加了湖畔露营",
                    "recall_triggers": ["户外"]
                }
            ]
        })),
    );

    let worker = mk_worker(store.clone(), qmodel.clone());
    let upd = worker.process(&snap).await.unwrap();
    assert_eq!(upd.deleted_private_ids, vec!["m_hobbies".to_owned()]);
    let entries = upd.private.unwrap().entries;
    assert_eq!(entries.len(), 2);
    assert!(entries.iter().any(|e| e.text == "用户正在纠结下周要不要买新相机？"));
    assert!(entries.iter().any(|e| e.id == "m_ep" && e.text.contains("2026-07-18")));

    let qmodel_salvage = QueueModel::new(json!({"private":[]}));
    qmodel_salvage.push(
        "extract_private_memory",
        Err(agent_session_service::error::Error::ModelOutput),
    );
    qmodel_salvage.push(
        "extract_private_memory",
        Err(agent_session_service::error::Error::ModelOutput),
    );
    qmodel_salvage.push(
        "extract_private_memory",
        Ok(json!({
            "private": [
                {
                    "evidence": "下周要不要买新相机？",
                    "operation": "insert",
                    "target_ids": [],
                    "text": "用户计划下周选购新微单相机",
                    "recall_triggers": ["摄影"]
                },
                {
                    "evidence": "坏条目应当单条跳过",
                    "operation": "update",
                    "target_ids": ["c99"],
                    "text": "无效目标ID",
                    "recall_triggers": []
                }
            ]
        })),
    );
    let worker_salvage = mk_worker(store, qmodel_salvage);
    let upd_salvage = worker_salvage.process(&snap).await.unwrap();
    assert!(upd_salvage
        .private
        .unwrap()
        .entries
        .iter()
        .any(|e| e.text == "用户计划下周选购新微单相机"));

    let tmp = TempDir::new().unwrap();
    let sock = tmp.path().join("len_salvage.sock");
    let listener = UnixListener::bind(&sock).unwrap();
    tokio::spawn(async move {
        for i in 0..2 {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 8192];
            let _ = stream.read(&mut buf).await.unwrap();
            let body = if i == 0 {
                json!({
                    "choices": [{
                        "finish_reason": "length",
                        "message": {
                            "content": "{\"private\":[{\"evidence\":\"我养了只柯基叫豆包\",\"operation\":\"insert\",\"target_ids\":[],\"text\":\"用户养了一只名叫豆包的柯基犬\",\"recall_triggers\":[\"宠物\",\"狗\"]},{\"evidence\":\"截断半截"
                        }
                    }]
                })
                .to_string()
            } else {
                json!({
                    "choices": [{
                        "finish_reason": "length",
                        "message": {
                            "content": "{\"selected_ids\":[\"c0\""
                        }
                    }]
                })
                .to_string()
            };
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(resp.as_bytes()).await.unwrap();
        }
    });
    let mcfg = ModelConfig {
        socket_path: sock,
        endpoint: "/chat".into(),
        model: "Qwen3.5-4B-llm".into(),
        app_id: Some("v82-test".into()),
        openid_env: None,
        max_response_bytes: 65536,
        json_repair_retries: 0,
        token_limits: TokenLimits::default(),
        slots: Default::default(),
        background_concurrency: None,
        prompt_language: Default::default(),
        prompt_version: Default::default(),
        max_context_tokens: 4096,
    };
    let http_model = QwenModel::new(mcfg).unwrap();
    let salvaged = http_model
        .complete(
            "extract_private_memory",
            json!({"messages":[{"role":"user","content":"我养了只柯基叫豆包"}]}),
            Duration::from_secs(3),
        )
        .await
        .unwrap();
    assert_eq!(salvaged["private"].as_array().unwrap().len(), 1);
    assert_eq!(
        salvaged["private"][0]["text"],
        "用户养了一只名叫豆包的柯基犬"
    );

    let select_err = http_model
        .complete(
            "select_memory",
            json!({"query":"宠物","memories":[]}),
            Duration::from_secs(3),
        )
        .await;
    assert!(select_err.is_err(), "select_memory must still reject finish_reason=length");
}

#[tokio::test]
async fn v82_02_m_p0_4_candidate_budget_interleave_chunking_and_standalone_assistant() {
    let store = Store::open(":memory:").await.unwrap();
    let s = mk_scope("uclaw");
    let now = 1_766_500_000_000_i64;

    let mut seeded = Vec::new();
    for i in 0..8 {
        seeded.push(mk_entry(
            &format!("curtain_{i:02}"),
            &format!("软装清单{i:02}：窗帘轨道与遮光布尺寸选型备忘"),
            &["软装"],
            now - 30 * 86_400_000,
        ));
    }
    for i in 0..8 {
        seeded.push(mk_entry(
            &format!("flight_{i:02}"),
            &format!("差旅记录{i:02}：前往成都出差的航班常旅客偏好与选座说明"),
            &["差旅"],
            now - 25 * 86_400_000,
        ));
    }
    for i in 0..6 {
        seeded.push(mk_entry(
            &format!("other_{i:02}"),
            &format!("书单归档{i:02}：周末阅读历史传记笔记"),
            &["阅读"],
            now - 40 * 86_400_000,
        ));
    }
    let mut recent_mem = mk_entry("mem_recent_slot", "用户刚把书房路由器换成了华硕BE88U", &["网络"], now - 60_000);
    recent_mem.updated_at_ms = now - 60_000;
    seeded.push(recent_mem);
    let mut hot_mem = mk_entry("mem_hot_slot", "用户对青霉素和头孢严重过敏", &["药物禁忌"], now - 60 * 86_400_000);
    hot_mem.usage.access_count = 40;
    hot_mem.usage.recall_count = 15;
    hot_mem.usage.last_recalled_at_ms = Some(now - 3_600_000);
    seeded.push(hot_mem);

    let p = mk_principal("uclaw");
    for e in &seeded {
        store
            .upsert_private_memory(
                p.clone(),
                mk_priv_upsert(&e.id, &e.text, e.recall_triggers.clone()),
            )
            .await
            .unwrap();
    }

    store
        .append_batch_with_options_and_refs(
            s.clone(),
            vec![MessageInput {
                message_id: "stream-u1".into(),
                turn_id: "turn_stream".into(),
                role: Role::User,
                content: "帮我记一下客厅装修新增的窗帘尺寸是宽3.6米高2.75米，再查一下明天去成都的航班".into(),
                lang: "zh-Hans".into(),
            }],
            true,
            None,
        )
        .await
        .unwrap();

    let qmodel = QueueModel::new(json!({"private":[]}));
    qmodel.push(
        "extract_private_memory",
        Ok(json!({
            "private": [{
                "evidence": "客厅装修新增的窗帘尺寸是宽3.6米高2.75米",
                "operation": "insert",
                "target_ids": [],
                "text": "用户家客厅窗帘尺寸为宽3.6米、高2.75米",
                "recall_triggers": ["软装", "尺寸"]
            }]
        })),
    );
    let worker = mk_worker(store.clone(), qmodel.clone());
    let job_u = store.claim_job_kind("memory").await.unwrap().unwrap();
    let upd_u = worker.process(&job_u).await.unwrap();
    store.finish_job(job_u, upd_u).await.unwrap();

    {
        let calls = qmodel.calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        let mem_arr = calls[0].1["memory"].as_array().unwrap();
        assert!(
            mem_arr.len() >= 14,
            "680-token candidate budget in 4096 mode should admit >=14 candidates, got {}",
            mem_arr.len()
        );
    }

    let filler_paragraph = "航班退改签与行李额补充条款说明：经济舱含20公斤托运行李，起飞前2小时可免费选座。\n".repeat(85);
    let long_assistant = format!(
        "已为您预订好明天前往成都双流机场的川航 3U8752 航班，起飞时间 09:35，座位号 14A。\n{}\n此外接机专车车牌号为 川A·98K21，司机会在 T1 到达口等候。",
        filler_paragraph
    );
    store
        .append_batch_with_options_and_refs(
            s.clone(),
            vec![
                MessageInput {
                    message_id: "batch-u2".into(),
                    turn_id: "turn_over_budget".into(),
                    role: Role::User,
                    content: "请帮我确认明天去成都的机票和接机车牌".into(),
                    lang: "zh-Hans".into(),
                },
                MessageInput {
                    message_id: "batch-a2".into(),
                    turn_id: "turn_over_budget".into(),
                    role: Role::Assistant,
                    content: long_assistant,
                    lang: "zh-Hans".into(),
                },
            ],
            true,
            None,
        )
        .await
        .unwrap();

    qmodel.calls.lock().unwrap().clear();
    qmodel.push(
        "extract_private_memory",
        Ok(json!({
            "private": [{
                "evidence": "预订好明天前往成都双流机场的川航 3U8752 航班，座位号 14A",
                "operation": "insert",
                "target_ids": [],
                "text": "助手已为用户预订前往成都双流的川航 3U8752 航班（座位 14A）",
                "recall_triggers": ["机票", "行程"]
            }]
        })),
    );
    qmodel.push(
        "extract_private_memory",
        Ok(json!({
            "private": [{
                "evidence": "接机专车车牌号为 川A·98K21",
                "operation": "insert",
                "target_ids": [],
                "text": "成都双流机场接机专车车牌号为川A·98K21",
                "recall_triggers": ["接送", "车辆"]
            }]
        })),
    );

    let job_a = store
        .claim_job_kind("memory")
        .await
        .unwrap()
        .expect("turn with user + huge assistant must enqueue memory job");
    let upd_a = worker.process(&job_a).await.unwrap();
    store.finish_job(job_a, upd_a).await.unwrap();

    {
        let calls = qmodel.calls.lock().unwrap();
        assert!(
            calls.len() >= 2,
            "over-budget turn must extract across sequential chunks with standalone Role::Assistant batch, got {} calls",
            calls.len()
        );
        let second_msgs = calls[1].1["messages"].as_array().unwrap();
        assert!(!second_msgs.is_empty());
        assert!(second_msgs.iter().all(|m| m["role"] == "assistant"));
        let tail_payload = calls.last().unwrap().1.to_string();
        assert!(
            tail_payload.contains("川A·98K21"),
            "tail of long assistant message must NOT be truncated away"
        );
    }

    let final_snap = store.private(s).await.unwrap();
    assert!(final_snap.entries.iter().any(|e| e.text.contains("宽3.6米") && e.user_asserted));
    assert!(final_snap.entries.iter().any(|e| e.text.contains("3U8752") && !e.user_asserted));
    assert!(final_snap.entries.iter().any(|e| e.text.contains("川A·98K21") && !e.user_asserted));
}

#[tokio::test]
async fn v82_03_m_p0_5_empty_public_never_short_circuits_private_extraction() {
    let store = Store::open(":memory:").await.unwrap();
    store
        .upsert_public_memory(
            mk_principal(DEFAULT_PUBLIC_AGENT),
            true,
            UpsertPublicMemoryInput {
                home_id: None,
                agent_id: None,
                memory_id: None,
                category: "device_aliases".into(),
                scope_type: None,
                memory_key: None,
                value: json!({"alias": "宝宝房", "map": "次卧"}),
                expected_revision: None,
                source_turn_id: None,
            },
        )
        .await
        .unwrap();

    let s = mk_scope("uclaw");
    store
        .append_batch_with_options_and_refs(
            s.clone(),
            vec![MessageInput {
                message_id: "m_pub_priv".into(),
                turn_id: "turn_pub_priv".into(),
                role: Role::User,
                content: "以后把客卧叫做书画间，顺便记住我对猕猴桃严重过敏".into(),
                lang: "zh-Hans".into(),
            }],
            true,
            None,
        )
        .await
        .unwrap();

    let qmodel = QueueModel::new(json!({"private":[]}));
    qmodel.push("extract_public_memory", Ok(json!({"public": []})));
    qmodel.push(
        "extract_private_memory",
        Ok(json!({
            "private": [{
                "evidence": "我对猕猴桃严重过敏",
                "operation": "insert",
                "target_ids": [],
                "text": "用户对猕猴桃严重过敏",
                "recall_triggers": ["饮食禁忌", "水果过敏"]
            }]
        })),
    );
    let worker = mk_worker(store.clone(), qmodel);
    let job = store.claim_job_kind("memory").await.unwrap().unwrap();
    let upd = worker.process(&job).await.unwrap();
    store.finish_job(job, upd).await.unwrap();

    let snap = store.private(s).await.unwrap();
    assert_eq!(snap.entries.len(), 1);
    assert_eq!(snap.entries[0].text, "用户对猕猴桃严重过敏");
}

#[test]
fn v82_04_m_p1_1_recurring_and_subday_bare_weekday_never_pollute_date_hints() {
    let today = NaiveDate::from_ymd_opt(2026, 12, 30).unwrap();
    for habit in [
        "我平时周六上午去游泳馆游泳",
        "周末固定去森林公园跑步",
        "周六上午十点一般都在家休息",
        "Every Saturday morning I go swimming.",
        "I usually play tennis on Sunday afternoon.",
    ] {
        let hints = resolve_extraction_date_hints(&[habit], today, None);
        assert!(
            hints.is_empty(),
            "recurring or bare weekday+subday must NOT resolve to one-off ISO date: {habit} -> {hints:?}"
        );
    }

    let past_hints = resolve_extraction_date_hints(&["我上周六上午去了口腔医院洗牙"], today, Some(Lang::ZhHans));
    assert!(!past_hints.is_empty(), "explicit past modified weekday+subday must still resolve");
    let fut_hints = resolve_extraction_date_hints(&["我下周四下午要去参加产品评审会"], today, Some(Lang::ZhHans));
    assert!(!fut_hints.is_empty(), "explicit future modified weekday+subday must still resolve");
}

#[test]
fn v82_05_r_p0_1_everyday_cjk_words_and_today_query_never_mutilated() {
    let now = 1_767_081_600_000_i64;
    for word in ["会议纪要", "成都出差", "太阳能热水器", "我太太", "客厅茶几", "房贷还款"] {
        let cleaned = text_norm::strip_recall_followup_fillers(word, Some(Lang::ZhHans));
        assert!(!cleaned.emptied, "word must not be emptied: {word}");
        assert!(
            !cleaned.cleaned_query.contains(' '),
            "everyday CJK word `{word}` must not be split by single-char particle spaces: got `{}`",
            cleaned.cleaned_query
        );
    }

    let today = memory::today_for_retention(now);
    let today_iso = today.format("%Y-%m-%d").to_string();
    let entries = vec![
        mk_entry("m_meeting", "每周一研发会议纪要存放在群晖NAS共享盘", &[], now),
        mk_entry("m_wife", "用户的妻子在华西医院工作", &[], now),
        mk_entry("m_mom", "用户的母亲住成都温江区，平时血压偏高", &[], now),
        mk_entry("m_today", &format!("{today_iso} 下午三点预约了物业上门检修地暖"), &["日程"], now),
    ];

    let r_meet =
        retrieval::rank_fallback_with_context_trace_for_lang("会议纪要存在哪里？", None, &entries, now, 3, None).0;
    assert_eq!(r_meet[0].id, "m_meeting");

    let r_wife =
        retrieval::rank_fallback_with_context_trace_for_lang("我太太在哪家医院上班？", None, &entries, now, 3, None).0;
    assert_eq!(r_wife[0].id, "m_wife");

    let r_mom =
        retrieval::rank_fallback_with_context_trace_for_lang("我妈住在哪里？", None, &entries, now, 3, None).0;
    assert_eq!(r_mom[0].id, "m_mom");

    let cal = Calendar::new().unwrap();
    let ext_today = cal.extract_recall_dates_for_lang("今天有什么需要注意的吗？", today, Some(Lang::ZhHans));
    assert_eq!(ext_today.windows.len(), 1);
    assert_eq!(ext_today.windows[0].start, today);
    let r_today =
        retrieval::rank_fallback_with_context_trace_for_lang("今天有什么需要注意的吗？", None, &entries, now, 3, None).0;
    assert_eq!(r_today[0].id, "m_today");
}

#[tokio::test]
async fn v82_06_r_p0_2_no_skip_recall_gate_and_greeting_no_false_branch_b() {
    let store = Store::open(":memory:").await.unwrap();
    let s = mk_scope("uclaw");
    let p = mk_principal("uclaw");

    store
        .upsert_private_memory(
            p,
            mk_priv_upsert(
                "mem_cam",
                "客厅摄像头录像默认归档在NAS的 /surveillance/living_room 目录",
                vec!["监控回放".into()],
            ),
        )
        .await
        .unwrap();

    store
        .append_batch_with_options_and_refs(
            s.clone(),
            vec![
                MessageInput {
                    message_id: "u1".into(),
                    turn_id: "t_prev".into(),
                    role: Role::User,
                    content: "帮我查一下客厅摄像头录像的归档目录".into(),
                    lang: "zh-Hans".into(),
                },
                MessageInput {
                    message_id: "a1".into(),
                    turn_id: "t_prev".into(),
                    role: Role::Assistant,
                    content: "归档在 /surveillance/living_room 目录。".into(),
                    lang: "zh-Hans".into(),
                },
            ],
            false,
            None,
        )
        .await
        .unwrap();

    let qfail = QueueModel::new(json!({}));
    qfail.push(
        "select_memory",
        Err(agent_session_service::error::Error::ModelOutput),
    );
    qfail.push(
        "select_memory",
        Err(agent_session_service::error::Error::ModelOutput),
    );
    let recall = Recall::new(store, qfail, RecallConfig::default()).unwrap();

    let hit = recall
        .private_memory_with_options(s.clone(), "回放客厅摄像头录像", Some(5), Some(Lang::ZhHans))
        .await
        .unwrap();
    assert_eq!(hit["memories"].as_array().unwrap().len(), 1);
    assert_eq!(hit["memories"][0]["id"], "mem_cam");

    let thanks = recall
        .private_memory_with_options(s, "谢谢", Some(5), Some(Lang::ZhHans))
        .await
        .unwrap();
    assert!(
        thanks["memories"].as_array().unwrap().is_empty(),
        "pure greeting must not pull previous turn topic via Branch B: {thanks}"
    );
}

#[test]
fn v82_07_r_p0_3_future_relative_date_recall_and_stripped_month_token() {
    let today = NaiveDate::from_ymd_opt(2026, 12, 30).unwrap();
    let now = today
        .and_hms_opt(12, 0, 0)
        .unwrap()
        .and_local_timezone(chrono::Local)
        .earliest()
        .unwrap()
        .timestamp_millis();

    let entries = vec![
        mk_entry(
            "mem_tomorrow",
            "User booked an orthodontist checkup on 2026-12-31 at 10:00",
            &["clinic"],
            now - 86_400_000,
        ),
        mk_entry(
            "mem_next_week",
            "2027-01-07 下午两点在深圳总部参加年度架构评审",
            &["会议"],
            now - 86_400_000,
        ),
        mk_entry(
            "mem_last_month",
            "User replaced the attic insulation on 2026-11-14",
            &["renovation"],
            now - 40 * 86_400_000,
        ),
        mk_entry(
            "mem_warranty_noise",
            "Kitchen blender comes with a 6-month replacement warranty",
            &["appliance"],
            now - 10 * 86_400_000,
        ),
    ];

    for q_tmr in [
        "What are my plans tomorrow?",
        "明天有什么安排？",
        "Was steht morgen an?",
        "Quels sont mes projets demain ?",
    ] {
        let res =
            retrieval::rank_fallback_with_context_trace_for_lang(q_tmr, None, &entries, now, 3, None).0;
        assert!(
            res.iter().any(|e| e.id == "mem_tomorrow"),
            "future relative date query `{q_tmr}` must recall tomorrow's event, got {res:?}"
        );
    }

    let res_nw =
        retrieval::rank_fallback_with_context_trace_for_lang("下周有什么日程安排？", None, &entries, now, 3, None).0;
    assert!(
        res_nw.iter().any(|e| e.id == "mem_next_week"),
        "next week query must recall 2027-01-07 event, got {res_nw:?}"
    );

    let res_lm =
        retrieval::rank_fallback_with_context_trace_for_lang("What happened last month?", None, &entries, now, 3, None).0;
    assert!(
        res_lm.iter().any(|e| e.id == "mem_last_month"),
        "last month query must recall 2026-11-14 event"
    );
    assert!(
        !res_lm.iter().any(|e| e.id == "mem_warranty_noise"),
        "stripped date query must NOT match `6-month warranty` on residual token `month`"
    );
}

#[test]
fn v82_08_r_p0_4_md_kv_tier_parity_and_standing_preference_dietary_caution() {
    let today = NaiveDate::from_ymd_opt(2026, 12, 30).unwrap();
    let now = today
        .and_hms_opt(12, 0, 0)
        .unwrap()
        .and_local_timezone(chrono::Local)
        .earliest()
        .unwrap()
        .timestamp_millis();

    let mut kv_allergy = mk_entry(
        "kv_allergy",
        "家庭饮食红线：老人对海鲜和花生严重过敏，点餐严禁含虾蟹花生制品",
        &[],
        now - 30 * 86_400_000,
    );
    kv_allergy.namespace = "uclaw.md".into();
    kv_allergy.memory_key = "USER.md".into();

    let dated_diet = mk_entry(
        "dated_diet",
        "2026-05-01 起用户因体检医嘱改为严格低盐素食饮食偏好",
        &[],
        now - 20 * 86_400_000,
    );
    let unrelated = mk_entry("unrel", "书房打印机型号是兄弟HL-L2365DW", &[], now - 5 * 86_400_000);
    let bank = vec![unrelated, dated_diet, kv_allergy.clone()];

    let recalled =
        retrieval::rank_fallback_with_context_trace_for_lang("晚上请客点菜有什么忌口要注意？", None, &bank, now, 5, None).0;
    let ids: Vec<&str> = recalled.iter().map(|e| e.id.as_str()).collect();
    assert!(ids.contains(&"kv_allergy"), ".md KV allergy must be recalled via standing_preference_tier: {ids:?}");
    assert!(ids.contains(&"dated_diet"), "dated dietary preference shift must be recalled: {ids:?}");

    assert_eq!(memory::retention_tier_at(&kv_allergy, now, today), 4);
    let mut kv_ordinary_old = mk_entry(
        "kv_ordinary_old",
        "桌面壁纸主题记录为深色极简风",
        &[],
        now - 60 * 86_400_000,
    );
    kv_ordinary_old.namespace = "uclaw.md".into();
    kv_ordinary_old.memory_key = "STYLE.md".into();
    kv_ordinary_old.source_turn_id.clear();
    assert_eq!(
        memory::retention_tier_at(&kv_ordinary_old, now, today),
        1,
        "old ordinary .md KV entry must be Tier 1, never exempt Tier 5 or auto-Tier 4"
    );
}

#[tokio::test]
async fn v82_09_r_p0_5_public_media_triggers_and_put_create_time_refresh() {
    let store = Store::open(":memory:").await.unwrap();
    let p = mk_principal(DEFAULT_PUBLIC_AGENT);

    let created = store
        .upsert_public_memory(
            p.clone(),
            true,
            UpsertPublicMemoryInput {
                home_id: None,
                agent_id: None,
                memory_id: None,
                category: "media_preferences".into(),
                scope_type: None,
                memory_key: Some("music_genre".into()),
                value: json!({
                    "music_like": ["古典钢琴"],
                    "music_dislike": [],
                    "video_like": [],
                    "video_dislike": []
                }),
                expected_revision: None,
                source_turn_id: None,
            },
        )
        .await
        .unwrap();
    let mid = created["memory"]["memory_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let updated = store
        .upsert_public_memory(
            p,
            true,
            UpsertPublicMemoryInput {
                home_id: None,
                agent_id: None,
                memory_id: Some(mid),
                category: "media_preferences".into(),
                scope_type: None,
                memory_key: Some("music_genre".into()),
                value: json!({
                    "music_like": ["独立民谣", "播客"],
                    "music_dislike": [],
                    "video_like": [],
                    "video_dislike": []
                }),
                expected_revision: Some(1),
                source_turn_id: None,
            },
        )
        .await
        .unwrap();
    let today_ymd = chrono::Local::now().format("%Y/%m/%d").to_string();
    assert_eq!(updated["memory"]["create_time"], today_ymd);

    let recall = Recall::new(store, QueueModel::new(json!({})), RecallConfig::default()).unwrap();
    let s = mk_scope("uclaw");
    for media_q in [
        "给客厅音箱放点歌",
        "我想听播客",
        "Play some songs on the speakers",
        "Turn the speakers louder",
        "Spiel ein Lied im Wohnzimmer",
    ] {
        let pub_res = recall.shared_memory(s.clone(), media_q).await.unwrap();
        assert_eq!(
            pub_res["media_matched"], true,
            "query `{media_q}` must match media triggers, got {pub_res}"
        );
        let likes = pub_res["memories"]["media_preferences"]["music_like"]
            .as_array()
            .unwrap();
        assert!(
            likes.iter().any(|v| v == "独立民谣"),
            "query `{media_q}` must return updated media_preferences, got {pub_res}"
        );
    }
}

#[tokio::test]
async fn v82_10_a_p1_2_delete_thread_never_resets_sibling_running_jobs() {
    let store = Store::open(":memory:").await.unwrap();
    let mut scope_a = mk_scope("uclaw");
    scope_a.thread_id = "thr_delete_me".into();
    let mut scope_b = mk_scope("uclaw");
    scope_b.thread_id = "thr_keep_running".into();

    for (sc, tid) in [(&scope_a, "ta_1"), (&scope_b, "tb_1")] {
        store
            .append_batch_with_options_and_refs(
                sc.clone(),
                vec![MessageInput {
                    message_id: format!("{tid}_u"),
                    turn_id: tid.into(),
                    role: Role::User,
                    content: format!("请记住线程 {tid} 的重要项目编号 ZX-908"),
                    lang: "zh-Hans".into(),
                }],
                true,
                None,
            )
            .await
            .unwrap();
    }

    let first_claim = store.claim_job_kind("memory").await.unwrap().unwrap();
    let running_b = if first_claim.job.scope.thread_id == "thr_keep_running" {
        first_claim
    } else {
        store
            .finish_job(first_claim, MaintenanceUpdate::default())
            .await
            .unwrap();
        store
            .append_batch_with_options_and_refs(
                scope_a.clone(),
                vec![MessageInput {
                    message_id: "ta_2_u".into(),
                    turn_id: "ta_2".into(),
                    role: Role::User,
                    content: "线程A新增待取消任务".into(),
                    lang: "zh-Hans".into(),
                }],
                true,
                None,
            )
            .await
            .unwrap();
        let second_claim = store.claim_job_kind("memory").await.unwrap().unwrap();
        assert_eq!(second_claim.job.scope.thread_id, "thr_keep_running");
        second_claim
    };

    store.delete_thread(scope_a).await.unwrap();

    let concurrent_claim = store.claim_job_kind("memory").await.unwrap();
    assert!(
        concurrent_claim.is_none(),
        "deleting sibling thread must NEVER reset active running job on thr_keep_running back to pending"
    );

    store
        .finish_job(running_b, MaintenanceUpdate::default())
        .await
        .unwrap();
}

#[tokio::test]
async fn v82_11_a_p1_4_voice_thread_immutability_and_concurrent_storage_resilience() {
    let store = Store::open(":memory:").await.unwrap();
    let model = QueueModel::new(json!({"private":[]}));
    let recall = Arc::new(Recall::new(store.clone(), model, RecallConfig::default()).unwrap());
    let app = api::router(ApiState {
        store: store.clone(),
        recall,
        caller: AgentSocket {
            agent_id: "uclaw".into(),
            socket_path: PathBuf::from("/tmp/uclaw.sock"),
            allowed_uids: vec![],
            public_writer: false,
            admin: false,
        },
        wake: Arc::new(Notify::new()),
        request_timeout: Duration::from_secs(10),
        model_socket: PathBuf::from("/tmp/model.sock"),
    });

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let base_hdrs = [
        ("x-subject-kind", "user"),
        ("x-speaker-verification", "verified"),
        ("x-openid", "openid_v82"),
        ("x-home-id", "home:v82"),
    ];
    let (st_normal, _) = post_http_json(
        addr,
        "/v1/messages",
        &base_hdrs,
        json!({
            "thread_id": "thr_chat_default",
            "messages": [{
                "message_id": "m_chat_1",
                "turn_id": "t_chat_1",
                "role": "user",
                "content": "这是手机App上的常规文字会话"
            }]
        }),
    )
    .await;
    assert_eq!(st_normal, 200);

    let voice_hdrs = [
        ("x-subject-kind", "user"),
        ("x-speaker-verification", "verified"),
        ("x-openid", "openid_v82"),
        ("x-home-id", "home:v82"),
        ("x-session-source", "voice"),
    ];
    let (st_voice_mix, err_json) = post_http_json(
        addr,
        "/v1/messages",
        &voice_hdrs,
        json!({
            "thread_id": "thr_chat_default",
            "messages": [{
                "message_id": "m_voice_mix",
                "turn_id": "t_chat_2",
                "role": "user",
                "content": "音箱语音误写入已有默认文字线程"
            }]
        }),
    )
    .await;
    assert_eq!(st_voice_mix, 400);
    assert_eq!(err_json["error"]["code"], "immutable_thread_type");
    srv.abort();

    let mut handles = Vec::new();
    for w in 0..8 {
        let st = store.clone();
        handles.push(tokio::spawn(async move {
            let p = mk_principal("uclaw");
            st.upsert_private_memory(
                p,
                mk_priv_upsert(
                    &format!("conc_mem_{w}"),
                    &format!("并发写入稳定性验证记忆条目 {w}"),
                    vec![],
                ),
            )
            .await
            .unwrap();
        }));
    }
    for _ in 0..24 {
        let st = store.clone();
        handles.push(tokio::spawn(async move {
            let _ = st.private_with_touch_epoch(mk_scope("uclaw")).await.unwrap();
        }));
    }
    for h in handles {
        h.await.unwrap();
    }
}
