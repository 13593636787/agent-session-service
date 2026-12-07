//! Exercise the public contract through real Unix sockets and HTTP framing.
use agent_session_service::{
    api::ApiState,
    config::AgentSocket,
    error::Result,
    model::Model,
    recall::{Recall, RecallConfig},
    server::{self, SocketGuard},
    store::Store,
};
use async_trait::async_trait;
use serde_json::{json, Value};
use std::{
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{UnixListener, UnixStream},
    sync::Notify,
    task::JoinHandle,
};
use tokio_util::sync::CancellationToken;

struct NoModel;
#[async_trait]
impl Model for NoModel {
    async fn complete(&self, _task: &str, _input: Value, _budget: Duration) -> Result<Value> {
        panic!("this API test must not call a model")
    }
}
struct Running {
    path: PathBuf,
    cancel: CancellationToken,
    task: JoinHandle<Result<()>>,
    _guard: SocketGuard,
}
impl Running {
    async fn start(
        dir: &Path,
        store: Store,
        agent: &str,
        admin: bool,
        allowed_uids: Vec<u32>,
        model_socket: PathBuf,
    ) -> Self {
        Self::start_with_public_writer(
            dir,
            store,
            agent,
            admin,
            allowed_uids,
            model_socket,
            agent == "master-agent",
        )
        .await
    }

    async fn start_with_public_writer(
        dir: &Path,
        store: Store,
        agent: &str,
        admin: bool,
        allowed_uids: Vec<u32>,
        model_socket: PathBuf,
        public_writer: bool,
    ) -> Self {
        let path = dir.join(format!("{agent}.sock"));
        let (listener, guard) = server::bind(&path).await.unwrap();
        let state = ApiState {
            store: store.clone(),
            recall: Arc::new(
                Recall::new(store, Arc::new(NoModel), RecallConfig::default()).unwrap(),
            ),
            caller: AgentSocket {
                agent_id: agent.into(),
                socket_path: path.clone(),
                allowed_uids,
                public_writer,
                admin,
            },
            wake: Arc::new(Notify::new()),
            request_timeout: Duration::from_secs(2),
            model_socket,
        };
        let cancel = CancellationToken::new();
        let stop = cancel.clone();
        let task = tokio::spawn(async move { server::serve(listener, state, 8, stop).await });
        Self {
            path,
            cancel,
            task,
            _guard: guard,
        }
    }
    async fn stop(self) {
        self.cancel.cancel();
        self.task.await.unwrap().unwrap();
    }
}

