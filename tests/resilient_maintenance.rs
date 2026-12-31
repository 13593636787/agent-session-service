use agent_session_service::{
    config::Config,
    contract::*,
    error::Result,
    lifecycle::{admit_extraction, Maintenance, MaintenanceConfig},
    memory_stages::dream,
    model::{Model, ModelConfig, QwenModel, SlotRouting, TokenLimits},
    shared::Policy,
    store::Store,
};
use async_trait::async_trait;
use http_body_util::{BodyExt, Full};
use hyper::{body::Bytes, server::conn::http1, service::service_fn, Request, Response};
use hyper_util::rt::TokioIo;
use serde_json::{json, Value};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    net::UnixListener,
    sync::{Notify, Semaphore},
};
use tokio_util::sync::CancellationToken;

fn scope(agent_id: &str) -> Scope {
    Scope {
        owner_id: "usr:resilient".into(),
        home_id: "home-1".into(),
        thread_id: "thr-1".into(),
        agent_id: agent_id.into(),
    }
}

fn msg(
    id: &str,
    turn: &str,
    _ordinal: u32,
    role: Role,
    content: &str,
    _final_message: bool,
) -> MessageInput {
    MessageInput {
        message_id: id.into(),
        turn_id: turn.into(),
        role,
        content: content.into(),
        lang: "zh-Hans".into(),
    }
}

#[tokio::test]
async fn shared_category_can_be_reinserted_after_deleting_last_item_without_revision_conflict() {
    let store = Store::open(":memory:").await.unwrap();
    let s = scope(DEFAULT_PUBLIC_AGENT);
    let policy = Policy::defaults().unwrap();

    store
        .append(s.clone(), msg("u1", "t1", 0, Role::User, "以后默认音量不超过35", false))
        .await
        .unwrap();
    let job1 = store.claim_job_kind("memory").await.unwrap().unwrap();
    let update1 = admit_extraction(
        &job1,
        json!({"shared":[{"category":"volume_preference","operation":"insert","id":"","value":{"defaultVolumeCap":"35"},"evidence":"以后默认音量不超过35"}]}),
        &policy,
    )
    .unwrap();
    store.finish_job(job1, update1).await.unwrap();
    assert_eq!(store.shared(s.clone()).await.unwrap().len(), 1);

    store
        .append(s.clone(), msg("u2", "t2", 0, Role::User, "忘记默认音量设置", false))
        .await
        .unwrap();
    let job2 = store.claim_job_kind("memory").await.unwrap().unwrap();
    let update2 = admit_extraction(
        &job2,
        json!({"shared":[{"category":"volume_preference","operation":"delete","id":"c0","value":{"defaultVolumeCap":"35"},"evidence":"忘记默认音量设置"}]}),
        &policy,
    )
    .unwrap();
    store.finish_job(job2, update2).await.unwrap();
    assert!(store.shared(s.clone()).await.unwrap().is_empty());

    store
        .append(s.clone(), msg("u3", "t3", 0, Role::User, "以后默认音量不超过28", false))
        .await
        .unwrap();
    let job3 = store.claim_job_kind("memory").await.unwrap().unwrap();
    let update3 = admit_extraction(
        &job3,
        json!({"shared":[{"category":"volume_preference","operation":"insert","id":"","value":{"defaultVolumeCap":"28"},"evidence":"以后默认音量不超过28"}]}),
        &policy,
    )
    .unwrap();
    assert_eq!(update3.shared[0].expected_revision, 2);
    store.finish_job(job3, update3).await.unwrap();

    let after = store.shared(s).await.unwrap();
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].revision, 3);
    assert_eq!(after[0].value[0]["defaultVolumeCap"], "28");
}

