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
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::{
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
    sync::Notify,
    task::JoinHandle,
};
use tokio_util::sync::CancellationToken;

struct NoModel;
#[async_trait]
impl Model for NoModel {
    async fn complete(&self, _task: &str, _input: Value, _budget: Duration) -> Result<Value> {
        panic!("stage2 test must not call model")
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
                allowed_uids: vec![std::fs::metadata("/proc/self").unwrap().uid()],
                public_writer,
                admin,
            },
            wake: Arc::new(Notify::new()),
            request_timeout: Duration::from_secs(2),
            model_socket: dir.join("model.sock"),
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

async fn send_req(
    socket: &Path,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<Value>,
) -> (u16, Value) {
    let mut stream = UnixStream::connect(socket).await.unwrap();
    let payload = body.as_ref().map(|v| v.to_string()).unwrap_or_default();
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Length: {}\r\n",
        payload.len()
    );
    if body.is_some() {
        req.push_str("Content-Type: application/json\r\n");
    }
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    req.push_str(&payload);
    stream.write_all(req.as_bytes()).await.unwrap();
    let mut resp = Vec::new();
    stream.read_to_end(&mut resp).await.unwrap();
    let text = String::from_utf8(resp).unwrap();
    let (head, raw_body) = text.split_once("\r\n\r\n").unwrap();
    let status: u16 = head
        .lines()
        .next()
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let parsed = serde_json::from_str(raw_body).unwrap_or_else(|_| json!({"raw": raw_body}));
    (status, parsed)
}

fn hdr_verified<'a>(openid: &'a str, home: &'a str) -> Vec<(&'a str, &'a str)> {
    vec![
        ("x-subject-kind", "user"),
        ("x-speaker-verification", "verified"),
        ("x-openid", openid),
        ("x-home-id", home),
    ]
}

fn hdr_unverified<'a>(openid: &'a str, home: &'a str) -> Vec<(&'a str, &'a str)> {
    vec![
        ("x-subject-kind", "user"),
        ("x-speaker-verification", "device_bound_unverified"),
        ("x-openid", openid),
        ("x-home-id", home),
    ]
}

fn hdr_device(principal: &str) -> Vec<(&str, &str)> {
    vec![
        ("x-subject-kind", "device_public"),
        ("x-speaker-verification", "public_unverified"),
        ("x-device-principal", principal),
    ]
}

