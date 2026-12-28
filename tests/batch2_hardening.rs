use agent_session_service::{
    config::Config,
    contract::{
        now_ms, CallerPrincipal, DreamDialogueMessage, DreamDialoguePage, Job, JobSnapshot,
        MaintenanceUpdate, MemoryEntry, MemoryKind, MemorySnapshot, MemoryUsage, Message,
        MessageInput, NoteDocument, NoteItem, Role, Scope, SecurityTier, SharedCategory,
        SubjectKind, Summary, Turn, DEFAULT_PUBLIC_AGENT, HOME_SHARED_OWNER,
    },
    dates::{
        infer_future_validity_date, resolve_validity_date_at_for_lang, Calendar, DateWindow,
    },
    error::{Error, Result},
    lang::Lang,
    langfuse::{LangfuseClient, LangfuseConfig},
    lifecycle::admit_extraction,
    memory_stages::dream,
    model::{Model, ModelCircuitBreaker, ModelConfig, QwenModel, TokenLimits},
    private_policy,
    recall::{Recall, RecallConfig},
    retrieval,
    shared::Policy,
    store::{
        memory_crud::{
            DeletePrivateMemoryInput, DeletePublicMemoryInput, ListPublicMemoriesInput,
            UpsertPrivateMemoryInput, UpsertPublicMemoryInput,
        },
        threads::ListThreadMessagesInput,
        SharedClearScope, Store,
    },
};
use async_trait::async_trait;
use chrono::NaiveDate;
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::{
    collections::BTreeSet,
    path::PathBuf,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};
use tempfile::TempDir;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, UnixListener},
};

fn test_scope(owner: &str, home: &str, thread: &str, agent: &str) -> Scope {
    Scope {
        owner_id: owner.into(),
        home_id: home.into(),
        thread_id: thread.into(),
        agent_id: agent.into(),
    }
}

fn verified_principal(scope: &Scope) -> CallerPrincipal {
    CallerPrincipal {
        owner_id: scope.owner_id.clone(),
        home_id: scope.home_id.clone(),
        agent_id: scope.agent_id.clone(),
        subject_kind: SubjectKind::User,
        security_tier: SecurityTier::Verified,
    }
}

fn model_cfg(socket_path: PathBuf) -> ModelConfig {
    ModelConfig {
        socket_path,
        endpoint: "/v1/chat/completions".into(),
        model: "Qwen3.5-4B-llm".into(),
        app_id: None,
        openid_env: None,
        max_response_bytes: 131_072,
        json_repair_retries: 2,
        token_limits: TokenLimits::default(),
        slots: Default::default(),
        background_concurrency: Some(1),
        prompt_language: Default::default(),
        prompt_version: Default::default(),
        max_context_tokens: 4096,
    }
}

fn make_entry(id: &str, text: &str, triggers: &[&str], now: i64) -> MemoryEntry {
    MemoryEntry {
        id: id.into(),
        text: text.into(),
        kind: MemoryKind::Memory,
        created_at_ms: now,
        create_time: "2026/12/23".into(),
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
            recall_count: 1,
            last_recalled_at_ms: Some(now),
            last_confirmed_at_ms: Some(now),
            last_reviewed_at_ms: None,
            retention_protected: false,
        },
        namespace: String::new(),
        memory_key: String::new(),
        row_revision: 1,
    }
}

struct UnusedModel;
#[async_trait]
impl Model for UnusedModel {
    async fn complete(&self, _: &str, _: Value, _: Duration) -> Result<Value> {
        Err(Error::Model)
    }
}

async fn read_http_req_unix(stream: &mut tokio::net::UnixStream) -> Value {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let header_end;
    loop {
        let n = stream.read(&mut tmp).await.unwrap();
        assert!(n > 0);
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            header_end = pos + 4;
            break;
        }
    }
    let headers = String::from_utf8_lossy(&buf[..header_end]);
    let content_len = headers
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case("content-length")
                .then(|| v.trim().parse::<usize>().ok())
                .flatten()
        })
        .unwrap_or(0);
    while buf.len() < header_end + content_len {
        let n = stream.read(&mut tmp).await.unwrap();
        assert!(n > 0);
        buf.extend_from_slice(&tmp[..n]);
    }
    serde_json::from_slice(&buf[header_end..header_end + content_len]).unwrap()
}