#[tokio::test]
async fn public_delete_ignores_non_empty_value_when_id_exists() {
    let store = Store::open(":memory:").await.unwrap();
    let s = scope(DEFAULT_PUBLIC_AGENT);
    let policy = Policy::defaults().unwrap();

    store
        .append(s.clone(), msg("u1", "t1", 0, Role::User, "宝宝房就是次卧", false))
        .await
        .unwrap();
    let job1 = store.claim_job_kind("memory").await.unwrap().unwrap();
    let update1 = admit_extraction(
        &job1,
        json!({"shared":[{"category":"device_aliases","operation":"insert","id":"","value":{"alias":"宝宝房","map":"次卧"},"evidence":"宝宝房就是次卧"}]}),
        &policy,
    )
    .unwrap();
    store.finish_job(job1, update1).await.unwrap();

    store
        .append(s.clone(), msg("u2", "t2", 0, Role::User, "以后不要再记住宝宝房别名了", false))
        .await
        .unwrap();
    let job2 = store.claim_job_kind("memory").await.unwrap().unwrap();
    let update2 = admit_extraction(
        &job2,
        json!({"shared":[{"category":"device_aliases","operation":"delete","id":"c0","value":{"alias":"宝宝房","map":"次卧"},"evidence":"以后不要再记住宝宝房别名了"}]}),
        &policy,
    )
    .unwrap();
    store.finish_job(job2, update2).await.unwrap();
    assert!(store.shared(s).await.unwrap().is_empty());
}

#[tokio::test]
async fn private_extraction_relaxes_evidence_user_check_text_length_delete_text_and_validity() {
    let store = Store::open(":memory:").await.unwrap();
    let s = scope("uclaw");
    let policy = Policy::defaults().unwrap();

    store
        .append(s.clone(), msg("u1", "t1", 0, Role::User, "记住我的长篇旅行清单与注意事项", false))
        .await
        .unwrap();
    let job1 = store.claim_job_kind("memory").await.unwrap().unwrap();
    let long_text = format!("用户旅行清单：{}", "带护照与充电器；".repeat(250));
    assert!(long_text.len() > WINDOW_BYTES);
    let update1 = admit_extraction(
        &job1,
        json!({"private":[{
            "operation":"insert",
            "target_ids":[],
            "text": long_text,
            "evidence": "完全改写后的非逐字摘要证据",
            "validity_date": "某个不合法的日期词"
        }]}),
        &policy,
    )
    .unwrap();
    assert!(update1.private.is_some());
    let entry1 = &update1.private.as_ref().unwrap().entries[0];
    assert_eq!(entry1.validity_date, "");
    assert_eq!(entry1.text, long_text);
    let saved_id = entry1.id.clone();
    store.finish_job(job1, update1).await.unwrap();

    store
        .append(s.clone(), msg("a1", "t1", 1, Role::Assistant, "已为你补充记录雨伞和急救包", true))
        .await
        .unwrap();
    let job_asst = store.claim_job_kind("memory").await.unwrap().unwrap();
    store.finish_job(job_asst, MaintenanceUpdate::default()).await.unwrap();
    store
        .append(s.clone(), msg("u1b", "t1b", 0, Role::User, "旅行清单加上雨伞和急救包", false))
        .await
        .unwrap();
    let job2 = store.claim_job_kind("memory").await.unwrap().unwrap();
    let update2 = admit_extraction(
        &job2,
        json!({"private":[{
            "operation":"update",
            "target_ids":[saved_id.clone()],
            "text": "用户旅行清单已更新：含雨伞和急救包",
            "evidence": "旅行清单加上雨伞和急救包"
        }]}),
        &policy,
    )
    .unwrap();
    assert_eq!(update2.private.as_ref().unwrap().entries[0].text, "用户旅行清单已更新：含雨伞和急救包");
    store.finish_job(job2, update2).await.unwrap();

    store
        .append(s.clone(), msg("u2", "t2", 0, Role::User, "忘记我的旅行清单", false))
        .await
        .unwrap();
    let job3 = store.claim_job_kind("memory").await.unwrap().unwrap();
    let update3 = admit_extraction(
        &job3,
        json!({"private":[{
            "operation":"delete",
            "target_ids":[saved_id],
            "text": "删除旅行清单",
            "evidence": "用户说忘记旅行清单"
        }]}),
        &policy,
    )
    .unwrap();
    assert!(update3.private.as_ref().unwrap().entries.is_empty());
    store.finish_job(job3, update3).await.unwrap();
    assert!(store.private(s).await.unwrap().entries.is_empty());
}

