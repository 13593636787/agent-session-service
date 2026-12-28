use agent_session_service::{
    api::ApiState,
    config::AgentSocket,
    contract::*,
    error::Result,
    model::Model,
    recall::{Recall, RecallConfig},
    server::{self, SocketGuard},
    store::{threads::ListThreadsInput, Store},
};
use async_trait::async_trait;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tempfile::TempDir;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
    sync::Notify,
    task::JoinHandle,
};
use tokio_util::sync::CancellationToken;

struct NoopModel;

#[async_trait]
impl Model for NoopModel {
    async fn complete(&self, _task: &str, _input: Value, _budget: Duration) -> Result<Value> {
        Ok(json!({}))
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
        let uid = std::fs::metadata(&path).unwrap().uid();
        let state = ApiState {
            store: store.clone(),
            recall: Arc::new(
                Recall::new(store, Arc::new(NoopModel), RecallConfig::default()).unwrap(),
            ),
            caller: AgentSocket {
                agent_id: agent.into(),
                socket_path: path.clone(),
                allowed_uids: vec![uid],
                public_writer,
                admin,
            },
            wake: Arc::new(Notify::new()),
            request_timeout: Duration::from_secs(5),
            model_socket: dir.join("unused-model.sock"),
        };
        let cancel = CancellationToken::new();
        let task = tokio::spawn(server::serve(listener, state, 64, cancel.clone()));
        Self {
            path,
            cancel,
            task,
            _guard: guard,
        }
    }

    async fn stop(self) {
        self.cancel.cancel();
        let _ = self.task.await;
    }
}

