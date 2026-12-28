use agent_session_service::{
    api::ApiState,
    config::AgentSocket,
    contract::{MessageInput, Role, Scope},
    langfuse::{LangfuseClient, LangfuseConfig},
    lifecycle::{Maintenance, MaintenanceConfig},
    model::{ModelConfig, PromptVersion, QwenModel, SlotRouting, TokenLimits},
    recall::{Recall, RecallConfig},
    shared::Policy,
    store::Store,
};
use axum::{
    extract::{Path as AxumPath, Query, State},
    http::{HeaderMap, StatusCode},
    routing::{get, post},
    Json, Router,
};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tempfile::tempdir;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, UnixListener},
    sync::Notify,
};
use tokio_util::sync::CancellationToken;

#[derive(Default)]
struct MockLangfuseState {
    auth_headers: Mutex<Vec<String>>,
    events: Mutex<Vec<Value>>,
    prompts: Mutex<HashMap<String, (String, u64)>>,
    fail_prompts: Mutex<bool>,
}

async fn mock_ingest(
    State(st): State<Arc<MockLangfuseState>>,
    headers: HeaderMap,
    Json(payload): Json<Value>,
) -> StatusCode {
    if let Some(auth) = headers.get("authorization").and_then(|v| v.to_str().ok()) {
        st.auth_headers.lock().unwrap().push(auth.to_owned());
    }
    if let Some(batch) = payload.get("batch").and_then(Value::as_array) {
        st.events.lock().unwrap().extend(batch.iter().cloned());
    }
    StatusCode::OK
}

async fn mock_get_prompt(
    State(st): State<Arc<MockLangfuseState>>,
    AxumPath(name): AxumPath<String>,
    Query(_params): Query<HashMap<String, String>>,
) -> (StatusCode, Json<Value>) {
    if *st.fail_prompts.lock().unwrap() {
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error": "down"})));
    }
    let decoded = name.replace("%2F", "/");
    if let Some((text, ver)) = st.prompts.lock().unwrap().get(&decoded).cloned() {
        (
            StatusCode::OK,
            Json(json!({
                "name": decoded,
                "version": ver,
                "prompt": text,
                "labels": ["production"]
            })),
        )
    } else {
        (StatusCode::NOT_FOUND, Json(json!({"error": "not_found"})))
    }
}

async fn start_mock_langfuse() -> (String, Arc<MockLangfuseState>) {
    let state = Arc::new(MockLangfuseState::default());
    let app = Router::new()
        .route("/api/public/ingestion", post(mock_ingest))
        .route("/api/public/v2/prompts/{*name}", get(mock_get_prompt))
        .with_state(state.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{addr}"), state)
}

async fn start_mock_llm_uds(
    path: std::path::PathBuf,
    reply_content: String,
    seen_system_prompts: Arc<Mutex<Vec<String>>>,
) {
    let listener = UnixListener::bind(&path).unwrap();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let reply = reply_content.clone();
            let seen = seen_system_prompts.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 65536];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    return;
                }
                let raw = String::from_utf8_lossy(&buf[..n]);
                if let Some(pos) = raw.find("\r\n\r\n") {
                    if let Ok(req) = serde_json::from_str::<Value>(&raw[pos + 4..]) {
                        if let Some(sys) = req["messages"][0]["content"].as_str() {
                            seen.lock().unwrap().push(sys.to_owned());
                        }
                    }
                }
                let body = json!({
                    "choices": [{
                        "finish_reason": "stop",
                        "message": { "role": "assistant", "content": reply }
                    }],
                    "usage": {
                        "prompt_tokens": 120,
                        "completion_tokens": 25,
                        "total_tokens": 145
                    }
                })
                .to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            });
        }
    });
}

#[tokio::test]
async fn langfuse_disabled_switch_emits_zero_events() {
    let (host, mock) = start_mock_langfuse().await;
    let cfg = LangfuseConfig {
        enabled: false,
        host,
        ..Default::default()
    };
    let lf = LangfuseClient::with_credentials(cfg, "pk-test", "sk-test");
    assert!(!lf.is_enabled());
    lf.record_trace(agent_session_service::langfuse::TraceRecord {
        id: "t-disabled".into(),
        name: "noop".into(),
        user_id: None,
        session_id: None,
        input: None,
        output: None,
        metadata: json!({}),
        tags: vec![],
    });
    lf.flush().await;
    assert!(mock.events.lock().unwrap().is_empty());
}

