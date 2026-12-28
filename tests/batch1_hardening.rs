use agent_session_service::{
    contract::{
        CallerPrincipal, MaintenanceUpdate, MemoryEntry, MemoryKind, MemorySnapshot, MemoryUsage,
        MessageInput, Role, Scope, SecurityTier, SubjectKind,
    },
    error::Error,
    lifecycle::{admit_extraction, enforce_capacity, Maintenance, MaintenanceConfig},
    model::{Model, ModelCircuitBreaker, ModelConfig, QwenModel, TokenLimits},
    recall::{Recall, RecallConfig},
    shared::Policy,
    store::{
        memory_crud::{
            DeletePrivateMemoryInput, ListPrivateMemoriesInput, UpsertPrivateMemoryInput,
        },
        Store,
    },
};
use serde_json::{json, Value};
use std::{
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
    net::UnixListener,
};

fn test_scope(owner: &str, agent: &str) -> Scope {
    Scope {
        owner_id: owner.into(),
        home_id: "home-batch1".into(),
        thread_id: "thr-batch1".into(),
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
        app_id: Some("batch1-test".into()),
        openid_env: None,
        max_response_bytes: 65536,
        json_repair_retries: 0,
        token_limits: TokenLimits::default(),
        slots: Default::default(),
        background_concurrency: None,
        prompt_language: Default::default(),
        prompt_version: Default::default(),
        max_context_tokens: 4096,
    }
}

fn chat_ok(content: &str) -> String {
    json!({
        "choices": [{
            "finish_reason": "stop",
            "message": {"role": "assistant", "content": content}
        }]
    })
    .to_string()
}

async fn read_http_request(stream: &mut tokio::net::UnixStream) -> Value {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        let n = stream.read(&mut chunk).await.unwrap();
        if n == 0 {
            return Value::Null;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
    };
    let header = String::from_utf8_lossy(&buf[..header_end]);
    let content_len = header
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case("content-length")
                .then(|| v.trim().parse::<usize>().ok())
                .flatten()
        })
        .unwrap_or(0);
    while buf.len() < header_end + content_len {
        let n = stream.read(&mut chunk).await.unwrap();
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    serde_json::from_slice(&buf[header_end..header_end + content_len]).unwrap_or(Value::Null)
}

fn make_entry(id: &str, text: &str, ns: &str, key: &str, ts: i64) -> MemoryEntry {
    MemoryEntry {
        id: id.into(),
        text: text.into(),
        kind: MemoryKind::Memory,
        created_at_ms: ts,
        create_time: "2026/12/01".into(),
        validity_date: String::new(),
        updated_at_ms: ts,
        last_accessed_at_ms: ts,
        source_thread_id: "thr-batch1".into(),
        source_turn_id: "turn-1".into(),
        user_asserted: true,
        evidence: text.into(),
        recall_triggers: vec![],
        usage: MemoryUsage {
            access_count: 1,
            recall_count: 0,
            last_recalled_at_ms: None,
            last_confirmed_at_ms: Some(ts),
            last_reviewed_at_ms: None,
            retention_protected: false,
        },
        namespace: ns.into(),
        memory_key: key.into(),
        row_revision: 1,
    }
}

struct StubDreamModel {
    output: Value,
    calls: AtomicUsize,
}

impl StubDreamModel {
    fn new(output: Value) -> Self {
        Self {
            output,
            calls: AtomicUsize::new(0),
        }
    }

    fn call_count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait::async_trait]
impl Model for StubDreamModel {
    async fn complete(&self, _task: &str, _input: Value, _budget: Duration) -> Result<Value, Error> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(self.output.clone())
    }
}