#[tokio::test]
async fn dream_skips_non_concise_merge_invalid_delete_and_advances_cursor_on_exhaustion() {
    let store = Store::open(":memory:").await.unwrap();
    let s = scope("uclaw");

    for i in 0..DREAM_CHANGE_THRESHOLD {
        let turn = format!("t{i}");
        store
            .append(s.clone(), msg(&format!("u{i}"), &turn, 0, Role::User, &format!("记住事实编号{i}"), false))
            .await
            .unwrap();
        let u_job = store.claim_job_kind("memory").await.unwrap().unwrap();
        let mut snap = u_job.private.clone();
        snap.entries.push(MemoryEntry {
            id: format!("m_{i}"),
            text: format!("事实{i}"),
            kind: MemoryKind::Memory,
            created_at_ms: 1000,
            create_time: "2026/12/01".into(),
            validity_date: String::new(),
            updated_at_ms: 1000,
            last_accessed_at_ms: 1000,
            source_thread_id: s.thread_id.clone(),
            source_turn_id: turn.clone(),
            user_asserted: true,
            evidence: format!("记住事实编号{i}"),
            recall_triggers: vec![],
            usage: MemoryUsage::default(),
            namespace: String::new(),
            memory_key: String::new(),
            row_revision: 1,
            ..Default::default()
        });
        snap.changes_since_review += 1;
        store
            .finish_job(
                u_job,
                MaintenanceUpdate {
                    private: Some(snap),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        store
            .append(s.clone(), msg(&format!("a{i}"), &turn, 1, Role::Assistant, "好的", true))
            .await
            .unwrap();
    }

    let dream_job = store.claim_job_kind("dream").await.unwrap().unwrap();
    let applied = dream::apply(
        &dream_job,
        json!({
            "triggers": [],
            "merges": [{
                "source_ids": ["c0", "c1"],
                "text": "这是一段故意写得比原有多条记忆加起来还要长得多的合并文本，应当被忽略跳过而不是整包失败",
                "recall_triggers": []
            }],
            "deletes": [
                {"id": "c2", "evidence_seqs": [], "replacement_id": null},
                {"id": "c3", "evidence_seqs": [9999], "replacement_id": null}
            ]
        }),
        now_ms(),
    )
    .unwrap();
    assert_eq!(applied.entries.len(), DREAM_CHANGE_THRESHOLD as usize);

    store.fail_job(dream_job.job, "invalid_model_output").await.unwrap();
    for attempt in 2..=3 {
        tokio::time::sleep(Duration::from_millis(1000 * (attempt - 1) + 50)).await;
        let retry = store.claim_job_kind("dream").await.unwrap().unwrap();
        assert_eq!(retry.job.attempts, attempt as u32);
        store.fail_job(retry.job, "invalid_model_output").await.unwrap();
    }
    assert!(store.claim_job_kind("dream").await.unwrap().is_none());
    let jobs_info = store.jobs(s.clone()).await.unwrap();
    assert!(jobs_info["counts"].get("dead").is_none());
    assert!(jobs_info["dream_cursor"].as_i64().unwrap() >= dream_job.dream.through_seq);
    assert_eq!(store.private(s).await.unwrap().changes_since_review, 0);
}

#[tokio::test]
async fn dream_config_toggle_disables_enqueue_and_claiming() {
    let toml_disabled = format!(
        "{}\ndream_enabled = false\n",
        include_str!("../config/service.example.toml").replace("dream_enabled = true", "")
    );
    let parsed = Config::parse(&toml_disabled).unwrap();
    assert!(!parsed.maintenance.dream_enabled);

    let default_parsed = Config::parse(include_str!("../config/service.example.toml")).unwrap();
    assert!(default_parsed.maintenance.dream_enabled);

    let store = Store::open(":memory:").await.unwrap().with_dream_enabled(false);
    let s = scope("uclaw");
    for i in 0..DREAM_CHANGE_THRESHOLD {
        let turn = format!("t{i}");
        store
            .append(s.clone(), msg(&format!("u{i}"), &turn, 0, Role::User, &format!("记住条目{i}"), false))
            .await
            .unwrap();
        let u_job = store.claim_job_kind("memory").await.unwrap().unwrap();
        let mut snap = u_job.private.clone();
        snap.entries.push(MemoryEntry {
            id: format!("m_{i}"),
            text: format!("条目{i}"),
            kind: MemoryKind::Memory,
            created_at_ms: 1000,
            create_time: "2026/12/01".into(),
            validity_date: String::new(),
            updated_at_ms: 1000,
            last_accessed_at_ms: 1000,
            source_thread_id: s.thread_id.clone(),
            source_turn_id: turn.clone(),
            user_asserted: true,
            evidence: format!("记住条目{i}"),
            recall_triggers: vec![],
            usage: MemoryUsage::default(),
            namespace: String::new(),
            memory_key: String::new(),
            row_revision: 1,
            ..Default::default()
        });
        snap.changes_since_review += 1;
        store
            .finish_job(
                u_job,
                MaintenanceUpdate {
                    private: Some(snap),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        store
            .append(s.clone(), msg(&format!("a{i}"), &turn, 1, Role::Assistant, "好", true))
            .await
            .unwrap();
    }
    assert!(store.claim_job_kind("dream").await.unwrap().is_none());
    assert!(store.claim_job().await.unwrap().is_none());
}

#[tokio::test]
async fn graceful_shutdown_releases_running_job_without_consuming_attempts() {
    struct BlockingModel {
        started: Arc<Notify>,
        gate: Arc<Semaphore>,
    }
    #[async_trait]
    impl Model for BlockingModel {
        async fn complete(&self, _: &str, _: Value, _: Duration) -> Result<Value> {
            self.started.notify_one();
            let _ = self.gate.acquire().await;
            Ok(json!({"private":[]}))
        }
    }

    let store = Store::open(":memory:").await.unwrap();
    let s = scope("uclaw");
    store
        .append(s.clone(), msg("u1", "t1", 0, Role::User, "我住在上海浦东", false))
        .await
        .unwrap();

    let started = Arc::new(Notify::new());
    let gate = Arc::new(Semaphore::new(0));
    let worker = Arc::new(Maintenance {
        store: store.clone(),
        model: Arc::new(BlockingModel {
            started: started.clone(),
            gate: gate.clone(),
        }),
        policy: Arc::new(Policy::defaults().unwrap()),
        config: MaintenanceConfig {
            deadline_ms: 10_000,
            poll_ms: 50,
            workers: 1,
            dream_enabled: true,
            ..Default::default()
        },
        wake: Arc::new(Notify::new()),
    });
    let cancel = CancellationToken::new();
    let handle = tokio::spawn(worker.clone().run(cancel.clone(), "memory"));
    started.notified().await;
    cancel.cancel();
    handle.await.unwrap();

    let reclaimed = store.claim_job_kind("memory").await.unwrap().unwrap();
    assert_eq!(reclaimed.job.attempts, 1);
}

#[tokio::test]
async fn model_semantic_retry_preserves_feedback_and_uses_semantic_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("model.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let captured: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let captured_srv = captured.clone();

    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let io = TokioIo::new(stream);
        let svc = service_fn(move |req: Request<hyper::body::Incoming>| {
            let captured_srv = captured_srv.clone();
            async move {
                let bytes = req.into_body().collect().await.unwrap().to_bytes();
                let body: Value = serde_json::from_slice(&bytes).unwrap();
                captured_srv.lock().unwrap().push(body);
                let resp = json!({
                    "choices": [{
                        "finish_reason": "stop",
                        "message": {"content": "{\"private\":[]}"}
                    }]
                });
                Ok::<_, std::convert::Infallible>(Response::new(Full::new(Bytes::from(
                    serde_json::to_vec(&resp).unwrap(),
                ))))
            }
        });
        let _ = http1::Builder::new().serve_connection(io, svc).await;
    });

    let model = QwenModel::new(ModelConfig {
        socket_path: socket,
        endpoint: "/v1/chat/completions".into(),
        model: "test-model".into(),
        app_id: None,
        openid_env: None,
        max_response_bytes: 65536,
        json_repair_retries: 1,
        token_limits: TokenLimits::default(),
        slots: SlotRouting::default(),
        background_concurrency: None,
        prompt_language: Default::default(),
        prompt_version: Default::default(),
        max_context_tokens: 4096,
    })
    .unwrap();

    let input = json!({
        "lang": "zh-Hans",
        "latest_rejection": {"original_error": "unknown_target_id", "attempt": 0},
        "correction": "请修正 target_ids 仅引用输入中存在的 ID",
        "_retry_messages": [
            {"role": "user", "content": "{\"lang\":\"zh-Hans\"}"},
            {"role": "assistant", "content": "{\"private\":[{\"target_ids\":[\"c99\"]}]}"},
            {"role": "user", "content": "{\"type\":\"model_output_correction\",\"diagnostic\":{\"original_error\":\"unknown_target_id\"}}"}
        ]
    });
    let _ = model
        .complete("extract_private_memory", input, Duration::from_secs(5))
        .await
        .unwrap();
    server.await.unwrap();

    let bodies = captured.lock().unwrap();
    assert_eq!(bodies.len(), 1);
    let messages = bodies[0]["messages"].as_array().unwrap();
    let system_prompt = messages[0]["content"].as_str().unwrap();
    assert!(system_prompt.contains("本次为业务校验纠错"));
    assert!(!system_prompt.contains("本次为JSON格式纠正"));

    let last_user_content = messages.last().unwrap()["content"].as_str().unwrap();
    let last_user_json: Value = serde_json::from_str(last_user_content).unwrap();
    assert_eq!(
        last_user_json["correction"],
        "请修正 target_ids 仅引用输入中存在的 ID"
    );
    assert_eq!(
        last_user_json["latest_rejection"]["original_error"],
        "unknown_target_id"
    );
}

#[tokio::test]
async fn wal_reader_pool_allows_concurrent_reads_while_writer_holds_transaction() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("wal_pool.sqlite");
    let store = Store::open(&path).await.unwrap();
    assert_eq!(store.reader_pool_size(), 8);

    let s = scope("uclaw");
    store
        .append(s.clone(), msg("u1", "t1", 0, Role::User, "青禾项目预算18万", false))
        .await
        .unwrap();
    store
        .append(s.clone(), msg("a1", "t1", 1, Role::Assistant, "已记录", true))
        .await
        .unwrap();

    let ext = rusqlite::Connection::open(&path).unwrap();
    ext.execute_batch("BEGIN IMMEDIATE;").unwrap();

    let (r1, r2, r3, r4) = tokio::join!(
        tokio::time::timeout(Duration::from_millis(500), store.readiness()),
        tokio::time::timeout(Duration::from_millis(500), store.recent(s.clone(), false, 5)),
        tokio::time::timeout(Duration::from_millis(500), store.private(s.clone())),
        tokio::time::timeout(
            Duration::from_millis(500),
            store.search_turns(s.clone(), vec![(None, None)], vec![vec!["青禾项目".into()]], 5)
        ),
    );
    r1.expect("readiness must not block on writer").unwrap();
    assert_eq!(r2.expect("recent must not block on writer").unwrap().len(), 1);
    r3.expect("private must not block on writer").unwrap();
    assert_eq!(
        r4.expect("search_turns must not block on writer")
            .unwrap()
            .len(),
        1
    );

    ext.execute_batch("ROLLBACK;").unwrap();
}

#[test]
fn public_missing_clarify_update_without_id_infers_id_and_downgrades_to_delete() {
    use agent_session_service::shared::Operation;
    let mut state = JobSnapshot {
        turn_memory_done_seq: 0,
        job: Job {
            id: 1,
            scope: scope(DEFAULT_PUBLIC_AGENT),
            turn_id: "t1".into(),
            kind: "memory".into(),
            message_seq: 1,
            generation: 0,
            attempts: 1,
        },
        turn: Turn {
            turn_id: "t1".into(),
            messages: vec![Message {
                seq: 1,
                created_at_ms: 1000,
                memory_extracted: false,
                input: MessageInput {
                    message_id: "m1".into(),
                    turn_id: "t1".into(),
                    role: Role::User,
                    content: "Désormais demande-moi d'abord avant d'allumer la lumière.".into(),
                    lang: "fr".into(),
                },
            }],
            completed_at_ms: 1000,
        },
        recent_turns: vec![],
        shared: vec![SharedCategory {
            category: "clarification_defaults".into(),
            value: json!([{"id":"c0","command":"allume la lumière","clarify":"lampe du salon"}]),
            revision: 1,
            updated_at_ms: 500,
        }],
        private: MemorySnapshot::default(),
        summary: Summary::default(),
        dream: DreamDialoguePage::default(),
    };
    let policy = Policy::defaults().unwrap();
    let update = agent_session_service::lifecycle::admit_extraction(
        &state,
        json!({"shared":[{"operation":"update","category":"clarification_defaults","id":"","value":{"command":"allume la lumière"},"evidence":"Désormais demande-moi d'abord avant d'allumer la lumière."}]}),
        &policy,
    )
    .unwrap();
    assert_eq!(update.shared.len(), 1);
    assert_eq!(update.shared[0].operation, Operation::Delete);
    assert_eq!(update.shared[0].id, "c0");

    state.shared[0].category = "device_aliases".into();
    state.shared[0].value = json!([{"id":"c0","alias":"veranda","map":"porch lamp"}]);
    state.turn.messages[0].input.content = "Stop calling the porch lamp veranda.".into();
    let del_alias = agent_session_service::lifecycle::admit_extraction(
        &state,
        json!({"shared":[{"operation":"update","category":"device_aliases","id":"","value":{"alias":"veranda"},"evidence":"Stop calling the porch lamp veranda."}]}),
        &policy,
    )
    .unwrap();
    assert_eq!(del_alias.shared.len(), 1);
    assert_eq!(del_alias.shared[0].operation, Operation::Delete);
    assert_eq!(del_alias.shared[0].id, "c0");
}

#[tokio::test]
async fn dream_clips_excess_triggers_diagnoses_seq_and_salvages_final_attempt() {
    let mut state = JobSnapshot {
        turn_memory_done_seq: 0,
        job: Job {
            id: 2,
            scope: scope("uclaw"),
            turn_id: "t2".into(),
            kind: "dream".into(),
            message_seq: 0,
            generation: 0,
            attempts: 1,
        },
        turn: Turn {
            turn_id: "t2".into(),
            messages: vec![],
            completed_at_ms: 2000,
        },
        recent_turns: vec![],
        shared: vec![],
        private: MemorySnapshot {
            entries: vec![
                MemoryEntry {
                    id: "m0".into(),
                    text: "User trims fruit trees at the orchard".into(),
                    kind: MemoryKind::Memory,
                    created_at_ms: 1000,
                    create_time: "2026/12/01".into(),
                    validity_date: String::new(),
                    updated_at_ms: 1000,
                    last_accessed_at_ms: 1000,
                    usage: MemoryUsage::default(),
                    source_thread_id: "th".into(),
                    source_turn_id: "t0".into(),
                    evidence: "I trim fruit trees at the orchard".into(),
                    user_asserted: true,
                    recall_triggers: vec![],
                    namespace: String::new(),
                    memory_key: String::new(),
                    row_revision: 1,
                    ..Default::default()
                },
                MemoryEntry {
                    id: "m1".into(),
                    text: "User brings own ladder to the orchard".into(),
                    kind: MemoryKind::Memory,
                    created_at_ms: 1100,
                    create_time: "2026/12/01".into(),
                    validity_date: String::new(),
                    updated_at_ms: 1100,
                    last_accessed_at_ms: 1100,
                    usage: MemoryUsage::default(),
                    source_thread_id: "th".into(),
                    source_turn_id: "t1".into(),
                    evidence: "I bring my own ladder to the orchard".into(),
                    user_asserted: true,
                    recall_triggers: vec![],
                    namespace: String::new(),
                    memory_key: String::new(),
                    row_revision: 1,
                    ..Default::default()
                },
            ],
            changes_since_review: 5,
            revision: 1,
            ..Default::default()
        },
        summary: Summary::default(),
        dream: DreamDialoguePage {
            after_seq: 0,
            end_seq: 14,
            through_seq: 14,
            last_dream_at_ms: 0,
            messages: vec![DreamDialogueMessage {
                seq: 14,
                thread_id: "th".into(),
                turn_id: "t2".into(),
                role: Role::User,
                content: "I always bring my ladder when pruning orchard trees".into(),
                created_at_ms: 1200,
            }],
        },
    };
    let clipped = agent_session_service::memory_stages::dream::apply(
        &state,
        json!({
            "triggers":[{"id":"c0","recall_triggers":["用户","信息","t1","t2","t3","t4","t5","t6","t7","t8","t9"]}],
            "merges":[],
            "deletes":[]
        }),
        2000,
    )
    .unwrap();
    assert_eq!(clipped.entries[0].recall_triggers.len(), RECALL_TRIGGER_ITEMS);
    assert!(clipped.entries[0].recall_triggers.contains(&"用户".to_owned()));

    struct SeqErrorModel {
        inputs: Mutex<Vec<Value>>,
    }
    #[async_trait]
    impl Model for SeqErrorModel {
        async fn complete(&self, _task: &str, input: Value, _budget: Duration) -> Result<Value> {
            let mut guard = self.inputs.lock().unwrap();
            let call_idx = guard.len();
            guard.push(input);
            if call_idx == 0 {
                Ok(json!({
                    "triggers":[],
                    "merges":[{"source_ids":["c0","14"],"text":"User trims orchard trees with own ladder","recall_triggers":["gardening"]}],
                    "deletes":[]
                }))
            } else {
                Ok(json!({
                    "triggers":[{"id":"c0","recall_triggers":["gardening"]}],
                    "merges":[{"source_ids":["c0","c1"],"text":"User trims orchard trees with own ladder","recall_triggers":["gardening"]}],
                    "deletes":[]
                }))
            }
        }
    }
    let model = SeqErrorModel {
        inputs: Mutex::new(Vec::new()),
    };
    let updated = agent_session_service::memory_stages::dream::maintain_with_role(
        &model,
        &state,
        tokio::time::Instant::now() + Duration::from_secs(5),
        false,
    )
    .await
    .unwrap();
    let calls = model.inputs.lock().unwrap();
    assert_eq!(calls.len(), 3);
    assert_eq!(
        calls[1]["latest_rejection"]["error_code"],
        "dialogue_seq_used_as_memory_id"
    );
    assert_eq!(calls[1]["latest_rejection"]["location"], "merges[0].source_ids[1]");
    assert_eq!(updated.private.unwrap().entries.len(), 1);
    state.dream.through_seq = 14;
}

#[tokio::test]
async fn retry_bumps_temperature_and_strips_duplicate_original_output_on_wire() {
    use http_body_util::{BodyExt, Full};
    use hyper::{body::Bytes, server::conn::http1, service::service_fn, Request, Response};
    use hyper_util::rt::TokioIo;
    use tokio::net::UnixListener;

    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("retry_temp.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let captured: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let captured_srv = captured.clone();

    let server = tokio::spawn(async move {
        for _ in 0..3 {
            let (stream, _) = listener.accept().await.unwrap();
            let io = TokioIo::new(stream);
            let captured_req = captured_srv.clone();
            let svc = service_fn(move |req: Request<hyper::body::Incoming>| {
                let captured_req = captured_req.clone();
                async move {
                    let bytes = req.into_body().collect().await.unwrap().to_bytes();
                    let parsed: Value = serde_json::from_slice(&bytes).unwrap();
                    captured_req.lock().unwrap().push(parsed);
                    let resp = json!({
                        "choices": [{"message": {"content": "{\"private\":[]}"}, "finish_reason": "stop"}]
                    });
                    Ok::<_, hyper::Error>(Response::new(Full::new(Bytes::from(
                        serde_json::to_vec(&resp).unwrap(),
                    ))))
                }
            });
            let _ = http1::Builder::new().serve_connection(io, svc).await;
        }
    });

    let model = QwenModel::new(ModelConfig {
        socket_path: socket,
        endpoint: "/v1/chat/completions".into(),
        model: "test-model".into(),
        app_id: None,
        openid_env: None,
        max_response_bytes: 65536,
        json_repair_retries: 0,
        token_limits: TokenLimits::default(),
        slots: SlotRouting::default(),
        background_concurrency: None,
        prompt_language: Default::default(),
        prompt_version: agent_session_service::model::PromptVersion::V2,
        max_context_tokens: 4096,
    })
    .unwrap();

    let _ = model
        .complete(
            "extract_private_memory",
            json!({"lang":"en"}),
            Duration::from_secs(5),
        )
        .await
        .unwrap();

    let retry1 = json!({
        "lang": "en",
        "latest_rejection": {"original_error": "invalid_model_output", "original_output": {"private":[{"target_ids":["c99"]}]}, "attempt": 0},
        "correction": "fix target_ids",
        "_retry_messages": [
            {"role": "user", "content": "{\"lang\":\"en\"}"},
            {"role": "assistant", "content": "{\"private\":[{\"target_ids\":[\"c99\"]}]}"},
            {"role": "user", "content": "{\"type\":\"model_output_correction\",\"diagnostic\":{\"original_error\":\"invalid_model_output\"}}"}
        ]
    });
    let _ = model
        .complete("extract_private_memory", retry1, Duration::from_secs(5))
        .await
        .unwrap();

    let retry2 = json!({
        "lang": "en",
        "latest_rejection": {"original_error": "invalid_model_output", "original_output": {"private":[{"target_ids":["c88"]}]}, "attempt": 1},
        "correction": "fix target_ids again",
        "_retry_messages": [
            {"role": "user", "content": "{\"lang\":\"en\"}"},
            {"role": "assistant", "content": "{\"private\":[{\"target_ids\":[\"c99\"]}]}"},
            {"role": "user", "content": "{\"type\":\"model_output_correction\"}"},
            {"role": "assistant", "content": "{\"private\":[{\"target_ids\":[\"c88\"]}]}"},
            {"role": "user", "content": "{\"type\":\"model_output_correction\"}"}
        ]
    });
    let _ = model
        .complete("extract_private_memory", retry2, Duration::from_secs(5))
        .await
        .unwrap();
    server.await.unwrap();

    let bodies = captured.lock().unwrap();
    assert_eq!(bodies.len(), 3);
    assert_eq!(bodies[0]["temperature"], json!(0));
    assert_eq!(bodies[1]["temperature"], json!(0.15));
    assert_eq!(bodies[2]["temperature"], json!(0.30));

    let retry1_last: Value = serde_json::from_str(
        bodies[1]["messages"]
            .as_array()
            .unwrap()
            .last()
            .unwrap()["content"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert!(retry1_last["latest_rejection"].get("original_output").is_none());
    assert!(retry1_last.get("diagnostic").is_none());
}