async fn send_json(
    socket: &Path,
    method: &str,
    uri: &str,
    headers: &[(&str, &str)],
    body: Option<Value>,
) -> (u16, Value) {
    let mut stream = UnixStream::connect(socket).await.unwrap();
    let payload = body.map(|b| b.to_string()).unwrap_or_default();
    let mut req = format!("{method} {uri} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n");
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    if !payload.is_empty() {
        req.push_str("Content-Type: application/json\r\n");
        req.push_str(&format!("Content-Length: {}\r\n", payload.len()));
    }
    req.push_str("\r\n");
    req.push_str(&payload);
    stream.write_all(req.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.unwrap();
    let text = String::from_utf8_lossy(&raw);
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
    let is_chunked = head
        .lines()
        .any(|l| l.to_ascii_lowercase().contains("transfer-encoding: chunked"));
    let body_str = if is_chunked {
        let mut out = String::new();
        let mut cur = rest;
        while let Some((sz_line, tail)) = cur.split_once("\r\n") {
            let sz = usize::from_str_radix(sz_line.trim(), 16).unwrap_or(0);
            if sz == 0 {
                break;
            }
            out.push_str(&tail[..sz]);
            cur = &tail[sz + 2..];
        }
        out
    } else {
        rest.to_owned()
    };
    let val = if body_str.trim().is_empty() {
        json!(null)
    } else {
        serde_json::from_str(&body_str).unwrap_or_else(|_| json!(body_str))
    };
    (status, val)
}

fn verified_headers() -> Vec<(&'static str, &'static str)> {
    vec![
        ("x-subject-kind", "user"),
        ("x-speaker-verification", "verified"),
        ("x-openid", "openid-sec4"),
        ("x-home-id", "home-sec4"),
    ]
}

fn device_public_headers() -> Vec<(&'static str, &'static str)> {
    vec![
        ("x-subject-kind", "device_public"),
        ("x-speaker-verification", "public_unverified"),
        ("x-device-principal", "dev:home-sec4:spk-living"),
        ("x-home-id", "home-sec4"),
    ]
}

#[tokio::test]
async fn public_refs_handoff_ttl_filtering_and_security_guards() {
    let dir = TempDir::new().unwrap();
    let store = Store::open(":memory:").await.unwrap();
    let master = Running::start(dir.path(), store.clone(), DEFAULT_PUBLIC_AGENT, false, true).await;
    let uclaw = Running::start(dir.path(), store.clone(), "uclaw", false, false).await;
    let hdr = verified_headers();
    let now = now_ms();

    let (st, _) = send_json(
        &master.path,
        "POST",
        "/v1/messages",
        &hdr,
        Some(json!({
            "thread_id": "th-refs",
            "manage_memory": false,
            "message": {
                "message_id": "u1",
                "turn_id": "t1",
                "ordinal": 0,
                "role": "user",
                "content": "找一下那部男主在雨中告白的电影",
                "lang": "zh-Hans"
            }
        })),
    )
    .await;
    assert_eq!(st, 200);

    let (st_raw_path, _) = send_json(
        &master.path,
        "POST",
        "/v1/messages",
        &hdr,
        Some(json!({
            "thread_id": "th-refs",
            "manage_memory": false,
            "public_refs": [{
                "ref_id": "bad_1",
                "kind": "nas_video",
                "file_path": "/mnt/volume1/private/movie.mkv"
            }],
            "message": {
                "message_id": "a1-bad",
                "turn_id": "t1",
                "ordinal": 1,
                "role": "assistant",
                "content": "找到了",
                "lang": "zh-Hans"
            }
        })),
    )
    .await;
    assert_eq!(st_raw_path, 400);

    let (st_uclaw_forbid, _) = send_json(
        &uclaw.path,
        "POST",
        "/v1/messages",
        &hdr,
        Some(json!({
            "thread_id": "th-refs",
            "manage_memory": false,
            "public_refs": [{"ref_id": "r_forbid", "kind": "nas_video"}],
            "message": {
                "message_id": "uc-u1",
                "turn_id": "t-uc",
                "ordinal": 0,
                "role": "user",
                "content": "试图越权写句柄",
                "lang": "zh-Hans"
            }
        })),
    )
    .await;
    assert_eq!(st_uclaw_forbid, 403);

    let active_exp = now + 30 * 60 * 1000;
    let expired_exp = now - 60 * 1000;
    let (st_ok, _) = send_json(
        &master.path,
        "POST",
        "/v1/messages",
        &hdr,
        Some(json!({
            "thread_id": "th-refs",
            "manage_memory": false,
            "public_refs": [
                {
                    "ref_id": "media_ref_8821",
                    "kind": "nas_video",
                    "title": "爱乐之城 (4K)",
                    "scope": "home_public",
                    "expires_at_ms": active_exp
                },
                {
                    "ref_id": "stale_ref_0001",
                    "kind": "cam_clip",
                    "scope": "home_public",
                    "expires_at_ms": expired_exp
                }
            ],
            "message": {
                "message_id": "a1",
                "turn_id": "t1",
                "ordinal": 1,
                "role": "assistant",
                "content": "为您找到 NAS 中的《爱乐之城》（4K版）。",
                "lang": "zh-Hans"
            }
        })),
    )
    .await;
    assert_eq!(st_ok, 200);

    let (st_conflict, _) = send_json(
        &master.path,
        "POST",
        "/v1/messages",
        &hdr,
        Some(json!({
            "thread_id": "th-refs",
            "manage_memory": false,
            "public_refs": [{"ref_id": "different_ref", "kind": "nas_video"}],
            "message": {
                "message_id": "a1",
                "turn_id": "t1",
                "ordinal": 1,
                "role": "assistant",
                "content": "为您找到 NAS 中的《爱乐之城》（4K版）。",
                "lang": "zh-Hans"
            }
        })),
    )
    .await;
    assert_eq!(st_conflict, 409);

    let (st_ctx, ctx_body) = send_json(
        &master.path,
        "POST",
        "/v1/context/public",
        &hdr,
        Some(json!({"thread_id": "th-refs"})),
    )
    .await;
    assert_eq!(st_ctx, 200);
    let ctx_refs = ctx_body["public_refs"].as_array().unwrap();
    assert_eq!(ctx_refs.len(), 1);
    assert_eq!(ctx_refs[0]["ref_id"], "media_ref_8821");

    let (st_fused, fused_body) = send_json(
        &master.path,
        "POST",
        "/v1/recall/fused",
        &hdr,
        Some(json!({"thread_id": "th-refs", "query": "播放这部电影"})),
    )
    .await;
    assert_eq!(st_fused, 200);
    let fused_refs = fused_body["public_refs"].as_array().unwrap();
    assert_eq!(fused_refs.len(), 1);
    assert_eq!(fused_refs[0]["ref_id"], "media_ref_8821");

    let (st_msgs, msgs_body) = send_json(
        &master.path,
        "GET",
        "/v1/threads/th-refs/messages",
        &hdr,
        None,
    )
    .await;
    assert_eq!(st_msgs, 200);
    let asst_msg = msgs_body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["messageId"] == "a1")
        .unwrap();
    let msg_refs = asst_msg["publicRefs"].as_array().unwrap();
    assert_eq!(msg_refs.len(), 1);
    assert_eq!(msg_refs[0]["ref_id"], "media_ref_8821");

    let dev_hdr = device_public_headers();
    let (st_dev_u, _) = send_json(
        &master.path,
        "POST",
        "/v1/messages",
        &dev_hdr,
        Some(json!({
            "thread_id": "th-spk",
            "message": {
                "message_id": "du1",
                "turn_id": "dt1",
                "ordinal": 0,
                "role": "user",
                "content": "查一下客厅监控",
                "lang": "zh-Hans"
            }
        })),
    )
    .await;
    assert_eq!(st_dev_u, 200);

    let (st_dev_priv_scope, _) = send_json(
        &master.path,
        "POST",
        "/v1/messages",
        &dev_hdr,
        Some(json!({
            "thread_id": "th-spk",
            "public_refs": [{"ref_id": "p_1", "kind": "doc", "scope": "user_private"}],
            "message": {
                "message_id": "da1-bad",
                "turn_id": "dt1",
                "ordinal": 1,
                "role": "assistant",
                "content": "禁止",
                "lang": "zh-Hans"
            }
        })),
    )
    .await;
    assert_eq!(st_dev_priv_scope, 403);

    master.stop().await;
    uclaw.stop().await;
}