#[tokio::test]
async fn public_writer_role_is_config_driven_and_not_tied_to_master_agent() {
    let (dir, _store, _model) = setup().await;
    let store = Store::open_with_public_agent(dir.path().join("role-public.sqlite"), "ha_agent")
        .await
        .unwrap();
    let ha = Running::start_with_public_writer(
        dir.path(),
        store.clone(),
        "ha_agent",
        false,
        vec![uid()],
        dir.path().join("model.sock"),
        true,
    )
    .await;
    let master = Running::start_with_public_writer(
        dir.path(),
        store,
        "master-agent",
        false,
        vec![uid()],
        dir.path().join("model.sock"),
        false,
    )
    .await;
    let trusted = headers("openid-a", "home-a");
    let body = json!({"thread_id":"thread","scope":"public"});
    assert_eq!(
        request(
            &master.path,
            "/v1/memory/clear",
            &trusted,
            Some(body.clone())
        )
        .await
        .0,
        403
    );
    assert_eq!(
        request(&ha.path, "/v1/memory/clear", &trusted, Some(body))
            .await
            .0,
        200
    );
    assert_eq!(
        request(
            &master.path,
            "/v1/threads/delete",
            &trusted,
            Some(json!({"thread_id":"thread"}))
        )
        .await
        .0,
        403
    );
    ha.stop().await;
    master.stop().await;
}
fn uid() -> u32 {
    std::fs::metadata("/proc/self").unwrap().uid()
}
fn headers<'a>(owner: &'a str, home: &'a str) -> Vec<(&'a str, &'a str)> {
    vec![
        ("x-subject-kind", "user"),
        ("x-speaker-verification", "verified"),
        ("x-openid", owner),
        ("x-home-id", home),
    ]
}
async fn request(
    path: &Path,
    endpoint: &str,
    headers: &[(&str, &str)],
    value: Option<Value>,
) -> (u16, Value) {
    let data = value.map(|v| v.to_string()).unwrap_or_default();
    let method = if data.is_empty() { "GET" } else { "POST" };
    let mut req=format!("{method} {endpoint} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n",data.len());
    for (name, value) in headers {
        req.push_str(&format!("{name}: {value}\r\n"));
    }
    req.push_str("\r\n");
    req.push_str(&data);
    let mut stream = UnixStream::connect(path).await.unwrap();
    stream.write_all(req.as_bytes()).await.unwrap();
    let mut output = Vec::new();
    tokio::time::timeout(Duration::from_secs(3), stream.read_to_end(&mut output))
        .await
        .unwrap()
        .unwrap();
    let text = String::from_utf8(output).unwrap();
    let (head, body) = text
        .split_once("\r\n\r\n")
        .unwrap_or_else(|| panic!("invalid response: {text}"));
    let status = head.split_whitespace().nth(1).unwrap().parse().unwrap();
    (
        status,
        serde_json::from_str(body).unwrap_or_else(|_| Value::String(body.into())),
    )
}
fn write(turn: &str, role: &str, ordinal: u32, final_message: bool, text: &str) -> Value {
    json!({"thread_id":"thread","message":{"message_id":format!("{turn}-{ordinal}"),
        "turn_id":turn,"ordinal":ordinal,"role":role,"content":text,"final_message":final_message}})
}
async fn setup() -> (tempfile::TempDir, Store, UnixListener) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("test.sqlite")).await.unwrap();
    let model = UnixListener::bind(dir.path().join("model.sock")).unwrap();
    (dir, store, model)
}

#[tokio::test]
async fn trusted_headers_are_required_unambiguous_and_cannot_be_overridden_by_payload() {
    let (dir, store, _model) = setup().await;
    let server = Running::start(
        dir.path(),
        store,
        "master-agent",
        false,
        vec![uid()],
        dir.path().join("model.sock"),
    )
    .await;
    let body = json!({"thread_id":"thread"});
    let trusted = headers("openid-a", "home-a");
    assert_eq!(
        request(&server.path, "/v1/context/public", &[], Some(body.clone()))
            .await
            .0,
        403
    );
    for index in 0..trusted.len() {
        let mut missing = trusted.clone();
        missing.remove(index);
        assert_eq!(
            request(
                &server.path,
                "/v1/context/public",
                &missing,
                Some(body.clone())
            )
            .await
            .0,
            403
        );
    }
    let mut duplicate = trusted.clone();
    duplicate.push(("x-openid", "openid-b"));
    assert_eq!(
        request(
            &server.path,
            "/v1/context/public",
            &duplicate,
            Some(body.clone())
        )
        .await
        .0,
        403
    );
    let mut unverified = trusted.clone();
    unverified[1] = ("x-speaker-verification", "device_bound_unverified");
    assert_eq!(
        request(
            &server.path,
            "/v1/context/public",
            &unverified,
            Some(body.clone())
        )
        .await
        .0,
        403
    );
    let forged = json!({"thread_id":"thread","agent_id":"uclaw"});
    assert_eq!(
        request(
            &server.path,
            "/v1/context/private/recent",
            &trusted,
            Some(forged)
        )
        .await
        .0,
        403
    );
    let owner_forged = json!({"thread_id":"thread","owner_id":"someone-else"});
    let rejected = request(
        &server.path,
        "/v1/context/public",
        &trusted,
        Some(owner_forged),
    )
    .await;
    assert_eq!(rejected.0, 422);
    assert_eq!(rejected.1["error"]["code"], "invalid_request");
    server.stop().await;
}

