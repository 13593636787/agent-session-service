use agent_session_service::{
    api::ApiState,
    config::AgentSocket,
    contract::{DEFAULT_PUBLIC_AGENT, MAX_TURN_ID_BYTES},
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
    assert_eq!(
        request_method(
            &master.path,
            "DELETE",
            "/v1/memory/public?all=true",
            &trusted,
            None
        )
        .await
        .0,
        403
    );
    assert_eq!(
        request_method(
            &ha.path,
            "DELETE",
            "/v1/memory/public?all=true",
            &trusted,
            None
        )
        .await
        .0,
        200
    );
    assert_eq!(
        request_method(
            &master.path,
            "DELETE",
            "/v1/threads/thread",
            &trusted,
            None
        )
        .await
        .0,
        403
    );
    assert_eq!(
        request_method(&ha.path, "DELETE", "/v1/threads/thread", &trusted, None)
            .await
            .0,
        200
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
async fn request_method(
    path: &Path,
    method: &str,
    endpoint: &str,
    headers: &[(&str, &str)],
    value: Option<Value>,
) -> (u16, Value) {
    let data = value.map(|v| v.to_string()).unwrap_or_default();
    let mut req = format!(
        "{method} {endpoint} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n",
        data.len()
    );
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
async fn request(
    path: &Path,
    endpoint: &str,
    headers: &[(&str, &str)],
    value: Option<Value>,
) -> (u16, Value) {
    let method = if value.is_none() { "GET" } else { "POST" };
    request_method(path, method, endpoint, headers, value).await
}
fn write(turn: &str, role: &str, ordinal: u32, _final_message: bool, text: &str) -> Value {
    json!({"thread_id":"thread","messages": [{"message_id":format!("{turn}-{ordinal}"),
        "turn_id":turn,"role":role,"content":text}]})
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
        store.clone(),
        "uclaw",
        false,
        vec![uid()],
        dir.path().join("model.sock"),
    )
    .await;
    let trusted = headers("openid-a", "home-a");
    let master_scope = {
        use sha2::{Digest, Sha256};
        let digest = Sha256::digest(b"openid-a");
        agent_session_service::contract::Scope {
            owner_id: format!("usr:{digest:x}"),
            home_id: "home-a".into(),
            thread_id: "thread".into(),
            agent_id: "master-agent".into(),
        }
    };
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
    let before = store.jobs(master_scope.clone()).await.unwrap();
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
    let before = store.jobs(master_scope.clone()).await.unwrap();
    assert_eq!(before["counts"], json!({"pending":2}));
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
    let after = store.jobs(master_scope).await.unwrap();
    assert_eq!(after["counts"]["pending"], 3);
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
    assert_eq!(shared["recent_turns"].as_array().unwrap().len(), 1);
    assert_eq!(shared["recent_turns"][0]["turn_id"], "one");
    assert_eq!(
        shared["recent_turns"][0]["messages"]
            .as_array()
            .unwrap()
            .len(),
        4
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
    assert_eq!(shared["recent_turns"].as_array().unwrap().len(), 1);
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
    let owner_a = {
        use sha2::{Digest, Sha256};
        let d = Sha256::digest(b"openid-a");
        format!("usr:{d:x}")
    };
    let purge_path = format!("/v1/admin/subjects/{owner_a}:purge");
    assert_eq!(
        request(
            &master.path,
            &purge_path,
            &trusted,
            Some(json!({"home_id":"home-a"}))
        )
        .await
        .0,
        403
    );
    assert_eq!(
        request(
            &master.path,
            "/v1/admin/purge",
            &trusted,
            Some(body.clone())
        )
        .await
        .0,
        404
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
        request(
            &admin.path,
            &purge_path,
            &[],
            Some(json!({"home_id":"home-a"}))
        )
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
    let result = request(&healthy.path, "/healthz?ready=true", &[], None).await;
    assert_eq!(result.0, 200);
    assert_eq!(result.1["model_transport_ready"], true);
    assert_eq!(result.1["model_inference_checked"], false);
    assert_eq!(request(&healthy.path, "/readyz", &[], None).await.0, 404);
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
    assert_eq!(
        request(&broken.path, "/healthz?ready=true", &[], None)
            .await
            .0,
        503
    );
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
        namespace: String::new(),
        memory_key: String::new(),
        row_revision: 1,
        ..Default::default()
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
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(store.claim_job_kind("memory").await.unwrap().is_none());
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
    let state = request(&uclaw.path, "/v1/memory/private", &trusted, None).await;
    assert_eq!(state.0, 200);
    assert_eq!(state.1["memories"].as_array().unwrap().len(), 1);
    assert_eq!(state.1["content_bytes"], "归档事实".len());
    assert!(state.1["limits"].get("memory_items").is_none());
    assert_eq!(state.1["limits"]["new_memory_text_bytes"], 512);
    assert!(request(&master.path, "/v1/memory/private", &trusted, None)
        .await
        .1["memories"]
        .as_array()
        .unwrap()
        .is_empty());
    assert_eq!(
        request(&master.path, "/v1/memory/public", &trusted, None)
            .await
            .1["categories"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    for isolated in [headers("openid-b", "home-a"), headers("openid-a", "home-b")] {
        assert!(request(&uclaw.path, "/v1/memory/private", &isolated, None)
            .await
            .1["memories"]
            .as_array()
            .unwrap()
            .is_empty());
        assert!(request(&uclaw.path, "/v1/memory/public", &isolated, None)
            .await
            .1["categories"]
            .as_array()
            .unwrap()
            .is_empty());
    }
    assert_eq!(
        request(
            &master.path,
            "/v1/memory/private?agent_id=uclaw",
            &trusted,
            None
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
async fn retired_dead_letter_endpoints_are_removed() {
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
    for path in [
        "/v1/admin/maintenance/notifications",
        "/v1/admin/maintenance/inspect",
        "/v1/admin/maintenance/resolve",
        "/v1/maintenance/status",
        "/v1/maintenance/retry",
        "/v1/memory/write",
        "/v1/memory/clear",
    ] {
        let (code, _) = request(&agent.path, path, &headers("test-owner", "home"), Some(json!({"agent_id":"uclaw"}))).await;
        assert_eq!(code, 404);
        let (code, _) = request(&admin.path, path, &headers("test-owner", "home"), Some(json!({"agent_id":"uclaw"}))).await;
        assert_eq!(code, 403);
    }
    agent.stop().await;
    admin.stop().await;
}

#[tokio::test]
async fn messages_and_maintenance_endpoints_enforce_ha_agent_turn_id_format() {
    let (dir, store, _model) = setup().await;
    let server = Running::start(
        dir.path(),
        store.clone(),
        DEFAULT_PUBLIC_AGENT,
        false,
        vec![uid()],
        dir.path().join("model.sock"),
    )
    .await;
    let h = headers("user-turn-id", "home-1");
    let test_scope = agent_session_service::contract::Scope {
        owner_id: "usr:turn_id_test".into(),
        home_id: "home-1".into(),
        thread_id: "thread".into(),
        agent_id: DEFAULT_PUBLIC_AGENT.into(),
    };
    let oversized = "x".repeat(MAX_TURN_ID_BYTES + 1);
    for (idx, bad) in ["", "turn id", "turn\nid", "turn\tid", oversized.as_str()]
        .into_iter()
        .enumerate()
    {
        let (code, body) = request(
            &server.path,
            "/v1/messages",
            &h,
            Some(json!({
                "thread_id": "thread",
                "messages": [{
                    "message_id": format!("bad-{idx}"),
                    "turn_id": bad,
                    "role": "user",
                    "content": "测试"
                }]
            })),
        )
        .await;
        assert_eq!(code, 400, "bad turn_id {bad:?}: {body}");
        assert_eq!(body["error"]["code"], "invalid_turn_id");

        assert!(store
            .enqueue_memory(test_scope.clone(), bad.into())
            .await
            .is_err());
        assert!(store
            .retry_job(test_scope.clone(), "memory".into(), bad.into())
            .await
            .is_err());
    }

    for (idx, good) in [
        "0195f1e2-7b3c-7000-8000-000000000001",
        "run_B8Kcq1DrEx",
        "run_77d44ff6-88e9-47c6-8ab9-974cacf1453c",
    ]
    .into_iter()
    .enumerate()
    {
        let (code, _) = request(
            &server.path,
            "/v1/messages",
            &h,
            Some(json!({
                "thread_id": "thread",
                "messages": [{
                    "message_id": format!("good-u-{idx}"),
                    "turn_id": good,
                    "role": "user",
                    "content": "开客厅灯"
                }]
            })),
        )
        .await;
        assert_eq!(code, 200, "good user turn_id {good}");
        let (code, _) = request(
            &server.path,
            "/v1/messages",
            &h,
            Some(json!({
                "thread_id": "thread",
                "messages": [{
                    "message_id": format!("good-a-{idx}"),
                    "turn_id": good,
                    "role": "assistant",
                    "content": "已打开客厅灯"
                }]
            })),
        )
        .await;
        assert_eq!(code, 200, "good assistant turn_id {good}");
    }
    let (code, ctx) = request(
        &server.path,
        "/v1/context/public",
        &h,
        Some(json!({"thread_id":"thread"})),
    )
    .await;
    assert_eq!(code, 200);
    let turns = ctx["recent_turns"].as_array().unwrap();
    assert_eq!(turns.len(), 2);
    assert_eq!(turns[0]["turn_id"], "run_B8Kcq1DrEx");
    assert_eq!(turns[1]["turn_id"], "run_77d44ff6-88e9-47c6-8ab9-974cacf1453c");

    let long_turn_id = format!("run_{}", "a".repeat(120));
    let long_user_msg_id = format!("{long_turn_id}_msg_0195f1e2-7b3c-7000-8000-000000000099");
    let long_asst_msg_id = format!("{long_turn_id}_msg_0195f1e2-7b3c-7000-8000-00000000009a");
    assert!(long_user_msg_id.len() > 128 && long_user_msg_id.len() <= 256);

    let (code, body) = request(
        &server.path,
        "/v1/messages",
        &h,
        Some(json!({
            "thread_id": "thread",
            "messages": [{
                "message_id": long_user_msg_id,
                "turn_id": long_turn_id,
                "role": "user",
                "content": "调暗书房灯"
            }]
        })),
    )
    .await;
    assert_eq!(code, 200, "{body}");
    assert_eq!(body["completed"], false);

    let (code_legacy_single, _) = request(
        &server.path,
        "/v1/messages",
        &h,
        Some(json!({
            "thread_id": "thread",
            "message": {
                "message_id": "legacy-single-rejected",
                "turn_id": long_turn_id,
                "role": "user",
                "content": "单条message模式已移除"
            }
        })),
    )
    .await;
    assert_eq!(code_legacy_single, 422);

    let (code_legacy_ordinal, _) = request(
        &server.path,
        "/v1/messages",
        &h,
        Some(json!({
            "thread_id": "thread",
            "messages": [{
                "message_id": "legacy-ordinal-rejected",
                "turn_id": long_turn_id,
                "ordinal": 0,
                "role": "user",
                "content": "ordinal字段已移除"
            }]
        })),
    )
    .await;
    assert_eq!(code_legacy_ordinal, 422);

    let (code, reject_final) = request(
        &server.path,
        "/v1/messages",
        &h,
        Some(json!({
            "thread_id": "thread",
            "messages": [{
                "message_id": format!("{long_turn_id}_reject"),
                "turn_id": long_turn_id,
                "role": "assistant",
                "content": "不应接受final_message",
                "final_message": true
            }]
        })),
    )
    .await;
    assert_eq!(code, 422, "{reject_final}");

    let (code, mid_body) = request(
        &server.path,
        "/v1/messages",
        &h,
        Some(json!({
            "thread_id": "thread",
            "messages": [{
                "message_id": format!("{long_turn_id}_mid"),
                "turn_id": long_turn_id,
                "role": "assistant",
                "content": "正在调整"
            }]
        })),
    )
    .await;
    assert_eq!(code, 200, "{mid_body}");
    assert_eq!(mid_body["completed"], true);

    let assistant_req = json!({
        "thread_id": "thread",
        "messages": [{
            "message_id": long_asst_msg_id,
            "turn_id": long_turn_id,
            "role": "assistant",
            "content": "已调暗书房灯"
        }]
    });
    let (code, final_body) = request(
        &server.path,
        "/v1/messages",
        &h,
        Some(assistant_req.clone()),
    )
    .await;
    assert_eq!(code, 200, "{final_body}");
    assert_eq!(final_body["completed"], true);

    let (code, replay_body) = request(&server.path, "/v1/messages", &h, Some(assistant_req)).await;
    assert_eq!(code, 200, "{replay_body}");
    assert_eq!(replay_body["duplicate"], true);
    assert_eq!(replay_body["completed"], true);

    let (code, ctx_after) = request(
        &server.path,
        "/v1/context/public",
        &h,
        Some(json!({"thread_id":"thread"})),
    )
    .await;
    assert_eq!(code, 200);
    let turns_after = ctx_after["recent_turns"].as_array().unwrap();
    assert_eq!(turns_after.len(), 2);
    assert_eq!(turns_after[1]["turn_id"], long_turn_id);
    assert_eq!(turns_after[1]["messages"].as_array().unwrap().len(), 3);
    server.stop().await;
}