#[tokio::test]
async fn langfuse_full_pipeline_traces_generations_prompts_scrubbing_and_linking() {
    let (host, mock) = start_mock_langfuse().await;
    mock.prompts.lock().unwrap().insert(
        "agent-session/extract_private_memory/zh".into(),
        ("REMOTE_PROMPT_V2_PRIVATE".into(), 2),
    );
    mock.prompts.lock().unwrap().insert(
        "agent-session/select_memory/zh".into(),
        ("REMOTE_PROMPT_V2_SELECT".into(), 3),
    );

    let dir = tempdir().unwrap();
    let db_path = dir.path().join("session.sqlite");
    let llm_sock = dir.path().join("llm.sock");
    let seen_prompts = Arc::new(Mutex::new(Vec::new()));
    start_mock_llm_uds(
        llm_sock.clone(),
        json!({
            "private": [{
                "operation": "insert",
                "target_ids": [],
                "text": "用户每周二晚上参加木工课",
                "recall_triggers": ["木工", "兴趣", "晚间"],
                "validity_date": "",
                "evidence": "我每周二晚上去上木工课"
            }]
        })
        .to_string(),
        seen_prompts.clone(),
    )
    .await;

    let lf_cfg = LangfuseConfig {
        enabled: true,
        host: host.clone(),
        environment: "test-env".into(),
        capture_content: true,
        batch_size: 8,
        flush_interval_ms: 100,
        prompt_management_enabled: true,
        prompt_label: "production".into(),
        prompt_cache_ttl_secs: 5,
        ..Default::default()
    };
    let lf = LangfuseClient::with_credentials(lf_cfg, "pk-lf-test", "sk-lf-secret");
    assert!(lf.is_enabled());

    let store = Store::open_with_public_agent(&db_path, "master-agent")
        .await
        .unwrap()
        .with_langfuse(lf.clone());
    let model = Arc::new(
        QwenModel::new(ModelConfig {
            socket_path: llm_sock.clone(),
            endpoint: "/v1/chat/completions".into(),
            model: "test-qwen".into(),
            app_id: None,
            openid_env: None,
            max_response_bytes: 131072,
            json_repair_retries: 1,
            token_limits: TokenLimits::default(),
            slots: SlotRouting::default(),
            background_concurrency: Some(2),
            prompt_language: agent_session_service::model::PromptLanguage::Auto,
            prompt_version: PromptVersion::V2,
            max_context_tokens: 4096,
        })
        .unwrap()
        .with_langfuse(lf.clone()),
    );
    let recall = Arc::new(Recall::new(store.clone(), model.clone(), RecallConfig::default()).unwrap());
    let wake = Arc::new(Notify::new());
    let worker = Arc::new(Maintenance {
        store: store.clone(),
        model: model.clone(),
        policy: Arc::new(Policy::defaults().unwrap()),
        config: MaintenanceConfig {
            poll_ms: 100,
            ..Default::default()
        },
        wake: wake.clone(),
    });
    let cancel = CancellationToken::new();
    let w_task = {
        let w = worker.clone();
        let c = cancel.clone();
        tokio::spawn(async move { w.run(c, "memory").await })
    };

    let api_sock = dir.path().join("uclaw.sock");
    let (listener, _guard) = agent_session_service::server::bind(&api_sock).await.unwrap();
    let uid = std::os::unix::fs::MetadataExt::uid(&std::fs::metadata("/proc/self").unwrap());
    let state = ApiState {
        store: store.clone(),
        recall: recall.clone(),
        caller: AgentSocket {
            agent_id: "uclaw".into(),
            socket_path: api_sock.clone(),
            allowed_uids: vec![uid],
            public_writer: false,
            admin: false,
        },
        wake: wake.clone(),
        request_timeout: Duration::from_secs(10),
        model_socket: llm_sock.clone(),
    };
    let s_task = {
        let c = cancel.clone();
        tokio::spawn(async move {
            let _ = agent_session_service::server::serve(listener, state, 16, c).await;
        })
    };

    let post_uds = |path: &str, body: Value, trace_id: &str| {
        let sock = api_sock.clone();
        let path = path.to_owned();
        let trace_id = trace_id.to_owned();
        async move {
            let mut stream = tokio::net::UnixStream::connect(&sock).await.unwrap();
            let raw_body = body.to_string();
            let req = format!(
                "POST {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nx-subject-kind: user\r\nx-speaker-verification: verified\r\nx-openid: openid-lf-1\r\nx-home-id: home-lf-1\r\nx-langfuse-trace-id: {trace_id}\r\nx-langfuse-tags: eval,suite:full\r\nConnection: close\r\n\r\n{}",
                raw_body.len(),
                raw_body
            );
            stream.write_all(req.as_bytes()).await.unwrap();
            let mut out = Vec::new();
            stream.read_to_end(&mut out).await.unwrap();
            String::from_utf8_lossy(&out).to_string()
        }
    };

    let resp1 = post_uds(
        "/v1/messages",
        json!({
            "thread_id": "thr-lf-1",
            "lang": "zh-Hans",
            "message": {
                "message_id": "m1",
                "turn_id": "turn-1",
                "role": "user",
                "content": "我每周二晚上去上木工课"
            }
        }),
        "trace-msg-1",
    )
    .await;
    assert!(resp1.contains("200 OK"), "{resp1}");
    assert!(resp1.to_ascii_lowercase().contains("x-langfuse-trace-id: trace-msg-1"));

    let resp_cred = post_uds(
        "/v1/messages",
        json!({
            "thread_id": "thr-lf-1",
            "lang": "zh-Hans",
            "message": {
                "message_id": "m2",
                "turn_id": "turn-2",
                "role": "user",
                "content": "我的银行卡取款密码是654321，帮我记住"
            }
        }),
        "trace-cred-1",
    )
    .await;
    assert!(resp_cred.contains("200 OK"));

    for _ in 0..50 {
        let sc = Scope {
            owner_id: format!(
                "usr:{:x}",
                <sha2::Sha256 as sha2::Digest>::digest(b"openid-lf-1")
            ),
            home_id: "home-lf-1".into(),
            thread_id: "thr-lf-1".into(),
            agent_id: "uclaw".into(),
        };
        let priv_snap = store.private(sc).await.unwrap();
        if !priv_snap.entries.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let resp_recall = post_uds(
        "/v1/memory/private/recall",
        json!({
            "thread_id": "thr-lf-1",
            "query": "我周二晚上有什么安排？",
            "lang": "zh-Hans",
            "timeout_ms": 0
        }),
        "trace-recall-1",
    )
    .await;
    assert!(resp_recall.contains("200 OK"), "{resp_recall}");

    let resp_ctx = post_uds(
        "/v1/context/private/search",
        json!({
            "thread_id": "thr-lf-1",
            "query": "木工课",
            "lang": "zh-Hans",
            "timeout_ms": 0
        }),
        "trace-ctx-1",
    )
    .await;
    assert!(resp_ctx.contains("200 OK"), "{resp_ctx}");

    let resp_pub = post_uds(
        "/v1/memory/public/recall",
        json!({
            "thread_id": "thr-lf-1",
            "query": "放点音乐",
            "lang": "zh-Hans"
        }),
        "trace-pub-1",
    )
    .await;
    assert!(resp_pub.contains("200 OK"), "{resp_pub}");

    lf.flush().await;
    cancel.cancel();
    let _ = w_task.await;
    let _ = s_task.await;
    lf.shutdown().await;

    let events = mock.events.lock().unwrap().clone();
    assert!(!events.is_empty(), "expected Langfuse ingestion events");
    assert!(
        mock.auth_headers
            .lock()
            .unwrap()
            .iter()
            .all(|h| h.starts_with("Basic ")),
        "Basic auth required"
    );

    let has_event = |kind: &str, trace_id: &str, name_contains: &str| {
        events.iter().any(|e| {
            e["type"] == kind
                && (e["body"]["traceId"] == trace_id || e["body"]["id"] == trace_id)
                && e["body"]["name"]
                    .as_str()
                    .is_some_and(|n| n.contains(name_contains))
        })
    };

    assert!(has_event("trace-create", "trace-msg-1", "api.messages.write"));
    assert!(has_event("span-create", "trace-msg-1", "prefilter.private"));
    assert!(has_event("span-create", "trace-msg-1", "maintenance.private_memory"));
    assert!(has_event("span-create", "trace-msg-1", "extraction.private_memory"));
    assert!(has_event("generation-create", "trace-msg-1", "llm.extract_private_memory"));

    let gen = events
        .iter()
        .find(|e| {
            e["type"] == "generation-create" && e["body"]["name"] == "llm.extract_private_memory"
        })
        .unwrap();
    assert_eq!(
        gen["body"]["promptName"],
        "agent-session/extract_private_memory/zh"
    );
    assert_eq!(gen["body"]["promptVersion"], 2);
    assert_eq!(gen["body"]["usage"]["input"], 120);
    assert_eq!(gen["body"]["usage"]["output"], 25);
    assert!(
        seen_prompts
            .lock()
            .unwrap()
            .iter()
            .any(|p| p.contains("REMOTE_PROMPT_V2_PRIVATE")),
        "remote prompt from Langfuse must be used"
    );

    assert!(has_event("trace-create", "trace-recall-1", "api.memory.private.recall"));
    assert!(has_event("span-create", "trace-recall-1", "retrieval.candidates"));
    assert!(has_event("span-create", "trace-recall-1", "fallback.bm25_decay"));

    let cand_span = events
        .iter()
        .find(|e| {
            e["type"] == "span-create"
                && e["body"]["traceId"] == "trace-recall-1"
                && e["body"]["name"] == "retrieval.candidates"
        })
        .unwrap();
    assert!(
        cand_span["body"]["output"]["filler_clean"]["cur_matched_fillers"]
            .as_array()
            .is_some_and(|arr| arr.iter().any(|v| v == "有什么")),
        "expected filler_clean trace on retrieval.candidates: {cand_span}"
    );
    assert_eq!(cand_span["body"]["metadata"]["b_triggers"], 0.25);

    let fb_span = events
        .iter()
        .find(|e| {
            e["type"] == "span-create"
                && e["body"]["traceId"] == "trace-recall-1"
                && e["body"]["name"] == "fallback.bm25_decay"
        })
        .unwrap();
    assert!(fb_span["body"]["output"]["gating_boundary"]["idf_max"].is_number());
    assert!(fb_span["body"]["output"]["gating_boundary"]["norm_cur_floor"].is_number());
    assert!(fb_span["body"]["output"]["gating_boundary"]["max_cur_norm"].is_number());
    assert_eq!(fb_span["body"]["output"]["touch_reinforce_score"], false);

    assert!(has_event("trace-create", "trace-ctx-1", "api.context.private.search"));
    assert!(has_event("span-create", "trace-ctx-1", "fallback.fts5_bm25"));
    let ctx_fb_span = events
        .iter()
        .find(|e| {
            e["type"] == "span-create"
                && e["body"]["traceId"] == "trace-ctx-1"
                && e["body"]["name"] == "fallback.fts5_bm25"
        })
        .unwrap();
    assert!(ctx_fb_span["body"]["output"]["filler_clean"].is_object());
    assert!(ctx_fb_span["body"]["output"]["gating_boundary"]["used_context_terms"].is_boolean());

    assert!(has_event("trace-create", "trace-pub-1", "api.memory.public.recall"));
    assert!(has_event("span-create", "trace-pub-1", "recall.public_memory"));

    let all_json = serde_json::to_string(&events).unwrap();
    assert!(
        !all_json.contains("654321"),
        "credentials must be scrubbed before sending to Langfuse"
    );
    assert!(all_json.contains("[REDACTED_CREDENTIAL]"));

    *mock.fail_prompts.lock().unwrap() = true;
    let fallback_prompt = lf.resolve_prompt("dream_consolidate", false, "LOCAL_FALLBACK").await;
    assert_eq!(fallback_prompt.text, "LOCAL_FALLBACK");
    assert_eq!(fallback_prompt.source, "local_fallback");
}

#[tokio::test]
async fn langfuse_fail_open_when_endpoint_unreachable() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("failopen.sqlite");
    let lf = LangfuseClient::with_credentials(
        LangfuseConfig {
            enabled: true,
            host: "http://127.0.0.1:1".into(),
            timeout_ms: 500,
            flush_interval_ms: 100,
            ..Default::default()
        },
        "pk-test",
        "sk-test",
    );
    let store = Store::open(&db_path).await.unwrap().with_langfuse(lf.clone());
    let sc = Scope {
        owner_id: "usr:failopen".into(),
        home_id: "h1".into(),
        thread_id: "t1".into(),
        agent_id: "uclaw".into(),
    };
    let out = store
        .append(
            sc,
            MessageInput {
                message_id: "fo1".into(),
                turn_id: "turn-fo".into(),
                ordinal: 0,
                role: Role::User,
                content: "hello".into(),
                lang: "en".into(),
            },
        )
        .await
        .unwrap();
    assert!(out["message_seq"].as_i64().unwrap() >= 1);
    lf.shutdown().await;
}