#[tokio::test]
async fn context_is_owner_home_and_agent_scoped_and_only_final_completion_enqueues_work() {
    let (dir, store, _model) = setup().await;
    let master = Running::start(
        dir.path(),
        store.clone(),
        "master-agent",
        false,
        vec![uid()],
        dir.path().join("model.sock"),
    )
    .await;
    let uclaw = Running::start(
        dir.path(),
        store,
        "uclaw",
        false,
        vec![uid()],
        dir.path().join("model.sock"),
    )
    .await;
    let trusted = headers("openid-a", "home-a");
    assert_eq!(
        request(
            &master.path,
            "/v1/messages",
            &trusted,
            Some(write("one", "user", 0, false, "公开原话"))
        )
        .await
        .0,
        200
    );
    let before = request(
        &master.path,
        "/v1/maintenance/status",
        &trusted,
        Some(json!({"thread_id":"thread"})),
    )
    .await
    .1;
    assert_eq!(before["counts"], json!({"pending":1}));
    assert_eq!(
        request(
            &master.path,
            "/v1/messages",
            &trusted,
            Some(write("one", "assistant", 1, false, "请补充楼层"))
        )
        .await
        .0,
        200
    );
    let before = request(
        &master.path,
        "/v1/maintenance/status",
        &trusted,
        Some(json!({"thread_id":"thread"})),
    )
    .await
    .1;
    assert_eq!(before["counts"], json!({"pending":3}));
    assert_eq!(
        request(
            &master.path,
            "/v1/messages",
            &trusted,
            Some(write("one", "user", 2, false, "二楼"))
        )
        .await
        .0,
        200
    );
    assert_eq!(
        request(
            &master.path,
            "/v1/messages",
            &trusted,
            Some(write("one", "assistant", 3, true, "已完成"))
        )
        .await
        .0,
        200
    );
    let after = request(
        &master.path,
        "/v1/maintenance/status",
        &trusted,
        Some(json!({"thread_id":"thread"})),
    )
    .await
    .1;
    assert_eq!(after["counts"]["pending"], 6);
    for identity in [headers("openid-b", "home-a"), headers("openid-a", "home-b")] {
        let result = request(
            &master.path,
            "/v1/context/public",
            &identity,
            Some(json!({"thread_id":"thread"})),
        )
        .await
        .1;
        assert!(result["recent_turns"].as_array().unwrap().is_empty());
    }
    let shared = request(
        &uclaw.path,
        "/v1/context/public",
        &trusted,
        Some(json!({"thread_id":"thread"})),
    )
    .await
    .1;
    assert_eq!(shared["recent_turns"].as_array().unwrap().len(), 2);
    assert_eq!(
        shared["recent_turns"][0]["messages"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        shared["recent_turns"][1]["messages"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let private = request(
        &uclaw.path,
        "/v1/context/private/recent",
        &trusted,
        Some(json!({"thread_id":"thread"})),
    )
    .await
    .1;
    assert!(private["recent_turns"].as_array().unwrap().is_empty());
    assert_eq!(
        request(
            &uclaw.path,
            "/v1/messages",
            &trusted,
            Some(write("one", "user", 0, false, "私有执行问题"))
        )
        .await
        .0,
        200
    );
    assert_eq!(
        request(
            &uclaw.path,
            "/v1/messages",
            &trusted,
            Some(write("one", "assistant", 1, true, "私有执行轨迹"))
        )
        .await
        .0,
        200
    );
    let shared = request(
        &uclaw.path,
        "/v1/context/public",
        &trusted,
        Some(json!({"thread_id":"thread"})),
    )
    .await
    .1;
    assert_eq!(shared["recent_turns"].as_array().unwrap().len(), 2);
    assert_eq!(
        shared["recent_turns"][0]["messages"][0]["content"],
        "公开原话"
    );
    master.stop().await;
    uclaw.stop().await;
}

#[tokio::test]
async fn admin_purge_is_only_available_on_admin_socket_and_scopes_target_owner() {
    let (dir, store, _model) = setup().await;
    let master = Running::start(
        dir.path(),
        store.clone(),
        "master-agent",
        false,
        vec![uid()],
        dir.path().join("model.sock"),
    )
    .await;
    let admin = Running::start(
        dir.path(),
        store,
        "admin",
        true,
        vec![uid()],
        dir.path().join("model.sock"),
    )
    .await;
    let trusted = headers("openid-a", "home-a");
    let body = json!({"thread_id":"thread"});
    assert_eq!(
        request(
            &master.path,
            "/v1/admin/purge",
            &trusted,
            Some(body.clone())
        )
        .await
        .0,
        403
    );
    assert_eq!(
        request(
            &admin.path,
            "/v1/context/public",
            &trusted,
            Some(body.clone())
        )
        .await
        .0,
        403
    );
    for owner in ["openid-a", "openid-b"] {
        let auth = headers(owner, "home-a");
        assert_eq!(
            request(
                &master.path,
                "/v1/messages",
                &auth,
                Some(write("one", "user", 0, false, "消息"))
            )
            .await
            .0,
            200
        );
        assert_eq!(
            request(
                &master.path,
                "/v1/messages",
                &auth,
                Some(write("one", "assistant", 1, true, "回复"))
            )
            .await
            .0,
            200
        );
    }
    assert_eq!(
        request(&admin.path, "/v1/admin/purge", &trusted, Some(body.clone()))
            .await
            .0,
        200
    );
    for (owner, expected) in [("openid-a", 0), ("openid-b", 1)] {
        let result = request(
            &master.path,
            "/v1/context/public",
            &headers(owner, "home-a"),
            Some(body.clone()),
        )
        .await
        .1;
        assert_eq!(result["recent_turns"].as_array().unwrap().len(), expected);
    }
    master.stop().await;
    admin.stop().await;
}

#[tokio::test]
async fn peer_uid_is_checked_before_http_and_readiness_probes_model_transport() {
    let (dir, store, _model) = setup().await;
    let denied = Running::start(
        dir.path(),
        store.clone(),
        "denied",
        false,
        vec![uid().wrapping_add(1)],
        dir.path().join("model.sock"),
    )
    .await;
    let mut stream = UnixStream::connect(&denied.path).await.unwrap();
    let _ = stream
        .write_all(b"GET /healthz HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .await;
    let mut byte = [0];
    let outcome = tokio::time::timeout(Duration::from_secs(1), stream.read(&mut byte))
        .await
        .unwrap();
    assert!(matches!(outcome, Ok(0) | Err(_)));
    denied.stop().await;
    let healthy = Running::start(
        dir.path(),
        store.clone(),
        "healthy",
        false,
        vec![uid()],
        dir.path().join("model.sock"),
    )
    .await;
    let result = request(&healthy.path, "/readyz", &[], None).await;
    assert_eq!(result.0, 200);
    assert_eq!(result.1["model_transport_ready"], true);
    assert_eq!(result.1["model_inference_checked"], false);
    healthy.stop().await;
    let broken = Running::start(
        dir.path(),
        store,
        "broken",
        false,
        vec![uid()],
        dir.path().join("missing-model.sock"),
    )
    .await;
    assert_eq!(request(&broken.path, "/readyz", &[], None).await.0, 503);
    assert_eq!(request(&broken.path, "/healthz", &[], None).await.0, 200);
    broken.stop().await;
}

#[tokio::test]
async fn request_body_limit_and_stale_socket_lifecycle_are_enforced() {
    let (dir, store, _model) = setup().await;
    let server = Running::start(
        dir.path(),
        store,
        "master-agent",
        false,
        vec![uid()],
        dir.path().join("model.sock"),
    )
    .await;
    let oversized = json!({"thread_id":"thread","query":"x".repeat(100*1024)});
    assert_eq!(
        request(
            &server.path,
            "/v1/context/private/search",
            &headers("openid-a", "home-a"),
            Some(oversized)
        )
        .await
        .0,
        413
    );
    assert!(server::bind(&server.path).await.is_err());
    let path = server.path.clone();
    server.stop().await;
    assert!(!path.exists());
    let stale = std::os::unix::net::UnixListener::bind(&path).unwrap();
    drop(stale);
    let (listener, guard) = server::bind(&path).await.unwrap();
    drop(listener);
    drop(guard);
    assert!(!path.exists());
    std::fs::write(&path, "must not unlink").unwrap();
    assert!(server::bind(&path).await.is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "must not unlink");
}

#[tokio::test]
async fn memory_state_views_are_cross_thread_but_strictly_owner_home_agent_scoped() {
    use agent_session_service::contract::{
        MaintenanceUpdate, MemoryEntry, MemoryKind, MemorySnapshot, Scope, SharedUpdate,
    };
    use sha2::{Digest, Sha256};
    let (dir, store, _model) = setup().await;
    let master = Running::start(
        dir.path(),
        store.clone(),
        "master-agent",
        false,
        vec![uid()],
        dir.path().join("model.sock"),
    )
    .await;
    let uclaw = Running::start(
        dir.path(),
        store.clone(),
        "uclaw",
        false,
        vec![uid()],
        dir.path().join("model.sock"),
    )
    .await;
    let trusted = headers("openid-a", "home-a");
    for (role, ordinal, done, text) in [
        ("user", 0, false, "记住私有归档事实"),
        ("assistant", 1, true, "已记录"),
    ] {
        assert_eq!(
            request(
                &uclaw.path,
                "/v1/messages",
                &trusted,
                Some(write("a", role, ordinal, done, text))
            )
            .await
            .0,
            200
        );
    }
    let job = store.claim_job().await.unwrap().unwrap();
    let entry = MemoryEntry {
        id: "private-item".into(),
        text: "归档事实".into(),
        kind: MemoryKind::Memory,
        created_at_ms: 1,
        create_time: "1970/01/01".into(),
        validity_date: String::new(),
        updated_at_ms: 1,
        last_accessed_at_ms: 0,
        source_thread_id: "thread".into(),
        source_turn_id: "a".into(),
        user_asserted: true,
        evidence: "记住私有归档事实".into(),

        recall_triggers: vec![],
        usage: Default::default(),
    };
    store
        .finish_job(
            job,
            MaintenanceUpdate {
                dream_cursor: None,
                memory_extracted: false,
                shared: vec![],
                private: Some(MemorySnapshot {
                    entries: vec![entry],
                    ..Default::default()
                }),
                summary: None,
            },
        )
        .await
        .unwrap();
    let private_final = store.claim_job_kind("memory").await.unwrap().unwrap();
    store
        .finish_job(private_final, MaintenanceUpdate::default())
        .await
        .unwrap();
    assert_eq!(
        request(
            &master.path,
            "/v1/messages",
            &trusted,
            Some(write("public", "user", 0, false, "以后默认音量40"))
        )
        .await
        .0,
        200
    );
    let public_job = store.claim_job_kind("memory").await.unwrap().unwrap();
    store
        .finish_job(
            public_job,
            MaintenanceUpdate {
                dream_cursor: None,
                shared: vec![SharedUpdate {
                    operation: agent_session_service::shared::Operation::Upsert,
                    id: String::new(),
                    category: "volume_preference".into(),
                    value: json!([{ "defaultVolumeCap":"40" }]),
                    expected_revision: 0,
                }],
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let query = json!({"thread_id":"another-thread"});
    let state = request(
        &uclaw.path,
        "/v1/memory/private/state",
        &trusted,
        Some(query.clone()),
    )
    .await;
    assert_eq!(state.0, 200);
    assert_eq!(state.1["memory"].as_array().unwrap().len(), 1);
    assert_eq!(state.1["content_bytes"], "归档事实\n".len());
    assert_eq!(state.1["limits"]["memory_items"], 200);
    assert!(request(
        &master.path,
        "/v1/memory/private/state",
        &trusted,
        Some(query.clone())
    )
    .await
    .1["memory"]
        .as_array()
        .unwrap()
        .is_empty());
    assert_eq!(
        request(
            &master.path,
            "/v1/memory/public/state",
            &trusted,
            Some(query.clone())
        )
        .await
        .1["categories"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    for isolated in [headers("openid-b", "home-a"), headers("openid-a", "home-b")] {
        assert!(request(
            &uclaw.path,
            "/v1/memory/private/state",
            &isolated,
            Some(query.clone())
        )
        .await
        .1["memory"]
            .as_array()
            .unwrap()
            .is_empty());
        assert!(request(
            &uclaw.path,
            "/v1/memory/public/state",
            &isolated,
            Some(query.clone())
        )
        .await
        .1["categories"]
            .as_array()
            .unwrap()
            .is_empty());
    }
    assert_eq!(
        request(
            &master.path,
            "/v1/memory/private/state",
            &trusted,
            Some(json!({"thread_id":"thread","agent_id":"uclaw"}))
        )
        .await
        .0,
        403
    );
    let digest = Sha256::digest(b"openid-a");
    let scope = Scope {
        owner_id: format!("usr:{digest:x}"),
        home_id: "home-a".into(),
        thread_id: "thread".into(),
        agent_id: "uclaw".into(),
    };
    assert_eq!(
        store.private(scope).await.unwrap().entries[0].last_accessed_at_ms,
        0,
        "state view must not count as actual recall"
    );
    master.stop().await;
    uclaw.stop().await;
}

#[tokio::test]
async fn tool_and_recent_options_are_exposed_on_http_and_invalid_bounds_are_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(":memory:").await.unwrap();
    let server = Running::start(
        dir.path(),
        store,
        "uclaw",
        false,
        vec![uid()],
        dir.path().join("model.sock"),
    )
    .await;
    let h = headers("user", "home");
    for n in 0..3 {
        let turn = format!("t{n}");
        for (ordinal, role, text, final_message) in [
            (0, "user", "归档", false),
            (1, "assistant", "处理中", false),
            (2, "tool", "已完成任务", false),
            (3, "assistant", "完成", true),
        ] {
            let (code, _) = request(
                &server.path,
                "/v1/messages",
                &h,
                Some(write(&turn, role, ordinal, final_message, text)),
            )
            .await;
            assert_eq!(code, 200);
        }
    }
    for (count, expected) in [(None, 2), (Some(1), 1), (Some(3), 3)] {
        let mut body = json!({"thread_id":"thread"});
        if let Some(n) = count {
            body["turn_count"] = json!(n);
        }
        let (code, result) = request(
            &server.path,
            "/v1/context/private/recent",
            &h,
            Some(body.clone()),
        )
        .await;
        assert_eq!(code, 200);
        assert_eq!(result["recent_turns"].as_array().unwrap().len(), expected);
        assert_eq!(result["recent_turns"][0]["messages"][2]["role"], "tool");
    }
    for body in [
        json!({"thread_id":"thread","turn_count":0}),
        json!({"thread_id":"thread","turn_count":101}),
        json!({"thread_id":"thread","turn_count":-1}),
    ] {
        let (code, _) = request(
            &server.path,
            "/v1/context/private/recent",
            &h,
            Some(body.clone()),
        )
        .await;
        assert_eq!(
            code,
            if body
                .get("turn_count")
                .and_then(Value::as_i64)
                .is_some_and(|v| v < 0)
            {
                422
            } else {
                400
            }
        );
    }
    for body in [
        json!({"thread_id":"thread","query":"归档","max_turns":0}),
        json!({"thread_id":"thread","query":"归档","max_bytes":0}),
        json!({"thread_id":"thread","query":"归档","max_bytes":1048577}),
    ] {
        let (code, _) = request(
            &server.path,
            "/v1/context/private/search",
            &h,
            Some(body.clone()),
        )
        .await;
        assert_eq!(code, 400);
    }
    server.stop().await;
}

#[tokio::test]
async fn human_review_endpoints_require_admin_and_verified_owner() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(":memory:").await.unwrap();
    let agent = Running::start(
        dir.path(),
        store.clone(),
        "uclaw",
        false,
        vec![uid()],
        dir.path().join("model.sock"),
    )
    .await;
    let admin = Running::start(
        dir.path(),
        store,
        "admin",
        true,
        vec![uid()],
        dir.path().join("model.sock"),
    )
    .await;
    let body = json!({"agent_id":"uclaw"});
    let (code, _) = request(
        &agent.path,
        "/v1/admin/maintenance/notifications",
        &headers("test-owner", "home"),
        Some(body.clone()),
    )
    .await;
    assert_ne!(code, 200);
    let (code, _) = request(
        &admin.path,
        "/v1/admin/maintenance/notifications",
        &[],
        Some(body.clone()),
    )
    .await;
    assert_eq!(code, 403);
    let (code, value) = request(
        &admin.path,
        "/v1/admin/maintenance/notifications",
        &headers("test-owner", "home"),
        Some(body),
    )
    .await;
    assert_eq!(code, 200);
    assert_eq!(value["notifications"], json!([]));
    let (code,_)=request(&admin.path,"/v1/admin/maintenance/resolve",&headers("test-owner","home"),Some(json!({"agent_id":"uclaw","decision":{"job_id":999,"action":"discard","note":"operator reviewed"}}))).await;
    assert_eq!(code, 404);
    agent.stop().await;
    admin.stop().await;
}