#[tokio::test]
async fn v18_schema_large_summary_jobs_uniqueness_and_thread_seq_paging() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("v18.sqlite");
    let store = Store::open(&db_path)
        .await
        .unwrap()
        .with_summary_max_bytes(8192);
    let s = test_scope("usr:v18", "home-1", "thr-v18", DEFAULT_PUBLIC_AGENT);

    let big_body = "这是超过旧4417字节上限的摘要测试内容。".repeat(100);
    assert!(big_body.len() > 4500 && big_body.len() < 8000);
    store
        .append(
            s.clone(),
            MessageInput {
                message_id: "m1".into(),
                turn_id: "t1".into(),
                ordinal: 0,
                role: Role::User,
                content: "第一轮消息内容，记录重要项目进度".into(),
                lang: "zh-Hans".into(),
            },
        )
        .await
        .unwrap();
    store
        .append(
            s.clone(),
            MessageInput {
                message_id: "m1a".into(),
                turn_id: "t1".into(),
                ordinal: 1,
                role: Role::Assistant,
                content: "好的，已记录。".into(),
                lang: "zh-Hans".into(),
            },
        )
        .await
        .unwrap();
    let sum_job = store.claim_job_kind("summary").await.unwrap().unwrap();
    let last_seq = sum_job.turn.messages.last().unwrap().seq;
    let doc = NoteDocument {
        version: 2,
        has_sections: true,
        lang: "zh-Hans".into(),
        summaries: vec![NoteItem {
            text: big_body.clone(),
            anchors: vec![],
            first_seq: 1,
            last_seq,
        }],
        ..Default::default()
    };
    let rendered = format!("##已经总结过的对话摘要:\n{big_body}\n\n##已经进行的对话精炼:\n");
    assert!(rendered.len() > 4500);
    store
        .finish_job(
            sum_job,
            MaintenanceUpdate {
                summary: Some(Summary {
                    text: rendered.clone(),
                    document: doc,
                    through_seq: last_seq,
                    revision: 0,
                    updated_at_ms: now_ms(),
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let (loaded_sum, _) = store.public_context(s.clone()).await.unwrap();
    assert_eq!(loaded_sum.text, rendered);

    let p = verified_principal(&s);
    for i in 2..=5 {
        store
            .append(
                s.clone(),
                MessageInput {
                    message_id: format!("m{i}"),
                    turn_id: format!("t{i}"),
                    ordinal: 0,
                    role: Role::User,
                    content: format!("消息 {i}"),
                    lang: "zh-Hans".into(),
                },
            )
            .await
            .unwrap();
    }
    let page1 = store
        .list_public_thread_messages(
            p.clone(),
            s.thread_id.clone(),
            ListThreadMessagesInput {
                limit: Some(2),
                offset: Some(0),
                order: Some("asc".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(page1.messages.len(), 2);
    assert!(page1.has_more);
    assert!(page1.messages[0].message_seq < page1.messages[1].message_seq);

    let page_all = store
        .list_public_thread_messages(
            p,
            s.thread_id.clone(),
            ListThreadMessagesInput {
                limit: Some(10),
                offset: Some(0),
                order: Some("asc".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(page_all.messages.len(), 6);
    assert!(!page_all.has_more);

    let conn = Connection::open(&db_path).unwrap();
    let ver: i64 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(ver, 20);
    let has_idx: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='index' AND name='jobs_active_unique')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(has_idx);
}

#[tokio::test]
async fn barrier_decoupling_tombstone_cursor_and_private_crud_hardening() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("barrier.sqlite");
    let store = Store::open(&db_path).await.unwrap();

    let scope_a = test_scope("usr:alice", "home-shared", "thr-a", DEFAULT_PUBLIC_AGENT);
    let scope_b = test_scope("usr:bob", "home-shared", "thr-b", "uclaw");

    store
        .append(
            scope_b.clone(),
            MessageInput {
                message_id: "b1".into(),
                turn_id: "tb1".into(),
                ordinal: 0,
                role: Role::User,
                content: "我对花生严重过敏".into(),
                lang: "zh-Hans".into(),
            },
        )
        .await
        .unwrap();

    store
        .purge_subject("usr:alice".into(), Some("home-shared".into()), true)
        .await
        .unwrap();

    let bob_job = store
        .claim_job_kind("memory")
        .await
        .unwrap()
        .expect("User A home purge must NOT cancel User B private job");
    assert_eq!(bob_job.job.scope.owner_id, "usr:bob");

    let now = now_ms();
    let bob_entry = make_entry("m_bob_allergy", "Bob 对花生严重过敏", &["忌口"], now);
    store
        .finish_job(
            bob_job,
            MaintenanceUpdate {
                memory_extracted: true,
                private: Some(MemorySnapshot {
                    entries: vec![bob_entry],
                    revision: 0,
                    changes_since_review: 1,
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let bob_priv = store.private(scope_b.clone()).await.unwrap();
    assert_eq!(bob_priv.entries.len(), 1);
    assert_eq!(bob_priv.entries[0].id, "m_bob_allergy");

    let p_a = verified_principal(&scope_a);
    let dup1 = store
        .upsert_public_memory(
            p_a.clone(),
            true,
            UpsertPublicMemoryInput {
                home_id: Some("home-shared".into()),
                agent_id: Some(DEFAULT_PUBLIC_AGENT.into()),
                memory_id: None,
                category: "device_aliases".into(),
                scope_type: None,
                memory_key: Some("baby_room".into()),
                value: json!({"alias": "宝宝房", "map": "次卧"}),
                expected_revision: None,
                source_turn_id: None,
            },
        )
        .await;
    assert!(dup1.is_ok(), "dup1 failed: {dup1:?}");
    let dup2_created = store
        .upsert_public_memory(
            p_a.clone(),
            true,
            UpsertPublicMemoryInput {
                home_id: Some("home-shared".into()),
                agent_id: Some(DEFAULT_PUBLIC_AGENT.into()),
                memory_id: None,
                category: "device_aliases".into(),
                scope_type: None,
                memory_key: Some("guest_room".into()),
                value: json!({"alias": "客房", "map": "北卧"}),
                expected_revision: None,
                source_turn_id: None,
            },
        )
        .await
        .unwrap();
    let dup2_uid = dup2_created["memory"]["memory_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let dup2_collide = store
        .upsert_public_memory(
            p_a.clone(),
            true,
            UpsertPublicMemoryInput {
                home_id: Some("home-shared".into()),
                agent_id: Some(DEFAULT_PUBLIC_AGENT.into()),
                memory_id: Some(dup2_uid),
                category: "device_aliases".into(),
                scope_type: None,
                memory_key: Some("baby_room".into()),
                value: json!({"alias": "宝宝房", "map": "主卧"}),
                expected_revision: Some(1),
                source_turn_id: None,
            },
        )
        .await;
    assert!(
        matches!(dup2_collide, Err(Error::Conflict("already_exists"))),
        "got: {dup2_collide:?}"
    );

    let p_b = verified_principal(&scope_b);
    let long_id = "x".repeat(120);
    let created = store
        .upsert_private_memory(
            p_b.clone(),
            UpsertPrivateMemoryInput {
                home_id: Some("home-shared".into()),
                agent_id: Some("uclaw".into()),
                id: Some(long_id.clone()),
                namespace: None,
                memory_key: None,
                text: "测试120字节ID对齐".into(),
                recall_triggers: Some(vec!["对齐测试".into()]),
                validity_date: None,
                expected_revision: None,
                source_thread_id: None,
                source_turn_id: None,
                lang: Some("zh-Hans".into()),
            },
        )
        .await;
    assert!(created.is_ok(), "120-byte ID within 128B cap must succeed");

    let too_long = "x".repeat(129);
    let rejected = store
        .upsert_private_memory(
            p_b.clone(),
            UpsertPrivateMemoryInput {
                home_id: Some("home-shared".into()),
                agent_id: Some("uclaw".into()),
                id: Some(too_long),
                namespace: None,
                memory_key: None,
                text: "超过128字节".into(),
                recall_triggers: None,
                validity_date: None,
                expected_revision: None,
                source_thread_id: None,
                source_turn_id: None,
                lang: Some("zh-Hans".into()),
            },
        )
        .await;
    assert!(matches!(rejected, Err(Error::Invalid(_))));

    let expired_past_grace = store
        .upsert_private_memory(
            p_b.clone(),
            UpsertPrivateMemoryInput {
                home_id: Some("home-shared".into()),
                agent_id: Some("uclaw".into()),
                id: Some("expired_old_item".into()),
                namespace: None,
                memory_key: None,
                text: "旧的过期临时记忆".into(),
                recall_triggers: None,
                validity_date: Some("2020/01/01".into()),
                expected_revision: None,
                source_thread_id: None,
                source_turn_id: None,
                lang: Some("zh-Hans".into()),
            },
        )
        .await;
    assert!(expired_past_grace.is_ok());
    let report = store
        .cleanup_expired_records_at(now_ms())
        .await
        .unwrap();
    assert!(report.expired_private_memories >= 1);

    let mut tomb_ids = Vec::new();
    for i in 0..3 {
        let up = store
            .upsert_public_memory(
                p_a.clone(),
                true,
                UpsertPublicMemoryInput {
                    home_id: Some("home-shared".into()),
                    agent_id: Some(DEFAULT_PUBLIC_AGENT.into()),
                    memory_id: None,
                    category: "reply_preferences".into(),
                    scope_type: None,
                    memory_key: Some(format!("rp_{i}")),
                    value: json!({"text": format!("简洁回答{i}")}),
                    expected_revision: None,
                    source_turn_id: None,
                },
            )
            .await
            .unwrap();
        let uid = up["memory"]["memory_id"].as_str().unwrap().to_owned();
        let raw_id = up["memory"]["id"].as_str().unwrap().to_owned();
        tomb_ids.push(raw_id);
        store
            .delete_public_memory(
                p_a.clone(),
                true,
                uid,
                DeletePublicMemoryInput {
                    home_id: Some("home-shared".into()),
                    category: Some("reply_preferences".into()),
                    expected_revision: None,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
    }
    tomb_ids.sort();
    let same_ts = now_ms() - 1000;
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute(
            "UPDATE shared_memories SET deleted_at_ms=?1 WHERE category='reply_preferences' AND deleted_at_ms IS NOT NULL",
            params![same_ts],
        )
        .unwrap();
    }
    let listed = store
        .list_public_memories(
            p_a,
            ListPublicMemoriesInput {
                home_id: Some("home-shared".into()),
                category: Some("reply_preferences".into()),
                include_tombstones_since_ms: Some(same_ts - 1),
                tombstone_cursor: Some(format!("{same_ts}|reply_preferences|{}", tomb_ids[0])),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let tombs = listed["tombstones"].as_array().unwrap();
    assert_eq!(tombs.len(), 2);
    assert!(tombs.iter().all(|t| t["id"] != tomb_ids[0]));
    assert!(listed["next_tombstone_cursor"].is_null());
    let _ = HOME_SHARED_OWNER;
}

#[tokio::test]
async fn circuit_drop_short_budget_sse_usage_and_config_validation() {
    let breaker = ModelCircuitBreaker::new(2, Duration::from_secs(30), Duration::from_secs(60));
    let p1 = breaker.try_acquire().unwrap();
    drop(p1);
    let p2 = breaker.try_acquire().unwrap();
    drop(p2);
    assert!(
        !breaker.is_open(),
        "dropping unsettled permits on cancellation must NOT trip circuit"
    );

    let b2 = ModelCircuitBreaker::new(1, Duration::from_millis(50), Duration::from_secs(1));
    b2.try_acquire().unwrap().record_infra_failure();
    assert!(b2.is_open());
    tokio::time::sleep(Duration::from_millis(70)).await;
    let probe = b2.try_acquire().expect("half-open probe");
    drop(probe);
    assert!(
        b2.try_acquire().is_some(),
        "dropping unsettled half-open probe must release probe slot without re-opening"
    );

    let dir = TempDir::new().unwrap();
    let sock = dir.path().join("short_budget.sock");
    let listener = UnixListener::bind(&sock).unwrap();
    let srv = tokio::spawn(async move {
        for _ in 0..4 {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let _ = read_http_req_unix(&mut stream).await;
            tokio::time::sleep(Duration::from_millis(350)).await;
            let body = "data: {\"choices\":[{\"delta\":{\"content\":\"{\\\"ids\\\":[]}\"},\"finish_reason\":\"stop\"}]}\n\ndata: {\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":5,\"total_tokens\":15}}\n\ndata: [DONE]\n\n";
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(resp.as_bytes()).await;
        }
    });
    let fg_breaker = Arc::new(ModelCircuitBreaker::new(
        2,
        Duration::from_secs(30),
        Duration::from_secs(60),
    ));
    let model = QwenModel::new(model_cfg(sock))
        .unwrap()
        .with_circuit_breakers(
            fg_breaker.clone(),
            Arc::new(ModelCircuitBreaker::default_background()),
        );
    for _ in 0..3 {
        let err = model
            .complete(
                "select_memory",
                json!({"lang":"zh-Hans","query":"测试","candidates":{}}),
                Duration::from_millis(100),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, Error::Deadline));
    }
    assert!(
        !fg_breaker.is_open(),
        "ultra-short caller budget < 1000ms must NOT trip global foreground circuit"
    );
    let ok = model
        .complete(
            "select_memory",
            json!({"lang":"zh-Hans","query":"测试","candidates":{}}),
            Duration::from_secs(2),
        )
        .await
        .expect("SSE trailing usage-only chunk must succeed");
    assert_eq!(ok["ids"], json!([]));
    srv.abort();

    let base = include_str!("../config/service.example.toml");
    let bad_timeout = base.replace("request_timeout_ms = 30000", "request_timeout_ms = 4500");
    assert!(Config::parse(&bad_timeout).is_err());
    let bad_limit = base.replace("note_compress = 1400", "note_compress = 5000");
    assert!(Config::parse(&bad_limit).is_err());
}

#[tokio::test]
async fn langfuse_negative_cache_and_flush_shutdown_ack_safety() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let prompt_hits = Arc::new(AtomicUsize::new(0));
    let hits_srv = prompt_hits.clone();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).await.unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);
            let resp = if req.contains("/api/public/v2/prompts/") {
                hits_srv.fetch_add(1, Ordering::SeqCst);
                "HTTP/1.1 404 Not Found\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}"
            } else {
                "HTTP/1.1 207 Multi-Status\r\nContent-Type: application/json\r\nContent-Length: 25\r\nConnection: close\r\n\r\n{\"errors\":[{\"id\":\"e1\"}]}"
            };
            let _ = stream.write_all(resp.as_bytes()).await;
        }
    });

    let cfg = LangfuseConfig {
        enabled: true,
        host: format!("http://{addr}"),
        prompt_management_enabled: true,
        prompt_cache_ttl_secs: 60,
        timeout_ms: 1000,
        ..Default::default()
    };
    let client = LangfuseClient::with_credentials(cfg, "pk-test", "sk-test");
    let r1 = client
        .resolve_prompt("select_memory", false, "LOCAL_PROMPT")
        .await;
    assert_eq!(r1.source, "local_fallback");
    let r2 = client
        .resolve_prompt("select_memory", false, "LOCAL_PROMPT")
        .await;
    assert_eq!(r2.source, "local_fallback");
    assert_eq!(
        prompt_hits.load(Ordering::SeqCst),
        1,
        "negative cache must prevent repeated 404 stalls"
    );

    let (f_res, s_res) = tokio::join!(
        tokio::time::timeout(Duration::from_secs(2), client.flush()),
        tokio::time::timeout(Duration::from_secs(2), client.shutdown()),
    );
    assert!(f_res.is_ok(), "flush must not deadlock with concurrent shutdown");
    assert!(s_res.is_ok(), "shutdown must never be swallowed by flush");
    server.abort();
}

#[test]
fn policy_dates_notes_dream_and_retrieval_hardening() {
    let policy = Policy::default_cached().unwrap();
    assert!(!policy.contains_credentials("大门密码锁换成了凯迪仕K20"));
    assert!(policy.contains_credentials("大门密码锁的密码是123456"));

    assert!(!policy
        .eligible_upserts(&["La riparazione del tetto è prevista per martedì."])
        .contains(&"volume_preference"));
    assert!(!policy
        .eligible_upserts(&["每月咖啡预算上限300元"])
        .contains(&"volume_preference"));
    assert!(policy
        .eligible_upserts(&["以后音箱音量上限控制在40以内"])
        .contains(&"volume_preference"));

    assert!(policy.user_allows_delete(&["我把射箭取消了，别忘了明天复诊"]));
    assert!(!policy.user_allows_delete(&["我喜欢喝燕麦奶，千万不要删掉这条偏好"]));
    assert!(policy.user_allows_delete(&["Could you delete my old gym membership?"]));
    assert!(!policy.user_allows_delete(&["If I ask you to delete my gym membership?"]));

    let pp = private_policy::rules().unwrap();
    assert!(pp.noise_only("OK. Thanks."));
    assert!(!pp.noise_only("Version 2.0 is installed."));

    let today = NaiveDate::from_ymd_opt(2026, 3, 10).unwrap();
    assert_eq!(
        resolve_validity_date_at_for_lang("15 ago", today, Some(Lang::Es)).unwrap(),
        "2026/08/15"
    );
    assert!(resolve_validity_date_at_for_lang("vor 3 Tagen um 10 Uhr", today, Some(Lang::De)).is_err());
    assert_eq!(
        infer_future_validity_date("下周搬去上海定居", "下周搬去上海定居", today, Some(Lang::ZhHans)),
        None
    );
    assert_eq!(
        infer_future_validity_date(
            "昨天买了票，明天下午出发去杭州",
            "明天下午出发去杭州",
            today,
            Some(Lang::ZhHans)
        ),
        Some("2026/03/11".into())
    );
    let win = DateWindow {
        start: today,
        end: today,
    };
    let (s_ms, e_ms) = win.millis_local().unwrap();
    assert!(e_ms > s_ms);

    let now = now_ms();
    let mut kv_entry = make_entry("kv_1", &"这是一篇很长的笔记内容。".repeat(400), &[], now);
    kv_entry.namespace = "uclaw".into();
    kv_entry.memory_key = "MEMORY.md".into();
    let normal_entry = make_entry("m_norm", "用户喜欢浅烘咖啡", &["手冲"], now);
    let scope = test_scope("usr:dream", "home-1", "thr-1", "uclaw");
    let snap = JobSnapshot {
        job: Job {
            id: 1,
            scope: scope.clone(),
            turn_id: "t1".into(),
            message_seq: 1,
            kind: "dream".into(),
            generation: 1,
            attempts: 1,
        },
        turn: Turn {
            turn_id: "t1".into(),
            completed_at_ms: now,
            messages: vec![Message {
                seq: 1,
                created_at_ms: now,
                memory_extracted: false,
                input: MessageInput {
                    message_id: "m1".into(),
                    turn_id: "t1".into(),
                    ordinal: 0,
                    role: Role::User,
                    content: "我把咖啡换成了深烘意式豆".into(),
                    lang: "zh-Hans".into(),
                },
            }],
        },
        recent_turns: vec![],
        shared: vec![],
        private: MemorySnapshot {
            entries: vec![kv_entry.clone(), normal_entry.clone()],
            revision: 1,
            changes_since_review: 5,
            ..Default::default()
        },
        summary: Summary::default(),
        dream: DreamDialoguePage {
            after_seq: 0,
            end_seq: 1,
            through_seq: 1,
            last_dream_at_ms: 0,
            messages: vec![DreamDialogueMessage {
                seq: 1,
                thread_id: "thr-1".into(),
                turn_id: "t1".into(),
                role: Role::User,
                content: "我把咖啡换成了深烘意式豆".into(),
                created_at_ms: now,
            }],
        },
    };
    let dream_payload = dream::input(&snap);
    let kv_sent = dream_payload["memory"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["text"].as_str().unwrap().starts_with("这是一篇很长的笔记内容"))
        .unwrap();
    assert!(kv_sent["text"].as_str().unwrap().len() <= 512);

    let mut ext_snap = snap.clone();
    ext_snap.job.kind = "memory".into();
    let ext_upd = admit_extraction(
        &ext_snap,
        json!({"private":[{
            "operation": "update",
            "target_ids": ["kv_1"],
            "text": "用户把咖啡换成了深烘意式豆",
            "recall_triggers": ["咖啡豆"],
            "validity_date": "",
            "evidence": "我把咖啡换成了深烘意式豆"
        }]}),
        policy,
    )
    .unwrap();
    let after_entries = ext_upd.private.unwrap().entries;
    assert!(
        after_entries.iter().any(|e| e.id == "kv_1" && e.is_kv_entry()),
        "KV entry must remain untouched"
    );
    assert!(
        after_entries
            .iter()
            .any(|e| !e.is_kv_entry() && e.text.contains("深烘意式豆")),
        "new fact must be inserted instead of silently dropped"
    );

    let vertical_entries: Vec<MemoryEntry> = (0..12)
        .map(|i| {
            if i < 9 {
                make_entry(&format!("c{i}"), &format!("手冲咖啡参数记录第{i}条：水温92度"), &[], now)
            } else {
                make_entry(&format!("t{i}"), &format!("绿茶冲泡温度记录第{i}条：水温80度"), &[], now)
            }
        })
        .collect();
    let scores = retrieval::bm25f_scores_for_lang("咖啡", &vertical_entries, Some(Lang::ZhHans));
    assert!(
        scores[0] > 0.0 && scores[9] == 0.0,
        "vertical domain df=9/12 must not collapse to all-zero scores"
    );

    let mut sel = vec![
        make_entry("e1", "user prefers drinking hot espresso coffee every single morning at home", &[], now),
        make_entry("e2", "user prefers drinking hot americano coffee every single morning at home", &[], now),
    ];
    let cands = sel.clone();
    retrieval::disambiguate("I want an americano", &mut sel, &cands);
    assert_eq!(sel.len(), 1);
    assert_eq!(sel[0].id, "e2");

    let good_turn = Turn {
        turn_id: "t_earbuds".into(),
        completed_at_ms: now - 10_000,
        messages: vec![Message {
            seq: 1,
            created_at_ms: now - 10_000,
            memory_extracted: false,
            input: MessageInput {
                message_id: "me1".into(),
                turn_id: "t_earbuds".into(),
                ordinal: 0,
                role: Role::User,
                content: "森海塞尔蓝牙耳机保修期是两年，发票在书房抽屉".into(),
                lang: "zh-Hans".into(),
            },
        }],
    };
    let (reranked, needs_fb) = retrieval::rerank_model_context_turns(
        "那个蓝牙耳机的保修期是多久？",
        "那个蓝牙耳机的保修期是多久？",
        &["蓝牙耳机".into(), "保修期".into()],
        Some("今天下午要去超市买牛奶和面包"),
        &BTreeSet::new(),
        vec![good_turn],
        5,
        Some(Lang::ZhHans),
    );
    assert!(!needs_fb, "high-confidence LLM plan hit must not be discarded by unrelated prev turn");
    assert_eq!(reranked.len(), 1);
}

#[tokio::test]
async fn default_lang_summary_pending_and_fused_recall_dedup_before_truncate() {
    let store = Store::open(":memory:")
        .await
        .unwrap()
        .with_default_lang(Lang::De)
        .with_summary_enabled(false);
    let s = test_scope("usr:fused", "home-1", "thr-fused", "uclaw");

    let res = store
        .append(
            s.clone(),
            MessageInput {
                message_id: "m_code".into(),
                turn_id: "t_code".into(),
                ordinal: 0,
                role: Role::User,
                content: "MRO-800G".into(),
                lang: String::new(),
            },
        )
        .await
        .unwrap();
    assert!(res["message_seq"].as_i64().unwrap_or(0) > 0);
    store
        .append(
            s.clone(),
            MessageInput {
                message_id: "m_code_a".into(),
                turn_id: "t_code".into(),
                ordinal: 1,
                role: Role::Assistant,
                content: "OK".into(),
                lang: String::new(),
            },
        )
        .await
        .unwrap();
    let recent = store.recent(s.clone(), false, 1).await.unwrap();
    assert_eq!(recent[0].messages[0].input.lang, "de");

    let mut cfg = RecallConfig::default();
    assert_eq!(cfg.timezone, "local");
    assert!(cfg.validate().is_ok());
    cfg.timezone = "Asia/Shanghai".into();
    assert!(cfg.validate().is_ok());
    cfg.timezone = "Mars".into();
    assert!(cfg.validate().is_err());

    let recall = Recall::new(store.clone(), Arc::new(UnusedModel), RecallConfig::default()).unwrap();
    let pub_ctx = recall.public_context(s.clone()).await.unwrap();
    assert_eq!(pub_ctx["summary_pending"], false);

    let s2 = test_scope("usr:fused2", "home-1", "thr-fused2", "uclaw");
    for i in 1..=6 {
        store
            .append(
                s2.clone(),
                MessageInput {
                    message_id: format!("fm{i}"),
                    turn_id: format!("ft{i}"),
                    ordinal: 0,
                    role: Role::User,
                    content: format!("关于星海项目预算核对第{i}轮记录，预算20万元"),
                    lang: "zh-Hans".into(),
                },
            )
            .await
            .unwrap();
        store
            .append(
                s2.clone(),
                MessageInput {
                    message_id: format!("fma{i}"),
                    turn_id: format!("ft{i}"),
                    ordinal: 1,
                    role: Role::Assistant,
                    content: format!("已确认星海项目第{i}轮预算。"),
                    lang: "zh-Hans".into(),
                },
            )
            .await
            .unwrap();
    }
    let fused = recall
        .fused_recall_with_options(s2, "星海项目预算", 2, 2, 4096, Some(Lang::ZhHans))
        .await
        .unwrap();
    assert_eq!(fused["degraded"], false);
    assert_eq!(fused["recent_turns"].as_array().unwrap().len(), 2);
    assert_eq!(
        fused["private_context"]["turn_count"], 2,
        "dedup-before-truncate must preserve full max_turns=2 of older historical turns"
    );
}

#[tokio::test]
async fn cross_review_closure_regressions() {
    let policy = Policy::default_cached().unwrap();
    assert!(policy.user_allows_delete(&["别忘了，帮我删掉旧的音量上限"]));
    assert!(policy.user_allows_delete(&["别忘了复诊，把射箭取消了"]));
    assert!(policy.user_allows_delete(&["不要叫我老板了，删掉这个称呼"]));
    assert!(policy.user_allows_delete(&["帮我把特别要求取消了"]));
    assert!(!policy.user_allows_delete(&["不要删掉旧的音量上限"]));
    assert!(!policy.user_allows_delete(&["别把旧别名删掉"]));
    assert!(policy.forget_is_asserted(
        "Could you delete my volume cap?",
        &["Could you delete my volume cap?"],
    ));
    assert!(policy.forget_is_asserted(
        "Kannst du bitte mein Lautstärkelimit löschen?",
        &["Kannst du bitte mein Lautstärkelimit löschen?"],
    ));
    assert!(policy.forget_is_asserted(
        "你能帮我把旧别名删掉吗？",
        &["你能帮我把旧别名删掉吗？"],
    ));
    assert!(!policy.forget_is_asserted(
        "假如让你删除音量上限呢？",
        &["假如让你删除音量上限呢？"],
    ));
    assert!(!policy.forget_is_asserted(
        "If I move to Seattle next year, forget my address.",
        &["If I move to Seattle next year, forget my address."],
    ));
    assert!(!policy.forget_is_asserted(
        "Si me mudo el año que viene, olvida mi dirección.",
        &["Si me mudo el año que viene, olvida mi dirección."],
    ));
    assert!(policy.forget_is_asserted(
        "别忘了复诊，帮我删掉旧别名",
        &["别忘了复诊，帮我删掉旧别名"],
    ));

    let cal = Calendar::new().unwrap();
    let today = NaiveDate::from_ymd_opt(2026, 12, 23).unwrap();
    let en_set = cal.extract_fallback_dates_for_lang(
        "Did I buy a set of spare keys?",
        today,
        Some(Lang::En),
    );
    assert!(
        en_set.windows.is_empty(),
        "Italian abbreviated month 'set' must not hijack English 'a set': {:?}",
        en_set.windows
    );
    assert_eq!(
        infer_future_validity_date(
            "Yesterday I booked a flight. Tomorrow I fly to Rome.",
            "Fly to Rome tomorrow",
            today,
            Some(Lang::En),
        ),
        Some("2026/12/24".to_owned()),
    );

    let now = now_ms();
    let mut umlaut = vec![
        make_entry("u1", "Our trusted family dentist is Doctor Müller downtown every year", &[], now),
        make_entry("u2", "Our trusted family dentist is Doctor Möller downtown every year", &[], now),
    ];
    let umlaut_cands = umlaut.clone();
    retrieval::disambiguate("Appointment with Möller", &mut umlaut, &umlaut_cands);
    assert_eq!(umlaut.len(), 1);
    assert_eq!(umlaut[0].id, "u2");

    let mut suffix_pair = vec![
        make_entry("s1", "Remember that sister Anna lives in Berlin near the park", &[], now),
        make_entry("s2", "Remember that sister Hanna lives in Berlin near the park", &[], now),
    ];
    let suffix_cands = suffix_pair.clone();
    retrieval::disambiguate("Where does Hanna live?", &mut suffix_pair, &suffix_cands);
    assert_eq!(suffix_pair.len(), 1);
    assert_eq!(suffix_pair[0].id, "s2");

    let dir = TempDir::new().unwrap();
    let sock_path = dir.path().join("utf8_fence.sock");
    let listener = UnixListener::bind(&sock_path).unwrap();
    let server = tokio::spawn(async move {
        let replies = [
            "```说明\n{\"shared\":[]}\n```",
            "```JSON\n{\"shared\":[]}\n```",
        ];
        for reply in replies {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let _req = read_http_req_unix(&mut stream).await;
            let chunk = json!({
                "choices": [{
                    "finish_reason": "stop",
                    "delta": {"content": reply}
                }]
            })
            .to_string();
            let body = format!("data: {chunk}\n\ndata: [DONE]\n\n");
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(resp.as_bytes()).await.unwrap();
        }
    });
    let model = QwenModel::new(model_cfg(sock_path)).unwrap();
    let recovered = model
        .complete("extract_public_memory", json!({"messages": []}), Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(recovered, json!({"shared": []}));
    server.await.unwrap();

    let store = Store::open(":memory:").await.unwrap();
    let s_pub = test_scope("usr:cr", "home-cr", "thr-pub", DEFAULT_PUBLIC_AGENT);
    let p_pub = verified_principal(&s_pub);
    let created_a = store
        .upsert_public_memory(
            p_pub.clone(),
            true,
            UpsertPublicMemoryInput {
                home_id: Some("home-cr".into()),
                agent_id: Some(DEFAULT_PUBLIC_AGENT.into()),
                memory_id: None,
                category: "reply_preferences".into(),
                scope_type: None,
                memory_key: Some("concise_key".into()),
                value: json!({"text": "简短回答"}),
                expected_revision: None,
                source_turn_id: None,
            },
        )
        .await
        .unwrap();
    let uid_a = created_a["memory"]["memory_id"].as_str().unwrap().to_owned();
    store
        .delete_public_memory(
            p_pub.clone(),
            true,
            uid_a.clone(),
            DeletePublicMemoryInput {
                home_id: Some("home-cr".into()),
                category: Some("reply_preferences".into()),
                expected_revision: None,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    store
        .upsert_public_memory(
            p_pub.clone(),
            true,
            UpsertPublicMemoryInput {
                home_id: Some("home-cr".into()),
                agent_id: Some(DEFAULT_PUBLIC_AGENT.into()),
                memory_id: None,
                category: "reply_preferences".into(),
                scope_type: None,
                memory_key: Some("concise_key".into()),
                value: json!({"text": "分点回答"}),
                expected_revision: None,
                source_turn_id: None,
            },
        )
        .await
        .unwrap();
    let revive_conflict = store
        .upsert_public_memory(
            p_pub.clone(),
            true,
            UpsertPublicMemoryInput {
                home_id: Some("home-cr".into()),
                agent_id: Some(DEFAULT_PUBLIC_AGENT.into()),
                memory_id: Some(uid_a),
                category: "reply_preferences".into(),
                scope_type: None,
                memory_key: None,
                value: json!({"text": "详细回答"}),
                expected_revision: None,
                source_turn_id: None,
            },
        )
        .await;
    assert!(
        matches!(revive_conflict, Err(Error::Conflict("already_exists"))),
        "reviving tombstoned row onto active key must return 409 already_exists, got {revive_conflict:?}"
    );

    let cursor_only = store
        .list_public_memories(
            p_pub.clone(),
            ListPublicMemoriesInput {
                home_id: Some("home-cr".into()),
                category: None,
                scope_type: Some("user".into()),
                include_tombstones_since_ms: None,
                tombstone_cursor: Some("0|a|a".into()),
            },
        )
        .await
        .unwrap();
    assert!(
        !cursor_only["tombstones"].as_array().unwrap().is_empty(),
        "tombstone_cursor without include_tombstones_since_ms must still return tombstones"
    );

    let s_uclaw = test_scope("usr:cr", "home-cr", "thr-uclaw", "uclaw");
    store
        .append(
            s_uclaw.clone(),
            MessageInput {
                message_id: "uc1".into(),
                turn_id: "tuc1".into(),
                ordinal: 0,
                role: Role::User,
                content: "我对海鲜过敏".into(),
                lang: "zh-Hans".into(),
            },
        )
        .await
        .unwrap();
    store.clear_memory(s_pub.clone(), true).await.unwrap();
    let uclaw_job = store
        .claim_job_kind("memory")
        .await
        .unwrap()
        .expect("clear_memory(shared=true) must NOT cancel uclaw's pending private memory job");
    assert_eq!(uclaw_job.job.scope.agent_id, "uclaw");

    let p_uclaw = verified_principal(&s_uclaw);
    let long_del = store
        .delete_private_memory_by_id(
            p_uclaw,
            "a".repeat(129),
            DeletePrivateMemoryInput::default(),
        )
        .await;
    assert!(matches!(long_del, Err(Error::Invalid("invalid_memory_id"))));

    let s_rel = test_scope("usr:rel", "home-rel", "thr-rel", "uclaw");
    let turns_data = [
        ("rt1", "今天聊了一下普通天气和日常安排，提到一次极光计划"),
        ("rt2", "昨天顺便看了一下电影和晚饭菜单，顺带提过极光计划"),
        ("rt3", "极光计划的核心预算审批表、极光计划的里程碑节点以及极光计划的负责人都在三楼档案柜"),
        ("rt4", "晚上想吃牛肉面还是饺子"),
        ("rt5", "明天记得带雨伞出门"),
    ];
    for (idx, (tid, content)) in turns_data.iter().enumerate() {
        store
            .append(
                s_rel.clone(),
                MessageInput {
                    message_id: format!("rm{idx}u"),
                    turn_id: (*tid).into(),
                    ordinal: 0,
                    role: Role::User,
                    content: (*content).into(),
                    lang: "zh-Hans".into(),
                },
            )
            .await
            .unwrap();
        store
            .append(
                s_rel.clone(),
                MessageInput {
                    message_id: format!("rm{idx}a"),
                    turn_id: (*tid).into(),
                    ordinal: 1,
                    role: Role::Assistant,
                    content: "好的，已记录。".into(),
                    lang: "zh-Hans".into(),
                },
            )
            .await
            .unwrap();
    }
    let recall = Recall::new(store.clone(), Arc::new(UnusedModel), RecallConfig::default()).unwrap();
    let fused_rel = recall
        .fused_recall_with_options(
            s_rel,
            "极光计划的预算审批表和里程碑节点负责人",
            2,
            2,
            4096,
            Some(Lang::ZhHans),
        )
        .await
        .unwrap();
    let returned_ids: Vec<&str> = fused_rel["private_context"]["turns"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["turn_id"].as_str())
        .collect();
    assert!(
        returned_ids.contains(&"rt3"),
        "fused_recall must preserve #1 best BM25 match rt3 before chronological sort, got {returned_ids:?}"
    );
}

#[tokio::test]
async fn p0_1_to_p0_6_final_hardening_regressions() {
    let now = now_ms();

    let mut md_lines = vec!["# UClaw Workspace Memory".to_owned()];
    for i in 0..110 {
        md_lines.push(format!(
            "- Log entry #{i}: routine workspace check completed on node-{i} with standard defaults."
        ));
    }
    md_lines.push("- Production NAS backup tunnel listens on port 9443 via wireguard-nas01.".to_owned());
    for i in 110..150 {
        md_lines.push(format!(
            "- Archival note #{i}: general project maintenance reminder without secrets."
        ));
    }
    let big_md = md_lines.join("\n");
    assert!(big_md.len() > 10_000 && big_md.len() < 16_384);

    let preview = retrieval::query_centered_preview(
        &big_md,
        "What port does the production NAS backup tunnel use?",
        Some(Lang::En),
        512,
    );
    assert!(preview.len() <= 530, "preview too long: {}", preview.len());
    assert!(
        preview.contains("9443") && preview.contains("wireguard-nas01"),
        "query-centered preview must capture mid-document match, got: {preview}"
    );

    let mut bank = Vec::new();
    for i in 0..25 {
        bank.push(make_entry(
            &format!("short_{i}"),
            &format!("Routine short personal note number {i} about daily groceries and weather"),
            &["daily"],
            now,
        ));
    }
    let mut kv_entry = make_entry("kv_md", &big_md, &[], now);
    kv_entry.namespace = "uclaw".into();
    kv_entry.memory_key = "MEMORY.md".into();
    bank.push(kv_entry);
    let (fb_hits, fb_trace) = retrieval::rank_fallback_with_context_trace_for_lang(
        "wireguard-nas01 backup tunnel port 9443",
        None,
        &bank,
        now,
        3,
        Some(Lang::En),
    );
    assert_eq!(fb_trace.branch, "current_primary");
    assert!(
        fb_hits.iter().any(|e| e.id == "kv_md"),
        "16 KiB KV .md entry must remain recallable in BM25F fallback, trace={fb_trace:?}"
    );

    let dir = TempDir::new().unwrap();
    let sock_select = dir.path().join("select_preview.sock");
    let listener_sel = UnixListener::bind(&sock_select).unwrap();
    let captured_len = Arc::new(AtomicUsize::new(0));
    let cap_clone = captured_len.clone();
    let srv_sel = tokio::spawn(async move {
        let (mut stream, _) = listener_sel.accept().await.unwrap();
        let req = read_http_req_unix(&mut stream).await;
        let user_msg = req["messages"][1]["content"].as_str().unwrap_or("");
        cap_clone.store(user_msg.len(), Ordering::SeqCst);
        let chunk = json!({
            "choices": [{
                "finish_reason": "stop",
                "delta": {"content": "{\"ids\":[\"c0\"]}"}
            }]
        })
        .to_string();
        let body = format!("data: {chunk}\n\ndata: [DONE]\n\n");
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        stream.write_all(resp.as_bytes()).await.unwrap();
    });
    let store_sel = Store::open(":memory:").await.unwrap();
    let s_uclaw = test_scope("usr:p01", "home-p01", "thr-p01", "uclaw");
    let p_uclaw = verified_principal(&s_uclaw);
    store_sel
        .upsert_private_memory(
            p_uclaw,
            UpsertPrivateMemoryInput {
                home_id: Some("home-p01".into()),
                agent_id: Some("uclaw".into()),
                id: None,
                namespace: Some("uclaw".into()),
                memory_key: Some("MEMORY.md".into()),
                text: big_md.clone(),
                recall_triggers: None,
                validity_date: None,
                expected_revision: None,
                source_thread_id: None,
                source_turn_id: None,
                lang: Some("en".into()),
            },
        )
        .await
        .unwrap();
    let qwen_sel = Arc::new(QwenModel::new(model_cfg(sock_select)).unwrap());
    let recall_sel = Recall::new(store_sel, qwen_sel, RecallConfig::default()).unwrap();
    let recalled = recall_sel
        .private_memory_with_options(
            s_uclaw,
            "What port does wireguard-nas01 backup tunnel use?",
            Some(4000),
            Some(Lang::En),
        )
        .await
        .unwrap();
    srv_sel.await.unwrap();
    assert_eq!(recalled["degraded"], false);
    assert!(
        captured_len.load(Ordering::SeqCst) < 2000,
        "select_memory wire payload must send bounded preview, got {} bytes",
        captured_len.load(Ordering::SeqCst)
    );
    assert_eq!(
        recalled["memories"][0]["text"].as_str().unwrap(),
        big_md,
        "recalled KV memory must still return full untruncated .md content"
    );

    let sock_hang = dir.path().join("hang_cb.sock");
    let listener_hang = UnixListener::bind(&sock_hang).unwrap();
    let srv_hang = tokio::spawn(async move {
        for _ in 0..4 {
            let Ok((mut stream, _)) = listener_hang.accept().await else {
                break;
            };
            let _ = read_http_req_unix(&mut stream).await;
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    });
    let fg_cb = Arc::new(ModelCircuitBreaker::new(
        2,
        Duration::from_secs(30),
        Duration::from_secs(60),
    ));
    let qwen_hang = Arc::new(
        QwenModel::new(model_cfg(sock_hang))
            .unwrap()
            .with_circuit_breakers(
                fg_cb.clone(),
                Arc::new(ModelCircuitBreaker::default_background()),
            ),
    );
    let store_hang = Store::open(":memory:").await.unwrap();
    let s_hang = test_scope("usr:p02", "home-p02", "thr-p02", "uclaw");
    let p_hang = verified_principal(&s_hang);
    store_hang
        .upsert_private_memory(
            p_hang,
            UpsertPrivateMemoryInput {
                home_id: Some("home-p02".into()),
                agent_id: Some("uclaw".into()),
                id: None,
                namespace: None,
                memory_key: None,
                text: "用户对花生严重过敏".into(),
                recall_triggers: Some(vec!["忌口".into()]),
                validity_date: None,
                expected_revision: None,
                source_thread_id: None,
                source_turn_id: None,
                lang: Some("zh-Hans".into()),
            },
        )
        .await
        .unwrap();
    let recall_hang = Recall::new(store_hang, qwen_hang, RecallConfig::default()).unwrap();
    for _ in 0..2 {
        let r = recall_hang
            .private_memory_with_options(
                s_hang.clone(),
                "我有什么忌口？",
                Some(1050),
                Some(Lang::ZhHans),
            )
            .await
            .unwrap();
        assert_eq!(r["degraded"], true);
    }
    assert!(
        fg_cb.is_open(),
        "LLM hangs >= 1000ms must settle inside QwenModel::complete and trip foreground circuit breaker"
    );
    srv_hang.abort();

    let db_p03 = dir.path().join("p03_p04.sqlite");
    let store_p03 = Store::open(&db_p03).await.unwrap();
    let s_alice = test_scope("usr:alice", "home-p03", "thr-a", DEFAULT_PUBLIC_AGENT);
    let p_alice = verified_principal(&s_alice);
    store_p03
        .upsert_public_memory(
            p_alice.clone(),
            true,
            UpsertPublicMemoryInput {
                home_id: Some("home-p03".into()),
                agent_id: Some(DEFAULT_PUBLIC_AGENT.into()),
                memory_id: None,
                category: "device_aliases".into(),
                scope_type: Some("home".into()),
                memory_key: Some("star_lamp".into()),
                value: json!({"alias": "星空灯", "map": "阳光房灯"}),
                expected_revision: None,
                source_turn_id: None,
            },
        )
        .await
        .unwrap();
    store_p03
        .upsert_public_memory(
            p_alice.clone(),
            true,
            UpsertPublicMemoryInput {
                home_id: Some("home-p03".into()),
                agent_id: Some(DEFAULT_PUBLIC_AGENT.into()),
                memory_id: None,
                category: "reply_preferences".into(),
                scope_type: Some("user".into()),
                memory_key: None,
                value: json!({"text": "简短回答"}),
                expected_revision: None,
                source_turn_id: None,
            },
        )
        .await
        .unwrap();
    store_p03
        .append(
            s_alice.clone(),
            MessageInput {
                message_id: "ma1".into(),
                turn_id: "ta1".into(),
                ordinal: 0,
                role: Role::User,
                content: "我对花生严重过敏".into(),
                lang: "zh-Hans".into(),
            },
        )
        .await
        .unwrap();
    store_p03
        .clear_public_memory_scoped(s_alice.clone(), SharedClearScope::User)
        .await
        .unwrap();
    let listed_home = store_p03
        .list_public_memories(
            p_alice.clone(),
            ListPublicMemoriesInput {
                home_id: Some("home-p03".into()),
                scope_type: Some("home".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(
        listed_home["memories"].as_array().unwrap().len(),
        1,
        "SharedClearScope::User must preserve household home-scoped memories"
    );
    let listed_user = store_p03
        .list_public_memories(
            p_alice,
            ListPublicMemoriesInput {
                home_id: Some("home-p03".into()),
                scope_type: Some("user".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(listed_user["memories"].as_array().unwrap().is_empty());
    let master_priv_job = store_p03
        .claim_job_kind("memory")
        .await
        .unwrap()
        .expect("clearing public memory must NOT cancel master-agent's pending private job");
    assert_eq!(master_priv_job.job.scope.agent_id, DEFAULT_PUBLIC_AGENT);

    drop(store_p03);
    {
        let conn = Connection::open(&db_p03).unwrap();
        let future_ts = now_ms() + 3_600_000;
        conn.execute(
            "UPDATE jobs SET state='running', lease_until_ms=?1, next_at_ms=?1 WHERE kind='memory'",
            params![future_ts],
        )
        .unwrap();
    }
    let reopened = Store::open(&db_p03).await.unwrap();
    let recovered_job = reopened
        .claim_job_kind("memory")
        .await
        .unwrap()
        .expect("Store::open must recover orphaned running jobs immediately");
    assert_eq!(recovered_job.job.scope.agent_id, DEFAULT_PUBLIC_AGENT);

    let s_ntp = test_scope("usr:ntp", "home-ntp", "thr-ntp", "uclaw");
    for (tid, content) in [("tn1", "第一轮旧消息"), ("tn2", "第二轮最新消息")] {
        reopened
            .append(
                s_ntp.clone(),
                MessageInput {
                    message_id: format!("{tid}_u"),
                    turn_id: tid.into(),
                    ordinal: 0,
                    role: Role::User,
                    content: content.into(),
                    lang: "zh-Hans".into(),
                },
            )
            .await
            .unwrap();
        reopened
            .append(
                s_ntp.clone(),
                MessageInput {
                    message_id: format!("{tid}_a"),
                    turn_id: tid.into(),
                    ordinal: 1,
                    role: Role::Assistant,
                    content: "收到".into(),
                    lang: "zh-Hans".into(),
                },
            )
            .await
            .unwrap();
    }
    {
        let conn = Connection::open(&db_p03).unwrap();
        let future_ts = now_ms() + 86_400_000;
        conn.execute(
            "UPDATE turns SET completed_at_ms=?1 WHERE turn_id='tn1'",
            params![future_ts],
        )
        .unwrap();
        conn.execute(
            "UPDATE private_messages SET created_at_ms=?1 WHERE turn_id='tn1'",
            params![future_ts],
        )
        .unwrap();
    }
    let recent_ntp = reopened.recent(s_ntp, false, 1).await.unwrap();
    assert_eq!(
        recent_ntp[0].turn_id, "tn2",
        "recent turns must order by monotonic seq/last_seq under NTP clock rollback"
    );

    let policy = Policy::default_cached().unwrap();
    let alias_snap = JobSnapshot {
        job: Job {
            id: 1,
            scope: s_alice.clone(),
            turn_id: "tp5".into(),
            message_seq: 1,
            kind: "memory".into(),
            generation: 1,
            attempts: 1,
        },
        turn: Turn {
            turn_id: "tp5".into(),
            completed_at_ms: now,
            messages: vec![Message {
                seq: 1,
                created_at_ms: now,
                memory_extracted: false,
                input: MessageInput {
                    message_id: "mp5".into(),
                    turn_id: "tp5".into(),
                    ordinal: 0,
                    role: Role::User,
                    content: "以后别叫北卧书房了".into(),
                    lang: "zh-Hans".into(),
                },
            }],
        },
        recent_turns: vec![],
        summary: Summary::default(),
        shared: vec![SharedCategory {
            category: "device_aliases".into(),
            value: json!([{"id":"c0","alias":"星空灯","map":"阳光房灯"}]),
            revision: 1,
            updated_at_ms: now,
        }],
        private: MemorySnapshot::default(),
        dream: DreamDialoguePage::default(),
    };
    let bad_alias_del = admit_extraction(
        &alias_snap,
        json!({"shared":[{"operation":"delete","category":"device_aliases","id":"c5","value":{},"evidence":"以后别叫北卧书房了"}]}),
        policy,
    );
    assert!(
        bad_alias_del.is_err(),
        "hallucinated ID on non-singleton device_aliases must NOT delete unrelated c0"
    );

    let replace_snap = JobSnapshot {
        turn: Turn {
            turn_id: "tp5b".into(),
            completed_at_ms: now,
            messages: vec![Message {
                seq: 1,
                created_at_ms: now,
                memory_extracted: false,
                input: MessageInput {
                    message_id: "mp5b".into(),
                    turn_id: "tp5b".into(),
                    ordinal: 0,
                    role: Role::User,
                    content: "取消旧的80上限，音量上限改成50".into(),
                    lang: "zh-Hans".into(),
                },
            }],
        },
        shared: vec![SharedCategory {
            category: "volume_preference".into(),
            value: json!([{"id":"c0","defaultVolumeCap":"80"}]),
            revision: 1,
            updated_at_ms: now,
        }],
        ..alias_snap.clone()
    };
    let replaced = admit_extraction(
        &replace_snap,
        json!({"shared":[{"operation":"update","category":"volume_preference","id":"c0","value":{"defaultVolumeCap":"50"},"evidence":"取消旧的80上限，音量上限改成50"}]}),
        policy,
    )
    .unwrap();
    assert_eq!(replaced.shared.len(), 1);
    assert_eq!(
        replaced.shared[0].operation,
        agent_session_service::shared::Operation::Upsert
    );
    assert_eq!(replaced.shared[0].value["defaultVolumeCap"], "50");

    let store_p06 = Store::open(":memory:")
        .await
        .unwrap()
        .with_dream_min_interval_ms(0);
    let s_d = test_scope("usr:p06", "home-p06", "thr-p06", "uclaw");
    let p_d = verified_principal(&s_d);
    for i in 0..5 {
        store_p06
            .upsert_private_memory(
                p_d.clone(),
                UpsertPrivateMemoryInput {
                    home_id: Some("home-p06".into()),
                    agent_id: Some("uclaw".into()),
                    id: None,
                    namespace: None,
                    memory_key: None,
                    text: format!("用户家庭重要长期记录第{i}条，涵盖健康习惯与设备型号详情"),
                    recall_triggers: Some(vec!["习惯".into()]),
                    validity_date: None,
                    expected_revision: None,
                    source_thread_id: None,
                    source_turn_id: None,
                    lang: Some("zh-Hans".into()),
                },
            )
            .await
            .unwrap();
    }
    store_p06
        .append(
            s_d.clone(),
            MessageInput {
                message_id: "dt0_u".into(),
                turn_id: "dt0".into(),
                ordinal: 0,
                role: Role::User,
                content: "帮我查一下大日志".into(),
                lang: "zh-Hans".into(),
            },
        )
        .await
        .unwrap();
    store_p06
        .append(
            s_d.clone(),
            MessageInput {
                message_id: "dt0_tool".into(),
                turn_id: "dt0".into(),
                ordinal: 1,
                role: Role::Tool,
                content: "X".repeat(13_000),
                lang: "zh-Hans".into(),
            },
        )
        .await
        .unwrap();
    store_p06
        .append(
            s_d.clone(),
            MessageInput {
                message_id: "dt0_a".into(),
                turn_id: "dt0".into(),
                ordinal: 2,
                role: Role::Assistant,
                content: "查询完成".into(),
                lang: "zh-Hans".into(),
            },
        )
        .await
        .unwrap();
    for i in 1..=14 {
        store_p06
            .append(
                s_d.clone(),
                MessageInput {
                    message_id: format!("du{i}"),
                    turn_id: format!("dt{i}"),
                    ordinal: 0,
                    role: Role::User,
                    content: format!(
                        "第{i}轮详细家庭安排记录：我把原来的体检和出差计划调整了，家里净水器滤芯和宠物疫苗接种时间也需要同步更新备忘。"
                    ),
                    lang: "zh-Hans".into(),
                },
            )
            .await
            .unwrap();
        store_p06
            .append(
                s_d.clone(),
                MessageInput {
                    message_id: format!("da{i}"),
                    turn_id: format!("dt{i}"),
                    ordinal: 1,
                    role: Role::Assistant,
                    content: "好的".into(),
                    lang: "zh-Hans".into(),
                },
            )
            .await
            .unwrap();
    }
    let mut dream_job_opt = None;
    while let Some(mjob) = store_p06.claim_job_kind("memory").await.unwrap() {
        if mjob.job.kind == "dream" {
            dream_job_opt = Some(mjob);
            break;
        }
        store_p06
            .finish_job(mjob, MaintenanceUpdate::default())
            .await
            .unwrap();
    }
    let dream_job = match dream_job_opt {
        Some(job) => job,
        None => store_p06
            .claim_job_kind("dream")
            .await
            .unwrap()
            .expect("dream job must be scheduled"),
    };
    assert!(
        dream_job.dream.messages.iter().all(|m| m.content.len() < 1000),
        "13 KiB Role::Tool message must be excluded from dream::page"
    );
    struct NoopDreamModel;
    #[async_trait]
    impl Model for NoopDreamModel {
        async fn complete(&self, _: &str, _: Value, _: Duration) -> Result<Value> {
            Ok(json!({"triggers": [], "merges": [], "deletes": []}))
        }
    }
    let upd = dream::maintain(
        &NoopDreamModel,
        &dream_job,
        tokio::time::Instant::now() + Duration::from_secs(10),
    )
    .await
    .unwrap();
    let first_cursor = upd.dream_cursor.unwrap();
    assert!(
        first_cursor > dream_job.dream.after_seq && first_cursor < dream_job.dream.through_seq,
        "token-capped Dream page must advance cursor strictly forward without skipping unreviewed messages: after={} cursor={} through={}",
        dream_job.dream.after_seq,
        first_cursor,
        dream_job.dream.through_seq
    );
    store_p06.finish_job(dream_job, upd).await.unwrap();
    let cont_job = store_p06
        .claim_job_kind("dream")
        .await
        .unwrap()
        .expect("continuation Dream page must remain pending to process remaining messages");
    assert_eq!(cont_job.dream.after_seq, first_cursor);

    let salvage_snap = JobSnapshot {
        job: Job {
            id: 2,
            scope: s_d,
            turn_id: "dt1".into(),
            message_seq: 1,
            kind: "dream".into(),
            generation: 1,
            attempts: 1,
        },
        turn: Turn {
            turn_id: "dt1".into(),
            completed_at_ms: now,
            messages: vec![],
        },
        recent_turns: vec![],
        summary: Summary::default(),
        shared: vec![],
        private: MemorySnapshot {
            entries: vec![
                make_entry("m0", "用户喜欢跑步", &["运动"], now),
                make_entry("m1", "用户每周跑三次", &["跑步"], now),
                make_entry("m2", "用户对花生过敏", &["忌口"], now),
            ],
            revision: 1,
            changes_since_review: 3,
            ..Default::default()
        },
        dream: DreamDialoguePage {
            after_seq: 0,
            end_seq: 10,
            through_seq: 10,
            last_dream_at_ms: 0,
            messages: vec![DreamDialogueMessage {
                seq: 10,
                thread_id: "thr-p06".into(),
                turn_id: "dt1".into(),
                role: Role::User,
                content: "我对花生不过敏了，去掉这条记忆".into(),
                created_at_ms: now,
            }],
        },
    };
    struct BadSalvageDreamModel;
    #[async_trait]
    impl Model for BadSalvageDreamModel {
        async fn complete(&self, _: &str, _: Value, _: Duration) -> Result<Value> {
            Ok(json!({
                "triggers": [{"id": "c99", "recall_triggers": ["invalid"]}],
                "deletes": [{"id": "c2", "evidence_seqs": [10]}],
                "merges": [{"source_ids": ["c0", "c1", "c2"], "text": "用户每周跑步三次且对花生过敏", "recall_triggers": ["跑步"]}]
            }))
        }
    }
    let salv_upd = dream::maintain(
        &BadSalvageDreamModel,
        &salvage_snap,
        tokio::time::Instant::now() + Duration::from_secs(10),
    )
    .await
    .unwrap();
    let final_entries = &salv_upd.private.unwrap().entries;
    assert!(
        final_entries.iter().all(|e| !e.text.contains("花生过敏")),
        "salvage mode must NOT resurrect deleted memory c2 via overlapping merge: {final_entries:?}"
    );
}