#[tokio::test]
async fn thread_deletion_tombstones_support_cursor_reconcile_cleanup_and_purge() {
    let dir = TempDir::new().unwrap();
    let store = Store::open(":memory:").await.unwrap();
    let master = Running::start(dir.path(), store.clone(), DEFAULT_PUBLIC_AGENT, false, true).await;
    let hdr = verified_headers();

    for tid in ["th-del-1", "th-del-2"] {
        let (st, _) = send_json(
            &master.path,
            "PUT",
            "/v1/threads",
            &hdr,
            Some(json!({"threadId": tid, "title": tid})),
        )
        .await;
        assert_eq!(st, 200);
    }

    let (st_plain, plain_list) = send_json(&master.path, "GET", "/v1/threads", &hdr, None).await;
    assert_eq!(st_plain, 200);
    assert!(plain_list.get("deletedThreads").is_none());
    assert!(plain_list.get("latestDeletionSeq").is_none());

    let (st_d1, d1) = send_json(&master.path, "DELETE", "/v1/threads/th-del-1", &hdr, None).await;
    assert_eq!(st_d1, 200);
    assert_eq!(d1["deleted"], true);
    let seq1 = d1["deletion_seq"].as_i64().unwrap();
    assert!(seq1 > 0);

    let (st_d2, d2) = send_json(&master.path, "DELETE", "/v1/threads/th-del-2", &hdr, None).await;
    assert_eq!(st_d2, 200);
    let seq2 = d2["deletion_seq"].as_i64().unwrap();
    assert!(seq2 > seq1);

    let (st_d_miss, d_miss) = send_json(
        &master.path,
        "DELETE",
        "/v1/threads/th-nonexistent",
        &hdr,
        None,
    )
    .await;
    assert_eq!(st_d_miss, 200);
    assert_eq!(d_miss["deleted"], false);
    assert!(d_miss.get("deletion_seq").is_none());

    let (st_rec1, rec1) = send_json(
        &master.path,
        "GET",
        "/v1/threads?deletedSinceSeq=0",
        &hdr,
        None,
    )
    .await;
    assert_eq!(st_rec1, 200);
    let dels1 = rec1["deletedThreads"].as_array().unwrap();
    assert_eq!(dels1.len(), 2);
    assert_eq!(dels1[0]["threadId"], "th-del-1");
    assert_eq!(dels1[0]["deletionSeq"], seq1);
    assert_eq!(dels1[0]["reason"], "thread_deleted");
    assert_eq!(dels1[1]["threadId"], "th-del-2");
    assert_eq!(dels1[1]["deletionSeq"], seq2);
    assert_eq!(rec1["latestDeletionSeq"], seq2);
    assert_eq!(rec1["hasMoreDeletions"], false);

    let (st_rec2, rec2) = send_json(
        &master.path,
        "GET",
        &format!("/v1/threads?deleted_since_seq={seq1}"),
        &hdr,
        None,
    )
    .await;
    assert_eq!(st_rec2, 200);
    let dels2 = rec2["deletedThreads"].as_array().unwrap();
    assert_eq!(dels2.len(), 1);
    assert_eq!(dels2[0]["threadId"], "th-del-2");

    let future_now = now_ms() + SHARED_TOMBSTONE_RETENTION_MS + 60_000;
    let report = store.cleanup_expired_records_at(future_now).await.unwrap();
    assert_eq!(report.expired_tombstones, 2);

    let p = CallerPrincipal {
        owner_id: format!("usr:{:x}", Sha256::digest(b"openid-sec4")),
        home_id: "home-sec4".into(),
        agent_id: DEFAULT_PUBLIC_AGENT.into(),
        subject_kind: SubjectKind::User,
        security_tier: SecurityTier::Verified,
    };
    let after_clean = store
        .list_public_threads(
            p,
            ListThreadsInput {
                deleted_since_seq: Some(0),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(after_clean.deleted_threads.unwrap().is_empty());

    master.stop().await;
}
