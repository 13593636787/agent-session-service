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

fn msg(id: &str, turn: &str, ordinal: u32, role: Role, content: &str, final_message: bool) -> MessageInput {
    MessageInput {
        message_id: id.into(),
        turn_id: turn.into(),
        ordinal,
        role,
        content: content.into(),
        lang: "zh-Hans".into(),
        final_message,
    }
}

#[tokio::test]
async fn shared_category_can_be_reinserted_after_deleting_last_item_without_revision_conflict() {
    let store = Store::open(":memory:").await.unwrap();
    let s = scope(DEFAULT_PUBLIC_AGENT);
    let policy = Policy::defaults().unwrap();

    // 1. Insert the only item in volume_preference (revision 0 -> 1).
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

    // 2. Delete that only item (revision 1 -> 2, shared_memories is now empty for volume_preference).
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
    // External readers still see no phantom empty category.
    assert!(store.shared(s.clone()).await.unwrap().is_empty());

    // 3. Re-insert into the emptied category: snapshot must carry revision=2 and commit cleanly.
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
    // Model supplies non-empty value on delete; must be ignored as long as id exists.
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

    // Turn 1: non-verbatim evidence, >4096B long text, invalid validity_date -> ""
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
    assert!(update1.memory_extracted);
    let entry1 = &update1.private.as_ref().unwrap().entries[0];
    assert_eq!(entry1.validity_date, "");
    assert_eq!(entry1.text, long_text);
    let saved_id = entry1.id.clone();
    store.finish_job(job1, update1).await.unwrap();

    // Turn 2: assistant-only evidence updating an existing entry (no private_update_requires_user_evidence)
    store
        .append(s.clone(), msg("a1", "t1", 1, Role::Assistant, "已为你补充记录雨伞和急救包", true))
        .await
        .unwrap();
    let job2 = store.claim_job_kind("memory").await.unwrap().unwrap();
    let update2 = admit_extraction(
        &job2,
        json!({"private":[{
            "operation":"update",
            "target_ids":[saved_id.clone()],
            "text": "用户旅行清单已更新：含雨伞和急救包",
            "evidence": "已为你补充记录雨伞和急救包"
        }]}),
        &policy,
    )
    .unwrap();
    assert_eq!(update2.private.as_ref().unwrap().entries[0].text, "用户旅行清单已更新：含雨伞和急救包");
    store.finish_job(job2, update2).await.unwrap();

    // Turn 3: delete with non-empty `text` still succeeds as long as target_ids exist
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

    // Seed 5 changes so dream gets queued.
    for i in 0..DREAM_CHANGE_THRESHOLD {
        let turn = format!("t{i}");
        store
            .append(s.clone(), msg(&format!("u{i}"), &turn, 0, Role::User, &format!("记住事实编号{i}"), false))
            .await
            .unwrap();
        let u_job = store.claim_job_kind("memory").await.unwrap().unwrap();
        store.finish_job(u_job, MaintenanceUpdate::default()).await.unwrap();
        store
            .append(s.clone(), msg(&format!("a{i}"), &turn, 1, Role::Assistant, "好的", true))
            .await
            .unwrap();
        let a_job = store.claim_job_kind("memory").await.unwrap().unwrap();
        let mut snap = a_job.private.clone();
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
            source_turn_id: turn,
            user_asserted: true,
            evidence: format!("记住事实编号{i}"),
            recall_triggers: vec![],
            usage: MemoryUsage::default(),
        });
        snap.changes_since_review += 1;
        store
            .finish_job(
                a_job,
                MaintenanceUpdate {
                    private: Some(snap),
                    memory_extracted: true,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
    }

    // Claim the queued dream job and verify dream::apply skips non-concise merge & invalid deletes.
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

    // Exhaust the dream job 3 times -> skipped cleanly (no dead) AND dream_cursor advances + changes reset to 0!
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
        store.finish_job(u_job, MaintenanceUpdate::default()).await.unwrap();
        store
            .append(s.clone(), msg(&format!("a{i}"), &turn, 1, Role::Assistant, "好", true))
            .await
            .unwrap();
        let a_job = store.claim_job_kind("memory").await.unwrap().unwrap();
        let mut snap = a_job.private.clone();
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
            source_turn_id: turn,
            user_asserted: true,
            evidence: format!("记住条目{i}"),
            recall_triggers: vec![],
            usage: MemoryUsage::default(),
        });
        snap.changes_since_review += 1;
        store
            .finish_job(
                a_job,
                MaintenanceUpdate {
                    private: Some(snap),
                    memory_extracted: true,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
    }
    // No dream job should be enqueued or claimed when dream_enabled = false.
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
        },
        wake: Arc::new(Notify::new()),
    });
    let cancel = CancellationToken::new();
    let handle = tokio::spawn(worker.clone().run(cancel.clone(), "memory"));
    started.notified().await;
    cancel.cancel();
    handle.await.unwrap();

    // Job must be back in pending with attempts reset so next claim sees attempts == 1 (not 2).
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

    // Hold an exclusive SQLite write transaction externally (simulating a long writer lock).
    let ext = rusqlite::Connection::open(&path).unwrap();
    ext.execute_batch("BEGIN IMMEDIATE;").unwrap();

    // All read operations on the WAL reader pool must complete immediately without blocking on the write lock!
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