#[tokio::test]
async fn thread_upsert_cursor_pagination_voice_immutability_and_tier_isolation() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open_with_public_agent(dir.path().join("stage2_crud.sqlite"), "ha_agent")
        .await
        .unwrap();
    let ha = Running::start(dir.path(), store.clone(), "ha_agent", false, true).await;
    let uclaw = Running::start(dir.path(), store.clone(), "uclaw", false, false).await;
    let h_a = hdr_verified("alice", "h1");
    let h_a_unver = hdr_unverified("alice", "h1");
    let h_b = hdr_verified("bob", "h1");
    let h_dev = hdr_device("dev:h1:sn01");

    let (st, _) = send_req(
        &uclaw.path,
        "PUT",
        "/v1/threads",
        &h_a,
        Some(json!({"threadId": "t-denied"})),
    )
    .await;
    assert_eq!(st, 403);

    for (tid, ttype, title) in [
        ("t:1", "default", "普通对话1"),
        ("t:2", "voice", "语音对话"),
        ("t:3", "audio", "音频对话"),
        ("t:4", "agent", "专家对话"),
    ] {
        let (st, body) = send_req(
            &ha.path,
            "PUT",
            "/v1/threads",
            &h_a,
            Some(json!({"threadId": tid, "threadType": ttype, "title": title})),
        )
        .await;
        assert_eq!(st, 200, "create {tid} failed: {body}");
        assert_eq!(body["threadId"], tid);
        assert_eq!(body["contentRevision"], 1);
        assert_eq!(body["mutationRevision"], 0);
        tokio::time::sleep(Duration::from_millis(2)).await;
    }

    let (st, body) = send_req(
        &ha.path,
        "PUT",
        "/v1/threads",
        &h_b,
        Some(json!({"threadId": "t:1", "title": "Bob同名线程"})),
    )
    .await;
    assert_eq!(st, 200, "composite PK must allow bob to use t:1: {body}");

    let (st, _) = send_req(
        &ha.path,
        "PUT",
        "/v1/threads",
        &h_a_unver,
        Some(json!({"threadId": "t:1"})),
    )
    .await;
    assert_eq!(st, 403);

    let (st, _) = send_req(
        &ha.path,
        "PUT",
        "/v1/threads",
        &h_a_unver,
        Some(json!({"threadId": "t-unver", "threadType": "voice"})),
    )
    .await;
    assert_eq!(st, 200);

    let (st, _) = send_req(
        &ha.path,
        "PUT",
        "/v1/threads",
        &h_dev,
        Some(json!({"threadId": "t-dev", "threadType": "voice"})),
    )
    .await;
    assert_eq!(st, 200);

    let (st, page1) = send_req(&uclaw.path, "GET", "/v1/threads?limit=2", &h_a, None).await;
    assert_eq!(st, 200);
    assert_eq!(page1["threads"].as_array().unwrap().len(), 2);
    assert_eq!(page1["hasMore"], true);
    let cursor = page1["nextCursor"].as_str().unwrap().to_owned();
    let (st, page2) = send_req(
        &uclaw.path,
        "GET",
        &format!("/v1/threads?limit=2&cursor={cursor}"),
        &h_a,
        None,
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(page2["threads"].as_array().unwrap().len(), 2);
    assert_eq!(page2["hasMore"], false);

    let (st, updated) = send_req(
        &ha.path,
        "PUT",
        "/v1/threads",
        &h_a,
        Some(json!({
            "threadId": "t:1",
            "title": "更新标题",
            "pinnedExpertId": "file-organizer",
            "preferences": {"mode": "deep"}
        })),
    )
    .await;
    assert_eq!(st, 200, "upsert update failed: {updated}");
    assert_eq!(updated["title"], "更新标题");
    assert_eq!(updated["pinnedExpertId"], "file-organizer");
    assert_eq!(updated["preferences"]["mode"], "deep");

    let (st, _) = send_req(
        &ha.path,
        "PUT",
        "/v1/threads",
        &h_a,
        Some(json!({"threadId": "t:2", "threadType": "default"})),
    )
    .await;
    assert_eq!(st, 400);

    let (st, _) = send_req(&uclaw.path, "DELETE", "/v1/threads/t:2", &h_a, None).await;
    assert_eq!(st, 403);

    let (st, _) = send_req(&ha.path, "DELETE", "/v1/threads/t:2", &h_a_unver, None).await;
    assert_eq!(st, 403);

    let (st, del_one) = send_req(&ha.path, "DELETE", "/v1/threads/t:2", &h_a, None).await;
    assert_eq!(st, 200);
    assert_eq!(del_one["deleted"], true);

    let (st, del_idem) = send_req(&ha.path, "DELETE", "/v1/threads/t:2", &h_a, None).await;
    assert_eq!(st, 200);
    assert_eq!(del_idem["deleted"], false);

    for (method, path) in [
        ("POST", "/v1/threads/t:1/notices"),
        ("POST", "/v1/threads/t:1:prepare-regenerate"),
        ("POST", "/v1/threads/t:1/turns:record"),
        ("POST", "/v1/threads/t:1:read"),
        ("POST", "/v1/threads:status"),
        ("POST", "/v1/threads:delete"),
        ("POST", "/v1/threads/t:1/user-messages"),
        ("POST", "/v1/threads/delete"),
    ] {
        let (st, _) = send_req(&ha.path, method, path, &h_a, Some(json!({}))).await;
        assert!(
            matches!(st, 404 | 405),
            "removed route {method} {path} must return 404/405, got {st}"
        );
    }

    ha.stop().await;
    uclaw.stop().await;
}