#[tokio::test]
async fn p0_1_kv_memory_survives_extract_dedup_non_salvage_dream_and_capacity() {
    let store = Store::open(":memory:").await.unwrap();
    let scope = test_scope("usr:kv-guard", "uclaw");
    let principal = verified_principal(&scope);

    let kv_text = "显式归档规则：周末家庭影院默认使用杜比全景声模式";
    let kv_created = store
        .upsert_private_memory(
            principal.clone(),
            UpsertPrivateMemoryInput {
                home_id: Some(scope.home_id.clone()),
                agent_id: Some(scope.agent_id.clone()),
                id: Some("pm_uclaw_rule".into()),
                namespace: Some("uclaw.memory_md".into()),
                memory_key: Some("MEMORY.md".into()),
                text: kv_text.into(),
                recall_triggers: Some(vec!["影院规则".into()]),
                validity_date: None,
                expected_revision: None,
                source_thread_id: None,
                source_turn_id: None,
                lang: Some("zh-Hans".into()),
            },
        )
        .await
        .unwrap();
    assert_eq!(kv_created["memory"]["id"], "pm_uclaw_rule");

    let normal_created = store
        .upsert_private_memory(
            principal.clone(),
            UpsertPrivateMemoryInput {
                home_id: Some(scope.home_id.clone()),
                agent_id: Some(scope.agent_id.clone()),
                id: Some("pm_normal_1".into()),
                namespace: None,
                memory_key: None,
                text: "客厅空调平时设定25度".into(),
                recall_triggers: None,
                validity_date: None,
                expected_revision: None,
                source_thread_id: None,
                source_turn_id: None,
                lang: Some("zh-Hans".into()),
            },
        )
        .await
        .unwrap();
    assert_eq!(normal_created["memory"]["id"], "pm_normal_1");

    store
        .append(
            scope.clone(),
            MessageInput {
                message_id: "m1".into(),
                turn_id: "t1".into(),
                ordinal: 0,
                role: Role::User,
                content: "不要再用杜比全景声规则了，另外把客厅空调平时改成26度".into(),
                lang: "zh-Hans".into(),
            },
        )
        .await
        .unwrap();
    let snap = store.claim_job_kind("memory").await.unwrap().unwrap();
    let orig_kv = snap
        .private
        .entries
        .iter()
        .find(|e| e.id == "pm_uclaw_rule")
        .expect("KV entry visible");
    assert!(orig_kv.is_kv_entry());
    let orig_kv_updated = orig_kv.updated_at_ms;

    let policy = Policy::defaults().unwrap();

    let del_update = admit_extraction(
        &snap,
        json!({
            "private": [{
                "operation": "delete",
                "target_ids": ["pm_uclaw_rule"],
                "text": "",
                "recall_triggers": [],
                "validity_date": "",
                "evidence": "不要再用杜比全景声规则了"
            }]
        }),
        &policy,
    )
    .unwrap();
    assert!(del_update.private.is_none());

    let dup_insert = admit_extraction(
        &snap,
        json!({
            "private": [{
                "operation": "insert",
                "target_ids": [],
                "text": kv_text,
                "recall_triggers": ["临时触发词"],
                "validity_date": "2026/12/24",
                "evidence": "不要再用杜比全景声规则了"
            }]
        }),
        &policy,
    )
    .unwrap();
    assert!(
        dup_insert.private.is_none(),
        "duplicate-text insert must not mutate KV validity_date or metadata"
    );

    let dup_update_dated = admit_extraction(
        &snap,
        json!({
            "private": [{
                "operation": "update",
                "target_ids": ["pm_normal_1"],
                "text": kv_text,
                "recall_triggers": ["临时触发词"],
                "validity_date": "2026/12/24",
                "evidence": "把客厅空调平时改成26度"
            }]
        }),
        &policy,
    )
    .unwrap();
    assert!(
        dup_update_dated.private.is_none(),
        "dated update converted to insert matching KV text must not mutate KV entry"
    );

    let dup_update_normal = admit_extraction(
        &snap,
        json!({
            "private": [{
                "operation": "update",
                "target_ids": ["pm_normal_1"],
                "text": kv_text,
                "recall_triggers": ["临时触发词"],
                "validity_date": "",
                "evidence": "把客厅空调平时改成26度"
            }]
        }),
        &policy,
    )
    .unwrap();
    let kv_after_dup_upd = dup_update_normal
        .private
        .as_ref()
        .unwrap()
        .entries
        .iter()
        .find(|e| e.id == "pm_uclaw_rule")
        .unwrap();
    assert_eq!(kv_after_dup_upd.validity_date, "");
    assert_eq!(kv_after_dup_upd.updated_at_ms, orig_kv_updated);
    assert_eq!(kv_after_dup_upd.namespace, "uclaw.memory_md");
    assert_eq!(kv_after_dup_upd.memory_key, "MEMORY.md");
    assert_eq!(kv_after_dup_upd.recall_triggers, vec!["影院规则"]);

    let merge_update = admit_extraction(
        &snap,
        json!({
            "private": [{
                "operation": "update",
                "target_ids": ["pm_uclaw_rule", "pm_normal_1"],
                "text": "客厅空调平时设定26度",
                "recall_triggers": ["空调温度"],
                "validity_date": "",
                "evidence": "把客厅空调平时改成26度"
            }]
        }),
        &policy,
    )
    .unwrap();
    let merged_entries = &merge_update.private.as_ref().unwrap().entries;
    let kv_after_extract = merged_entries
        .iter()
        .find(|e| e.id == "pm_uclaw_rule")
        .expect("KV entry must survive extract update/merge");
    assert_eq!(kv_after_extract.namespace, "uclaw.memory_md");
    assert_eq!(kv_after_extract.memory_key, "MEMORY.md");
    assert!(kv_after_extract.text.contains("杜比全景声"));
    assert!(merged_entries
        .iter()
        .any(|e| e.text == "客厅空调平时设定26度"));

    store.finish_job(snap.clone(), merge_update).await.unwrap();

    let future_ts = orig_kv_updated + 100_000;
    for i in 2..=6 {
        store
            .append(
                scope.clone(),
                MessageInput {
                    message_id: format!("m{i}"),
                    turn_id: format!("t{i}"),
                    ordinal: 0,
                    role: Role::User,
                    content: format!("记录第{i}条日常家务信息，今天整理书房第{i}层书架"),
                    lang: "zh-Hans".into(),
                },
            )
            .await
            .unwrap();
        let j = store.claim_job_kind("memory").await.unwrap().unwrap();
        let mut entries = j.private.entries.clone();
        entries.push(make_entry(
            &format!("auto_{i}"),
            &format!("用户整理书房第{i}层书架"),
            "",
            "",
            future_ts + i,
        ));
        store
            .finish_job(
                j.clone(),
                MaintenanceUpdate {
                    private: Some(MemorySnapshot {
                        revision: j.private.revision,
                        entries,
                        changes_since_review: j.private.changes_since_review + 1,
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
    }

    let dream_snap = store.claim_job_kind("dream").await.unwrap().unwrap();
    let kv_idx = dream_snap
        .private
        .entries
        .iter()
        .position(|e| e.id == "pm_uclaw_rule")
        .expect("KV entry visible to dream");
    let newer_idx = dream_snap
        .private
        .entries
        .iter()
        .position(|e| e.id == "auto_6")
        .expect("newer non-KV entry visible to dream");

    let del_model = Arc::new(StubDreamModel::new(json!({
        "deletes": [{"id": format!("c{kv_idx}"), "replacement_id": format!("c{newer_idx}")}],
        "merges": [],
        "triggers": []
    })));
    let del_maint = Maintenance {
        store: store.clone(),
        model: del_model.clone(),
        policy: Arc::new(Policy::defaults().unwrap()),
        config: MaintenanceConfig::default(),
        wake: Arc::new(tokio::sync::Notify::new()),
    };
    let dream_del_upd = del_maint.process(&dream_snap).await.unwrap();
    assert_eq!(del_model.call_count(), 1, "must pass on attempt 0 non-salvage");
    assert!(
        dream_del_upd.deleted_private_ids.is_empty(),
        "non-salvage KV delete with valid replacement_id must be skipped"
    );
    if let Some(ref priv_snap) = dream_del_upd.private {
        let kv = priv_snap
            .entries
            .iter()
            .find(|e| e.id == "pm_uclaw_rule")
            .expect("KV entry must survive non-salvage dream delete");
        assert_eq!(kv.text, kv_text);
        assert_eq!(kv.namespace, "uclaw.memory_md");
        assert_eq!(kv.memory_key, "MEMORY.md");
    }

    let merge_model = Arc::new(StubDreamModel::new(json!({
        "deletes": [],
        "merges": [{
            "source_ids": [format!("c{kv_idx}"), format!("c{newer_idx}")],
            "text": "试图吞并KV记忆",
            "recall_triggers": ["吞并"]
        }],
        "triggers": []
    })));
    let merge_maint = Maintenance {
        store: store.clone(),
        model: merge_model.clone(),
        policy: Arc::new(Policy::defaults().unwrap()),
        config: MaintenanceConfig::default(),
        wake: Arc::new(tokio::sync::Notify::new()),
    };
    let dream_merge_upd = merge_maint.process(&dream_snap).await.unwrap();
    assert_eq!(
        merge_model.call_count(),
        1,
        "must pass on attempt 0 non-salvage"
    );
    assert!(
        dream_merge_upd.merged_private_sources.is_empty(),
        "non-salvage KV merge must be skipped"
    );
    if let Some(ref priv_snap) = dream_merge_upd.private {
        let kv = priv_snap
            .entries
            .iter()
            .find(|e| e.id == "pm_uclaw_rule")
            .expect("KV entry must survive non-salvage dream merge");
        assert_eq!(kv.text, kv_text);
        assert_eq!(kv.namespace, "uclaw.memory_md");
        assert_eq!(kv.memory_key, "MEMORY.md");
        assert!(!priv_snap.entries.iter().any(|e| e.text == "试图吞并KV记忆"));
    }

    let trig_model = Arc::new(StubDreamModel::new(json!({
        "deletes": [],
        "merges": [],
        "triggers": [{
            "id": format!("c{kv_idx}"),
            "recall_triggers": ["周末观影", "家庭影音"]
        }]
    })));
    let trig_maint = Maintenance {
        store: store.clone(),
        model: trig_model.clone(),
        policy: Arc::new(Policy::defaults().unwrap()),
        config: MaintenanceConfig::default(),
        wake: Arc::new(tokio::sync::Notify::new()),
    };
    let dream_trig_upd = trig_maint.process(&dream_snap).await.unwrap();
    assert_eq!(trig_model.call_count(), 1, "must pass on attempt 0 non-salvage");
    store.finish_job(dream_snap, dream_trig_upd).await.unwrap();

    let listed = store
        .list_private_memories(
            principal.clone(),
            ListPrivateMemoriesInput {
                home_id: Some(scope.home_id.clone()),
                agent_id: Some(scope.agent_id.clone()),
                namespace: Some("uclaw.memory_md".into()),
                memory_key: Some("MEMORY.md".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let mems = listed["memories"].as_array().unwrap();
    assert_eq!(mems.len(), 1);
    assert_eq!(mems[0]["id"], "pm_uclaw_rule");
    assert_eq!(mems[0]["namespace"], "uclaw.memory_md");
    assert_eq!(mems[0]["memory_key"], "MEMORY.md");
    assert_eq!(mems[0]["row_revision"], 1);
    assert_eq!(mems[0]["text"], kv_text);
    let triggers = mems[0]["recall_triggers"].as_array().unwrap();
    assert!(triggers.iter().any(|t| t == "周末观影"));

    let recall = Recall::new(store.clone(), trig_model, RecallConfig::default()).unwrap();
    let recalled = recall
        .private_memory_with_options(scope.clone(), "周末观影怎么设置？", Some(0), None)
        .await
        .unwrap();
    assert!(recalled["memories"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m["id"] == "pm_uclaw_rule"));

    let mut big_snap = MemorySnapshot::default();
    let mut kv_old = make_entry("kv_old", "持久化KV规则", "ns", "key1", 100);
    kv_old.usage.access_count = 1;
    big_snap.entries.push(kv_old);
    for i in 0..205 {
        let mut e = make_entry(
            &format!("normal_{i}"),
            &format!("普通保护记忆{i}"),
            "",
            "",
            1_797_400_000_000 + i,
        );
        e.usage.access_count = 50;
        e.usage.retention_protected = true;
        big_snap.entries.push(e);
    }
    enforce_capacity(&mut big_snap);
    assert_eq!(big_snap.entries.len(), 206);
    assert!(big_snap.entries.iter().any(|e| e.id == "kv_old"));
}

#[tokio::test]
async fn p1_1_circuit_sharding_no_double_count_and_half_open_recovery_with_shared_breaker() {
    let temp = TempDir::new().unwrap();
    let socket = temp.path().join("circuit_shard.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let server = tokio::spawn(async move {
        for _ in 0..8 {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let req = read_http_request(&mut stream).await;
            let sys = req["messages"][0]["content"].as_str().unwrap_or("");
            let is_fg = sys.contains("select_memory") || req["max_tokens"] == 64;
            let resp = if is_fg {
                let body = chat_ok(r#"{"ids":["c0"]}"#);
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                )
            } else {
                let body = r#"{"error":"sensitive backend failure"}"#;
                format!(
                    "HTTP/1.1 500 Internal Server Error\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                )
            };
            let _ = stream.write_all(resp.as_bytes()).await;
        }
    });

    let model = Arc::new(
        QwenModel::new(model_cfg(socket))
            .unwrap()
            .with_circuit_breakers(
                Arc::new(ModelCircuitBreaker::new(
                    3,
                    Duration::from_secs(30),
                    Duration::from_secs(60),
                )),
                Arc::new(ModelCircuitBreaker::new(
                    3,
                    Duration::from_secs(30),
                    Duration::from_secs(60),
                )),
            ),
    );
    for _ in 0..3 {
        let err = model
            .complete(
                "extract_private_memory",
                json!({"lang":"zh-Hans","messages":[{"role":"user","content":"测试"}],"memory":[]}),
                Duration::from_secs(2),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, Error::Model));
    }
    assert!(model.background_circuit_breaker().is_open());
    assert!(!model.foreground_circuit_breaker().is_open());

    let store = Store::open(":memory:").await.unwrap();
    let scope = test_scope("usr:circuit-fg", "uclaw");
    let principal = verified_principal(&scope);
    store
        .upsert_private_memory(
            principal,
            UpsertPrivateMemoryInput {
                home_id: Some(scope.home_id.clone()),
                agent_id: Some(scope.agent_id.clone()),
                id: Some("pm_coffee".into()),
                namespace: None,
                memory_key: None,
                text: "用户喜欢喝手冲耶加雪菲咖啡".into(),
                recall_triggers: Some(vec!["咖啡偏好".into()]),
                validity_date: None,
                expected_revision: None,
                source_thread_id: None,
                source_turn_id: None,
                lang: Some("zh-Hans".into()),
            },
        )
        .await
        .unwrap();

    let recall = Recall::new(store.clone(), model.clone(), RecallConfig::default()).unwrap();
    let out = recall
        .private_memory_with_options(scope.clone(), "我平时喜欢什么咖啡？", Some(2000), None)
        .await
        .unwrap();
    assert_eq!(out["degraded"], false);
    assert_eq!(out["memories"].as_array().unwrap()[0]["id"], "pm_coffee");
    server.abort();

    let temp2 = TempDir::new().unwrap();
    let socket2 = temp2.path().join("half_open_recovery.sock");
    let listener2 = UnixListener::bind(&socket2).unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_srv = hits.clone();
    let server2 = tokio::spawn(async move {
        for idx in 0..5 {
            let Ok((mut stream, _)) = listener2.accept().await else {
                break;
            };
            let _ = read_http_request(&mut stream).await;
            hits_srv.fetch_add(1, Ordering::SeqCst);
            let resp = if idx < 3 {
                let body = r#"{"error":"hard fail"}"#;
                format!(
                    "HTTP/1.1 500 Internal Server Error\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                )
            } else {
                let body = chat_ok(r#"{"ids":["c0"]}"#);
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                )
            };
            let _ = stream.write_all(resp.as_bytes()).await;
        }
    });
    let fg_breaker = Arc::new(ModelCircuitBreaker::new(
        3,
        Duration::from_millis(120),
        Duration::from_millis(400),
    ));
    let model2 = Arc::new(
        QwenModel::new(model_cfg(socket2))
            .unwrap()
            .with_circuit_breakers(
                fg_breaker.clone(),
                Arc::new(ModelCircuitBreaker::default_background()),
            ),
    );
    let recall2 = Recall::new(store, model2.clone(), RecallConfig::default())
        .unwrap()
        .with_circuit_breaker(fg_breaker.clone());
    for attempt in 1..=2 {
        let r = recall2
            .private_memory_with_options(scope.clone(), "我平时喜欢什么咖啡？", Some(2000), None)
            .await
            .unwrap();
        assert_eq!(r["degraded"], true);
        assert_eq!(r["reason"], "model_unavailable");
        assert!(
            !fg_breaker.is_open(),
            "foreground circuit must not trip after {attempt} failure(s)"
        );
    }
    let r3 = recall2
        .private_memory_with_options(scope.clone(), "我平时喜欢什么咖啡？", Some(2000), None)
        .await
        .unwrap();
    assert_eq!(r3["degraded"], true);
    assert!(fg_breaker.is_open());

    let r4 = recall2
        .private_memory_with_options(scope.clone(), "我平时喜欢什么咖啡？", Some(2000), None)
        .await
        .unwrap();
    assert_eq!(r4["reason"], "model_circuit_open");
    assert_eq!(hits.load(Ordering::SeqCst), 3);

    tokio::time::sleep(Duration::from_millis(160)).await;
    let recovered = recall2
        .private_memory_with_options(scope, "我平时喜欢什么咖啡？", Some(2000), None)
        .await
        .unwrap();
    assert_eq!(
        recovered["degraded"], false,
        "shared breaker must transition HalfOpen -> Closed without livelock"
    );
    assert_eq!(recovered["memories"].as_array().unwrap()[0]["id"], "pm_coffee");
    assert!(!fg_breaker.is_open());
    assert_eq!(hits.load(Ordering::SeqCst), 4);
    server2.abort();
}

#[tokio::test]
async fn p1_2_touch_buffer_cas_aba_epoch_delete_recreate_and_upsert_flush() {
    let store = Store::open(":memory:").await.unwrap();
    let scope = test_scope("usr:touch-cas", "uclaw");
    let principal = verified_principal(&scope);

    store
        .upsert_private_memory(
            principal.clone(),
            UpsertPrivateMemoryInput {
                home_id: Some(scope.home_id.clone()),
                agent_id: Some(scope.agent_id.clone()),
                id: Some("pm_rev".into()),
                namespace: None,
                memory_key: None,
                text: "第一版内容".into(),
                recall_triggers: None,
                validity_date: None,
                expected_revision: None,
                source_thread_id: None,
                source_turn_id: None,
                lang: Some("zh-Hans".into()),
            },
        )
        .await
        .unwrap();

    assert!(store.queue_touch_entries(scope.clone(), &[("pm_rev".into(), 1)], 1000, true));
    assert!(store.queue_touch(scope.clone(), vec!["pm_rev".into()], 1001));
    store
        .delete_private_memory_by_id(
            principal.clone(),
            "pm_rev".to_owned(),
            DeletePrivateMemoryInput {
                home_id: Some(scope.home_id.clone()),
                agent_id: Some(scope.agent_id.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    store
        .upsert_private_memory(
            principal.clone(),
            UpsertPrivateMemoryInput {
                home_id: Some(scope.home_id.clone()),
                agent_id: Some(scope.agent_id.clone()),
                id: Some("pm_rev".into()),
                namespace: None,
                memory_key: None,
                text: "同rev1重建后的新记忆".into(),
                recall_triggers: None,
                validity_date: None,
                expected_revision: None,
                source_thread_id: None,
                source_turn_id: None,
                lang: Some("zh-Hans".into()),
            },
        )
        .await
        .unwrap();
    store.flush_touches().await.unwrap();
    let (snap_recreated, epoch_before_aba) =
        store.private_with_touch_epoch(scope.clone()).await.unwrap();
    assert_eq!(snap_recreated.entries[0].row_revision, 1);
    assert_eq!(
        snap_recreated.entries[0].usage.recall_count, 0,
        "invalidated rev=1 and None touches must not bleed onto recreated rev=1 row"
    );

    store
        .delete_private_memory_by_id(
            principal.clone(),
            "pm_rev".to_owned(),
            DeletePrivateMemoryInput {
                home_id: Some(scope.home_id.clone()),
                agent_id: Some(scope.agent_id.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    store
        .upsert_private_memory(
            principal.clone(),
            UpsertPrivateMemoryInput {
                home_id: Some(scope.home_id.clone()),
                agent_id: Some(scope.agent_id.clone()),
                id: Some("pm_rev".into()),
                namespace: None,
                memory_key: None,
                text: "ABA重建记忆".into(),
                recall_triggers: None,
                validity_date: None,
                expected_revision: None,
                source_thread_id: None,
                source_turn_id: None,
                lang: Some("zh-Hans".into()),
            },
        )
        .await
        .unwrap();
    let aba_accepted = store.queue_touch_entries_with_epoch(
        scope.clone(),
        &[("pm_rev".into(), 1)],
        1500,
        true,
        Some(epoch_before_aba),
    );
    assert!(!aba_accepted, "stale touch epoch must reject ABA touch");
    store.flush_touches().await.unwrap();
    let snap_aba = store.private(scope.clone()).await.unwrap();
    assert_eq!(snap_aba.entries[0].usage.recall_count, 0);

    assert!(store.queue_touch_entries(scope.clone(), &[("pm_rev".into(), 1)], 2000, true));
    store
        .upsert_private_memory(
            principal,
            UpsertPrivateMemoryInput {
                home_id: Some(scope.home_id.clone()),
                agent_id: Some(scope.agent_id.clone()),
                id: Some("pm_rev".into()),
                namespace: None,
                memory_key: None,
                text: "原地更新后的第二版".into(),
                recall_triggers: None,
                validity_date: None,
                expected_revision: Some(1),
                source_thread_id: None,
                source_turn_id: None,
                lang: Some("zh-Hans".into()),
            },
        )
        .await
        .unwrap();
    assert!(store.queue_touch_entries(scope.clone(), &[("pm_rev".into(), 1)], 3000, true));
    store.flush_touches().await.unwrap();
    let snap_final = store.private(scope).await.unwrap();
    assert_eq!(snap_final.entries[0].row_revision, 2);
    assert_eq!(
        snap_final.entries[0].usage.recall_count, 1,
        "in-place upsert must preserve prior buffered touch and reject subsequent stale rev=1 CAS"
    );
}

#[tokio::test]
async fn p1_3_dream_transient_infra_error_preserves_cursor_recovers_and_semantic_still_skips() {
    let temp = TempDir::new().unwrap();
    let db_path = temp.path().join("dream_infra.db");
    let store = Store::open(db_path.to_str().unwrap()).await.unwrap();
    let scope = test_scope("usr:dream-infra", "uclaw");

    for i in 1..=5 {
        store
            .append(
                scope.clone(),
                MessageInput {
                    message_id: format!("dm{i}"),
                    turn_id: format!("dt{i}"),
                    ordinal: 0,
                    role: Role::User,
                    content: format!("第{i}轮记录重要家务安排"),
                    lang: "zh-Hans".into(),
                },
            )
            .await
            .unwrap();
        let j = store.claim_job_kind("memory").await.unwrap().unwrap();
        let mut entries = j.private.entries.clone();
        entries.push(make_entry(
            &format!("dm_mem_{i}"),
            &format!("第{i}条重要家务记忆"),
            "",
            "",
            1_797_400_000_000 + i,
        ));
        store
            .finish_job(
                j.clone(),
                MaintenanceUpdate {
                    private: Some(MemorySnapshot {
                        revision: j.private.revision,
                        entries,
                        changes_since_review: j.private.changes_since_review + 1,
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
    }

    for attempt in 1..=3 {
        let dream = store.claim_job_kind("dream").await.unwrap().unwrap();
        assert_eq!(dream.job.attempts, attempt);
        assert!(dream.dream.end_seq > 0);
        store
            .fail_job(dream.job, "model_unavailable")
            .await
            .unwrap();
        if attempt < 3 {
            tokio::time::sleep(Duration::from_millis(1050 * u64::from(attempt))).await;
        }
    }

    let conn = rusqlite::Connection::open(&db_path).unwrap();
    let (dream_cursor, changes, last_dream_at_ms): (i64, u32, i64) = conn
        .query_row(
            "SELECT dream_cursor, changes, last_dream_at_ms FROM private_state
             WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3",
            rusqlite::params![scope.owner_id, scope.home_id, scope.agent_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(dream_cursor, 0);
    assert!(changes >= 5);
    assert_eq!(last_dream_at_ms, 0);

    let (state, attempts, next_at_ms, last_error, start_cursor, page_end_seq): (
        String,
        u32,
        i64,
        Option<String>,
        Option<i64>,
        Option<i64>,
    ) = conn
        .query_row(
            "SELECT state, attempts, next_at_ms, last_error, dream_start_cursor, dream_page_end_seq
             FROM jobs WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3 AND kind='dream'",
            rusqlite::params![scope.owner_id, scope.home_id, scope.agent_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
        )
        .unwrap();
    assert_eq!(state, "pending");
    assert_eq!(attempts, 0);
    assert!(next_at_ms > agent_session_service::contract::now_ms());
    assert_eq!(last_error.as_deref(), Some("model_unavailable"));
    assert!(start_cursor.is_none());
    assert!(page_end_seq.is_none());

    conn.execute(
        "UPDATE jobs SET next_at_ms=0 WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3 AND kind='dream'",
        rusqlite::params![scope.owner_id, scope.home_id, scope.agent_id],
    )
    .unwrap();
    let recovered_dream = store.claim_job_kind("dream").await.unwrap().unwrap();
    assert_eq!(recovered_dream.job.attempts, 1);
    assert_eq!(recovered_dream.dream.after_seq, 0);
    let expected_end = recovered_dream.dream.end_seq;
    assert!(expected_end > 0);
    store
        .finish_job(
            recovered_dream,
            MaintenanceUpdate {
                dream_cursor: Some(expected_end),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let (done_cursor, done_changes): (i64, u32) = conn
        .query_row(
            "SELECT dream_cursor, changes FROM private_state
             WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3",
            rusqlite::params![scope.owner_id, scope.home_id, scope.agent_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(done_cursor, expected_end);
    assert_eq!(done_changes, 0);

    let scope_sem = test_scope("usr:dream-sem", "uclaw");
    for i in 1..=5 {
        store
            .append(
                scope_sem.clone(),
                MessageInput {
                    message_id: format!("sm{i}"),
                    turn_id: format!("st{i}"),
                    ordinal: 0,
                    role: Role::User,
                    content: format!("第{i}轮语义测试安排"),
                    lang: "zh-Hans".into(),
                },
            )
            .await
            .unwrap();
        let j = store.claim_job_kind("memory").await.unwrap().unwrap();
        let mut entries = j.private.entries.clone();
        entries.push(make_entry(
            &format!("sm_mem_{i}"),
            &format!("第{i}条语义记忆"),
            "",
            "",
            1_797_400_000_000 + i,
        ));
        store
            .finish_job(
                j.clone(),
                MaintenanceUpdate {
                    private: Some(MemorySnapshot {
                        revision: j.private.revision,
                        entries,
                        changes_since_review: j.private.changes_since_review + 1,
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
    }
    let mut last_end = 0;
    for attempt in 1u32..=3 {
        let dream = store.claim_job_kind("dream").await.unwrap().unwrap();
        last_end = dream.dream.end_seq;
        store
            .fail_job(dream.job, "invalid_model_output")
            .await
            .unwrap();
        if attempt < 3 {
            tokio::time::sleep(Duration::from_millis(1050 * u64::from(attempt))).await;
        }
    }
    let sem_cursor: i64 = conn
        .query_row(
            "SELECT dream_cursor FROM private_state
             WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3",
            rusqlite::params![scope_sem.owner_id, scope_sem.home_id, scope_sem.agent_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(sem_cursor, last_end);
}

#[tokio::test]
async fn p1_5_transient_http_status_truncated_503_and_pre_header_uds_drop_recover() {
    let temp = TempDir::new().unwrap();
    let socket = temp.path().join("retry_502_503.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_srv = attempts.clone();
    let server = tokio::spawn(async move {
        for idx in 0..3 {
            let (mut stream, _) = listener.accept().await.unwrap();
            let _ = read_http_request(&mut stream).await;
            attempts_srv.fetch_add(1, Ordering::SeqCst);
            match idx {
                0 => {
                    let resp = "HTTP/1.1 502 Bad Gateway\r\nContent-Length: 11\r\nConnection: close\r\n\r\nbad gateway";
                    let _ = stream.write_all(resp.as_bytes()).await;
                }
                1 => {
                    let resp = "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 100\r\nConnection: close\r\n\r\ntruncated";
                    let _ = stream.write_all(resp.as_bytes()).await;
                }
                _ => {
                    let body = chat_ok(r#"{"ids":["c0"]}"#);
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                }
            }
        }
    });

    let model = QwenModel::new(model_cfg(socket)).unwrap();
    let out = model
        .complete(
            "select_memory",
            json!({"query":"coffee","candidates":{"c0":"likes coffee"}}),
            Duration::from_secs(3),
        )
        .await
        .unwrap();
    assert_eq!(out, json!({"ids": ["c0"]}));
    assert_eq!(attempts.load(Ordering::SeqCst), 3);
    server.await.unwrap();

    let temp_drop = TempDir::new().unwrap();
    let socket_drop = temp_drop.path().join("retry_pre_header_drop.sock");
    let listener_drop = UnixListener::bind(&socket_drop).unwrap();
    let drop_hits = Arc::new(AtomicUsize::new(0));
    let drop_hits_srv = drop_hits.clone();
    let server_drop = tokio::spawn(async move {
        for idx in 0..2 {
            let (mut stream, _) = listener_drop.accept().await.unwrap();
            let _ = read_http_request(&mut stream).await;
            drop_hits_srv.fetch_add(1, Ordering::SeqCst);
            if idx == 0 {
                drop(stream);
            } else {
                let body = chat_ok(r#"{"ids":["c0"]}"#);
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            }
        }
    });
    let model_drop = QwenModel::new(model_cfg(socket_drop)).unwrap();
    let out_drop = model_drop
        .complete(
            "select_memory",
            json!({"query":"coffee","candidates":{"c0":"likes coffee"}}),
            Duration::from_secs(3),
        )
        .await
        .unwrap();
    assert_eq!(out_drop, json!({"ids": ["c0"]}));
    assert_eq!(drop_hits.load(Ordering::SeqCst), 2);
    server_drop.await.unwrap();

    let temp_low = TempDir::new().unwrap();
    let socket_low = temp_low.path().join("retry_low_budget.sock");
    let listener_low = UnixListener::bind(&socket_low).unwrap();
    let low_hits = Arc::new(AtomicUsize::new(0));
    let low_hits_srv = low_hits.clone();
    let server_low = tokio::spawn(async move {
        let (mut stream, _) = listener_low.accept().await.unwrap();
        let _ = read_http_request(&mut stream).await;
        low_hits_srv.fetch_add(1, Ordering::SeqCst);
        let resp =
            "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 4\r\nConnection: close\r\n\r\nbusy";
        let _ = stream.write_all(resp.as_bytes()).await;
    });
    let model_low = QwenModel::new(model_cfg(socket_low)).unwrap();
    let err = model_low
        .complete(
            "select_memory",
            json!({"query":"coffee","candidates":{"c0":"likes coffee"}}),
            Duration::from_millis(300),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, Error::Model));
    assert_eq!(low_hits.load(Ordering::SeqCst), 1);
    server_low.await.unwrap();
}