#[tokio::test]
async fn unified_messages_three_tier_read_write_ordering_and_cascade_delete() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("stage2_msgs.sqlite");
    let store = Store::open_with_public_agent(&db_path, "ha_agent")
        .await
        .unwrap();
    let ha = Running::start(dir.path(), store.clone(), "ha_agent", false, true).await;
    let uclaw = Running::start(dir.path(), store.clone(), "uclaw", false, false).await;
    let h_a = hdr_verified("alice", "h1");
    let h_a_unver = hdr_unverified("alice", "h1");
    let h_dev = hdr_device("dev:h1:sn01");

    let (st, _) = send_req(
        &ha.path,
        "PUT",
        "/v1/threads",
        &h_a,
        Some(json!({"threadId": "t-main", "title": "主会话"})),
    )
    .await;
    assert_eq!(st, 200);

    for (turn, mid, ord, role, content) in [
        ("turn-1", "m-u1", 0, "user", "帮我查一下明天上海天气"),
        ("turn-1", "m-a1", 1, "assistant", "明天上海晴转多云，18到26度"),
        ("turn-2", "m-u2", 0, "user", "顺便记一下我喜欢简洁回复"),
        ("turn-2", "m-a2", 1, "assistant", "好的，后续都会简洁回复"),
    ] {
        let (st, body) = send_req(
            &ha.path,
            "POST",
            "/v1/messages",
            &h_a,
            Some(json!({
                "thread_id": "t-main",
                "message": {
                    "turn_id": turn,
                    "message_id": mid,
                    "ordinal": ord,
                    "role": role,
                    "content": content
                }
            })),
        )
        .await;
        assert_eq!(st, 200, "write {mid} failed: {body}");
        assert_eq!(body["duplicate"], false);
        tokio::time::sleep(Duration::from_millis(2)).await;
    }

    let (st, list_asc) = send_req(
        &uclaw.path,
        "GET",
        "/v1/threads/t-main/messages?order=asc&limit=10",
        &h_a,
        None,
    )
    .await;
    assert_eq!(st, 200, "list messages failed: {list_asc}");
    let msgs = list_asc["messages"].as_array().unwrap();
    assert_eq!(msgs.len(), 4);
    assert_eq!(msgs[0]["messageId"], "m-u1");
    assert_eq!(msgs[1]["messageId"], "m-a1");
    assert_eq!(msgs[2]["messageId"], "m-u2");
    assert_eq!(msgs[3]["messageId"], "m-a2");

    let (st, before_res) = send_req(
        &uclaw.path,
        "GET",
        "/v1/threads/t-main/messages?beforeMessageId=m-u2&limit=10&order=asc",
        &h_a,
        None,
    )
    .await;
    assert_eq!(st, 200);
    let before_msgs = before_res["messages"].as_array().unwrap();
    assert_eq!(before_msgs.len(), 2);
    assert_eq!(before_msgs[0]["messageId"], "m-u1");
    assert_eq!(before_msgs[1]["messageId"], "m-a1");

    let (st, _) = send_req(
        &uclaw.path,
        "GET",
        "/v1/threads/t-main/messages",
        &h_a_unver,
        None,
    )
    .await;
    assert_eq!(st, 403);

    let (st, _) = send_req(
        &uclaw.path,
        "POST",
        "/v1/messages",
        &h_a_unver,
        Some(json!({
            "thread_id": "t-unver-msg",
            "message": {"turn_id": "tu1", "message_id": "mu1", "role": "user", "content": "非主写者不允许"}
        })),
    )
    .await;
    assert_eq!(st, 403);

    let (st, _) = send_req(
        &ha.path,
        "POST",
        "/v1/messages",
        &h_a_unver,
        Some(json!({
            "thread_id": "t-main",
            "message": {"turn_id": "tu1", "message_id": "mu1", "role": "user", "content": "跨档位拒绝"}
        })),
    )
    .await;
    assert_eq!(st, 403);

    for (hdr, tid, uid, aid) in [
        (&h_a_unver, "t-unver-chat", "uv-u1", "uv-a1"),
        (&h_dev, "t-dev-chat", "dv-u1", "dv-a1"),
    ] {
        let (st, u_res) = send_req(
            &ha.path,
            "POST",
            "/v1/messages",
            hdr,
            Some(json!({
                "thread_id": tid,
                "message": {"turn_id": "t1", "message_id": uid, "role": "user", "content": "你好"}
            })),
        )
        .await;
        assert_eq!(st, 200, "non-verified user write failed: {u_res}");
        let (st, a_res) = send_req(
            &ha.path,
            "POST",
            "/v1/messages",
            hdr,
            Some(json!({
                "thread_id": tid,
                "message": {"turn_id": "t1", "message_id": aid, "role": "assistant", "content": "你好！"}
            })),
        )
        .await;
        assert_eq!(st, 200, "non-verified assistant write failed: {a_res}");
        assert_eq!(a_res["completed"], true);

        let (st, list) = send_req(
            &ha.path,
            "GET",
            &format!("/v1/threads/{tid}/messages"),
            hdr,
            None,
        )
        .await;
        assert_eq!(st, 200);
        assert_eq!(list["messages"].as_array().unwrap().len(), 2);
    }

    {
        let c = Connection::open(&db_path).unwrap();
        let non_ver_cog: i64 = c
            .query_row(
                "SELECT count(*) FROM private_messages WHERE thread_id IN ('t-unver-chat','t-dev-chat')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(non_ver_cog, 0, "non-verified tiers must not pollute cognitive tables");
    }

    let (st, _) = send_req(
        &ha.path,
        "PUT",
        "/v1/memory/public",
        &h_a,
        Some(json!({
            "category": "device_aliases",
            "memory_key": "kids_room",
            "value": {"alias": "宝宝房", "map": "儿童房"}
        })),
    )
    .await;
    assert_eq!(st, 200);

    let (st, _) = send_req(
        &uclaw.path,
        "PUT",
        "/v1/memory/private",
        &h_a,
        Some(json!({
            "text": "长期私有记忆应在删线程后保留"
        })),
    )
    .await;
    assert_eq!(st, 200);

    let (st, del) = send_req(&ha.path, "DELETE", "/v1/threads/t-main", &h_a, None).await;
    assert_eq!(st, 200);
    assert_eq!(del["deleted"], true);

    {
        let c = Connection::open(&db_path).unwrap();
        let cog_left: i64 = c
            .query_row(
                "SELECT count(*) FROM private_messages WHERE thread_id='t-main'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(cog_left, 0);
        let pub_mem_left: i64 = c
            .query_row(
                "SELECT count(*) FROM shared_memories WHERE deleted_at_ms IS NULL",
                params![],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(pub_mem_left, 1);
        let priv_mem_left: i64 = c
            .query_row("SELECT count(*) FROM private_memories", params![], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(priv_mem_left, 1);
    }

    ha.stop().await;
    uclaw.stop().await;
}
