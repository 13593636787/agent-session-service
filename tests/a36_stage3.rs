use agent_session_service::{
    api::ApiState,
    config::AgentSocket,
    contract::{
        now_ms, HOME_SHARED_OWNER, MAX_EPHEMERAL_TTL_MS, SHARED_TOMBSTONE_RETENTION_MS,
        SUPERSEDED_ENTRY_RETENTION_MS,
    },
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
        panic!("stage3 test must not call model")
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
async fn private_entries_thread_and_ephemeral_isolation_caps_ttl_and_cleanup() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("stage3_entries.sqlite");
    let store = Store::open_with_public_agent(&db_path, "ha_agent")
        .await
        .unwrap();
    let ha = Running::start(dir.path(), store.clone(), "ha_agent", false, true).await;
    let uclaw = Running::start(dir.path(), store.clone(), "uclaw", false, false).await;
    let h_a = hdr_verified("alice", "h1");
    let h_a_unver = hdr_unverified("alice", "h1");
    let h_b = hdr_verified("bob", "h1");

    let (st, _) = send_req(
        &ha.path,
        "PUT",
        "/v1/threads",
        &h_a,
        Some(json!({"threadId": "t-e1"})),
    )
    .await;
    assert_eq!(st, 200);

    let (st, _) = send_req(
        &ha.path,
        "POST",
        "/v1/private-entries",
        &h_a,
        Some(json!({
            "threadId": "t-e1",
            "parentTurnId": "turn-1",
            "entryKind": "tool_trajectory",
            "payload": {"step": 1},
            "idempotencyKey": "k-bad-exp",
            "ttlMs": 60000
        })),
    )
    .await;
    assert_eq!(st, 400);

    let (st, _) = send_req(
        &ha.path,
        "POST",
        "/v1/private-entries",
        &h_a,
        Some(json!({
            "threadId": "t-e1",
            "ephemeralSessionId": "s1",
            "parentTurnId": "turn-1",
            "entryKind": "tool_trajectory",
            "payload": {},
            "idempotencyKey": "k-both"
        })),
    )
    .await;
    assert_eq!(st, 400);

    let (st, _) = send_req(
        &ha.path,
        "POST",
        "/v1/private-entries",
        &h_a_unver,
        Some(json!({
            "threadId": "t-e1",
            "parentTurnId": "turn-1",
            "entryKind": "tool_trajectory",
            "payload": {},
            "idempotencyKey": "k-unver"
        })),
    )
    .await;
    assert_eq!(st, 403);

    let (st, _) = send_req(
        &uclaw.path,
        "POST",
        "/v1/private-entries",
        &h_a,
        Some(json!({
            "threadId": "t-e1",
            "agentId": "ha_agent",
            "parentTurnId": "turn-1",
            "entryKind": "tool_trajectory",
            "payload": {},
            "idempotencyKey": "k-spoof"
        })),
    )
    .await;
    assert_eq!(st, 403);

    let (st, e1) = send_req(
        &uclaw.path,
        "POST",
        "/v1/private-entries",
        &h_a,
        Some(json!({
            "threadId": "t-e1",
            "parentTurnId": "turn-1",
            "entryKind": "expert_state",
            "payload": {"files": ["a.pdf"], "n": 1},
            "idempotencyKey": "k-1"
        })),
    )
    .await;
    assert_eq!(st, 200, "write private entry failed: {e1}");
    assert_eq!(e1["duplicate"], false);

    let (st, e1_dup) = send_req(
        &uclaw.path,
        "POST",
        "/v1/private-entries",
        &h_a,
        Some(json!({
            "threadId": "t-e1",
            "parentTurnId": "turn-1",
            "entryKind": "expert_state",
            "payload": {"n": 1, "files": ["a.pdf"]},
            "idempotencyKey": "k-1"
        })),
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(e1_dup["duplicate"], true);

    let (st, _) = send_req(
        &uclaw.path,
        "POST",
        "/v1/private-entries",
        &h_a,
        Some(json!({
            "threadId": "t-e1",
            "parentTurnId": "turn-1",
            "entryKind": "expert_state",
            "payload": {"files": ["b.pdf"]},
            "idempotencyKey": "k-1"
        })),
    )
    .await;
    assert_eq!(st, 409);

    let (st, _) = send_req(
        &ha.path,
        "POST",
        "/v1/private-entries",
        &h_a,
        Some(json!({
            "threadId": "t-e1",
            "parentTurnId": "turn-1",
            "entryKind": "tool_trajectory",
            "payload": {"ha": true},
            "idempotencyKey": "k-1"
        })),
    )
    .await;
    assert_eq!(st, 200);

    let (st, _) = send_req(
        &uclaw.path,
        "POST",
        "/v1/private-entries:clear",
        &h_a,
        Some(json!({"threadId": "t-e1"})),
    )
    .await;
    assert_eq!(st, 404);

    let (st, cleared) = send_req(
        &uclaw.path,
        "POST",
        "/v1/private-entries",
        &h_a,
        Some(json!({"clear": true, "threadId": "t-e1"})),
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(cleared["deletedCount"], 1);

    let (st, ha_entries) = send_req(
        &ha.path,
        "GET",
        "/v1/private-entries?threadId=t-e1",
        &h_a,
        None,
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(ha_entries["entries"].as_array().unwrap().len(), 1);
    assert_eq!(ha_entries["entries"][0]["agentId"], "ha_agent");

    let (st, _) = send_req(
        &uclaw.path,
        "POST",
        "/v1/private-entries",
        &h_a,
        Some(json!({
            "ephemeralSessionId": "eph-bad",
            "parentTurnId": "et-1",
            "entryKind": "tool_trajectory",
            "payload": {},
            "idempotencyKey": "ek-1",
            "ttlMs": MAX_EPHEMERAL_TTL_MS + 1
        })),
    )
    .await;
    assert_eq!(st, 400);

    for i in 0..35_u32 {
        let (st, _) = send_req(
            &uclaw.path,
            "POST",
            "/v1/private-entries",
            &h_a,
            Some(json!({
                "ephemeralSessionId": "eph-shared",
                "parentTurnId": "et-1",
                "entryKind": "tool_trajectory",
                "payload": {"idx": i},
                "idempotencyKey": format!("ek-{i}"),
                "ttlMs": 600_000
            })),
        )
        .await;
        assert_eq!(st, 200);
    }

    let (st, _) = send_req(
        &uclaw.path,
        "POST",
        "/v1/private-entries",
        &h_b,
        Some(json!({
            "ephemeralSessionId": "eph-shared",
            "parentTurnId": "et-1",
            "entryKind": "tool_trajectory",
            "payload": {"owner": "bob"},
            "idempotencyKey": "ek-0",
            "ttlMs": 600_000
        })),
    )
    .await;
    assert_eq!(st, 200);

    let (st, a_eph) = send_req(
        &uclaw.path,
        "GET",
        "/v1/private-entries?ephemeralSessionId=eph-shared&limit=50",
        &h_a,
        None,
    )
    .await;
    assert_eq!(st, 200);
    let a_entries = a_eph["entries"].as_array().unwrap();
    assert_eq!(a_entries.len(), 32);
    assert_eq!(a_entries[0]["payload"]["idx"], 3);
    assert_eq!(a_entries[31]["payload"]["idx"], 34);

    let (st, b_eph) = send_req(
        &uclaw.path,
        "GET",
        "/v1/private-entries?ephemeralSessionId=eph-shared&limit=50",
        &h_b,
        None,
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(b_eph["entries"].as_array().unwrap().len(), 1);
    assert_eq!(b_eph["entries"][0]["payload"]["owner"], "bob");

    for sidx in 0..63_u32 {
        let (st, _) = send_req(
            &ha.path,
            "POST",
            "/v1/private-entries",
            &h_b,
            Some(json!({
                "ephemeralSessionId": format!("sess-{sidx}"),
                "parentTurnId": "t1",
                "entryKind": "k",
                "payload": {},
                "idempotencyKey": "ik",
                "ttlMs": 600_000
            })),
        )
        .await;
        assert_eq!(st, 200);
    }
    let (st, _) = send_req(
        &ha.path,
        "POST",
        "/v1/private-entries",
        &h_b,
        Some(json!({
            "ephemeralSessionId": "sess-overflow",
            "parentTurnId": "t1",
            "entryKind": "k",
            "payload": {},
            "idempotencyKey": "ik",
            "ttlMs": 600_000
        })),
    )
    .await;
    assert_eq!(st, 429);

    let base_now = now_ms();
    {
        let c = Connection::open(&db_path).unwrap();
        let owner_id: String = c
            .query_row(
                "SELECT owner_id FROM public_threads WHERE thread_id='t-e1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        c.execute(
            "INSERT INTO agent_private_entries(owner_id,home_id,security_tier,scope_key,thread_id,agent_id,parent_turn_id,entry_kind,payload_json,superseded_by_turn_id,superseded_at_ms,expires_at_ms,idempotency_key,created_at_ms)
             VALUES(?1,'h1','verified','thread:t-e1','t-e1','ha_agent','old-turn','k','{}','new-turn',?2,NULL,'sup-old',100),
                   (?1,'h1','verified','thread:t-e1','t-e1','ha_agent','recent-turn','k','{}','new-turn',?3,NULL,'sup-recent',100)",
            params![
                owner_id,
                base_now - SUPERSEDED_ENTRY_RETENTION_MS - 1000,
                base_now - 1000
            ],
        )
        .unwrap();
        c.execute(
            "INSERT INTO shared_category_state(owner_id,home_id,category,revision,updated_at_ms) VALUES(?1,'h1','device_aliases',5,1000)",
            params![HOME_SHARED_OWNER],
        )
        .unwrap();
        c.execute(
            "INSERT INTO shared_memories(owner_id,home_id,id,category,value_json,create_time,revision,updated_at_ms,scope_type,memory_key,memory_uid,source_agent_id,source_turn_id,deleted_at_ms)
             VALUES(?1,'h1','c0','device_aliases','{\"alias\":\"旧\",\"map\":\"旧\"}','2026-01-01',1,100,'home','','shm_old','ha_agent',NULL,?2),
                   (?1,'h1','c1','device_aliases','{\"alias\":\"近\",\"map\":\"近\"}','2026-01-01',2,200,'home','','shm_recent','ha_agent',NULL,?3)",
            params![
                HOME_SHARED_OWNER,
                base_now - SHARED_TOMBSTONE_RETENTION_MS - 1000,
                base_now - 1000
            ],
        )
        .unwrap();
    }

    let report = store
        .cleanup_expired_records_at(base_now + 700_000)
        .await
        .unwrap();
    assert!(report.expired_entries >= 32 + 1 + 63);
    assert_eq!(report.superseded_entries, 1);
    assert_eq!(report.expired_tombstones, 1);

    {
        let c = Connection::open(&db_path).unwrap();
        let cat_rev: i64 = c
            .query_row(
                "SELECT revision FROM shared_category_state WHERE owner_id=?1 AND home_id='h1' AND category='device_aliases'",
                params![HOME_SHARED_OWNER],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(cat_rev, 5);
        let recent_tomb: i64 = c
            .query_row(
                "SELECT count(*) FROM shared_memories WHERE memory_uid='shm_recent'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(recent_tomb, 1);
    }

    ha.stop().await;
    uclaw.stop().await;
}

#[tokio::test]
async fn private_entries_list_filtering_tier_isolation_removed_turn_context_and_explain_plan() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("stage3_view.sqlite");
    let store = Store::open_with_public_agent(&db_path, "ha_agent")
        .await
        .unwrap();
    let ha = Running::start(dir.path(), store.clone(), "ha_agent", false, true).await;
    let uclaw = Running::start(dir.path(), store.clone(), "uclaw", false, false).await;
    let h_a = hdr_verified("alice", "h1");
    let h_a_unver = hdr_unverified("alice", "h1");
    let h_dev = hdr_device("dev:h1:sn01");

    let (st, _) = send_req(
        &uclaw.path,
        "POST",
        "/v1/views/turn-context",
        &h_a,
        Some(json!({"threadId": "t-view"})),
    )
    .await;
    assert_eq!(st, 404);

    let (st, _) = send_req(
        &ha.path,
        "PUT",
        "/v1/threads",
        &h_a,
        Some(json!({"threadId": "t-view"})),
    )
    .await;
    assert_eq!(st, 200);

    let (st, _) = send_req(
        &uclaw.path,
        "POST",
        "/v1/private-entries",
        &h_a,
        Some(json!({
            "threadId": "t-view",
            "parentTurnId": "t1",
            "entryKind": "tool_trajectory",
            "payload": {"tool": "scan_photos"},
            "idempotencyKey": "k-tool"
        })),
    )
    .await;
    assert_eq!(st, 200);

    let (st, _) = send_req(
        &uclaw.path,
        "POST",
        "/v1/private-entries",
        &h_a,
        Some(json!({
            "threadId": "t-view",
            "parentTurnId": "t1",
            "entryKind": "expert_state",
            "payload": {"expert": "photo"},
            "idempotencyKey": "k-exp"
        })),
    )
    .await;
    assert_eq!(st, 200);

    let (st, filtered) = send_req(
        &uclaw.path,
        "GET",
        "/v1/private-entries?threadId=t-view&entryKinds=tool_trajectory",
        &h_a,
        None,
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(filtered["entries"].as_array().unwrap().len(), 1);
    assert_eq!(filtered["entries"][0]["entryKind"], "tool_trajectory");

    let (st, _) = send_req(
        &uclaw.path,
        "GET",
        "/v1/private-entries?threadId=t-view",
        &h_a_unver,
        None,
    )
    .await;
    assert_eq!(st, 403);

    let (st, dev_empty) = send_req(
        &uclaw.path,
        "GET",
        "/v1/private-entries?ephemeralSessionId=dev-s1",
        &h_dev,
        None,
    )
    .await;
    assert_eq!(st, 200);
    assert!(dev_empty["entries"].as_array().unwrap().is_empty());

    let (st, missing) = send_req(
        &uclaw.path,
        "GET",
        "/v1/private-entries?threadId=t-deleted",
        &h_a,
        None,
    )
    .await;
    assert_eq!(st, 200);
    assert!(missing["entries"].as_array().unwrap().is_empty());

    {
        let c = Connection::open(&db_path).unwrap();
        let explain = |sql: &str| -> String {
            let mut stmt = c.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
            stmt.query_map([], |r| r.get::<_, String>(3))
                .unwrap()
                .map(|r| r.unwrap())
                .collect::<Vec<_>>()
                .join(" | ")
        };
        let p_threads = explain(
            "SELECT thread_id FROM public_threads WHERE owner_id='a' AND home_id='h1' AND security_tier='verified' ORDER BY last_activated_at_ms DESC, thread_id DESC LIMIT 20",
        );
        assert!(p_threads.contains("idx_public_threads_owner_tier_active"), "{p_threads}");
        let p_msgs = explain(
            "SELECT message_id FROM public_thread_messages WHERE owner_id='a' AND home_id='h1' AND thread_id='t' ORDER BY created_at_ms DESC, ordinal DESC, message_id DESC LIMIT 12",
        );
        assert!(p_msgs.contains("idx_public_thread_messages_order"), "{p_msgs}");
        let p_entries = explain(
            "SELECT entry_seq FROM agent_private_entries WHERE owner_id='a' AND home_id='h1' AND security_tier='verified' AND agent_id='uclaw' AND scope_key='thread:t' AND superseded_by_turn_id IS NULL ORDER BY entry_seq DESC LIMIT 10",
        );
        assert!(p_entries.contains("idx_agent_private_active_lookup"), "{p_entries}");
        let p_exp = explain(
            "SELECT entry_seq FROM agent_private_entries WHERE expires_at_ms IS NOT NULL AND expires_at_ms <= 1000 ORDER BY expires_at_ms ASC LIMIT 500",
        );
        assert!(p_exp.contains("idx_agent_private_expires"), "{p_exp}");
        let p_sup = explain(
            "SELECT entry_seq FROM agent_private_entries WHERE superseded_by_turn_id IS NOT NULL AND superseded_at_ms <= 1000 ORDER BY superseded_at_ms ASC LIMIT 500",
        );
        assert!(p_sup.contains("idx_agent_private_superseded"), "{p_sup}");
        let p_tomb = explain(
            "SELECT rowid FROM shared_memories WHERE deleted_at_ms IS NOT NULL AND deleted_at_ms <= 1000 ORDER BY deleted_at_ms ASC LIMIT 500",
        );
        assert!(p_tomb.contains("idx_shared_memories_deleted"), "{p_tomb}");
        let p_priv_ns = explain(
            "SELECT memory_key FROM private_memories WHERE owner_id='a' AND home_id='h1' AND agent_id='uclaw' AND namespace='default' ORDER BY updated_at_ms DESC LIMIT 50",
        );
        assert!(p_priv_ns.contains("idx_private_memories_ns"), "{p_priv_ns}");
    }

    ha.stop().await;
    uclaw.stop().await;
}

#[tokio::test]
async fn fused_recall_view_returns_four_sources_model_free_with_tier_and_agent_isolation() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("stage3_fused.sqlite");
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
        "/v1/memory/public",
        &h_a,
        Some(json!({
            "category": "device_aliases",
            "memory_key": "alias:宝宝房",
            "value": {"alias": "宝宝房", "map": "儿童房"}
        })),
    )
    .await;
    assert_eq!(st, 200);
    let (st, _) = send_req(
        &ha.path,
        "PUT",
        "/v1/memory/public",
        &h_a,
        Some(json!({
            "category": "reply_preferences",
            "memory_key": "reply:concise",
            "value": {"text": "回复尽量简洁"}
        })),
    )
    .await;
    assert_eq!(st, 200);
    let (st, _) = send_req(
        &ha.path,
        "PUT",
        "/v1/memory/private",
        &h_a,
        Some(json!({
            "id": "pm_daikin_sleep",
            "text": "大金中央空调夜间睡眠模式设定26度低风静音。",
            "recall_triggers": ["空调温度", "睡眠制冷"]
        })),
    )
    .await;
    assert_eq!(st, 200);

    for (tid, u, a) in [
        (
            "t_hist_daikin",
            "大金中央空调维修电话400-820-1081，整机保修期6年。",
            "已记下大金中央空调保修6年及售后电话。",
        ),
        (
            "t_recent_lead",
            "刚才聊到宝宝房大金中央空调最近制冷偏慢。",
            "需要我帮您查一下吗？",
        ),
    ] {
        let (st, _) = send_req(
            &ha.path,
            "POST",
            "/v1/messages",
            &h_a,
            Some(json!({
                "thread_id": "thr-fused",
                "lang": "zh-Hans",
                "manage_memory": false,
                "messages": [{"message_id": format!("{tid}-0"), "turn_id": tid, "role": "user", "content": u, "lang": "zh-Hans"}]
            })),
        )
        .await;
        assert_eq!(st, 200);
        let (st, _) = send_req(
            &ha.path,
            "POST",
            "/v1/messages",
            &h_a,
            Some(json!({
                "thread_id": "thr-fused",
                "lang": "zh-Hans",
                "manage_memory": false,
                "messages": [{"message_id": format!("{tid}-1"), "turn_id": tid, "role": "assistant", "content": a, "lang": "zh-Hans"}]
            })),
        )
        .await;
        assert_eq!(st, 200);
    }

    let query_body = json!({
        "thread_id": "thr-fused",
        "query": "宝宝房那个保修期和夜间睡眠设定是多少？",
        "lang": "zh-Hans",
        "recent_turn_count": 2,
        "max_turns": 3,
        "max_bytes": 4096
    });

    let (st_unver, _) = send_req(&ha.path, "POST", "/v1/recall/fused", &h_a_unver, Some(query_body.clone())).await;
    assert_eq!(st_unver, 403);
    let (st_dev, _) = send_req(&ha.path, "POST", "/v1/recall/fused", &h_dev, Some(query_body.clone())).await;
    assert_eq!(st_dev, 403);

    let (st_ok, fused) = send_req(&ha.path, "POST", "/v1/recall/fused", &h_a, Some(query_body.clone())).await;
    assert_eq!(st_ok, 200, "{fused}");
    assert_eq!(fused["model_free"], true, "{fused}");
    assert_eq!(fused["degraded"], false, "{fused}");
    assert_eq!(fused["lang"], "zh-Hans", "{fused}");
    assert_eq!(fused["recent_turns"].as_array().unwrap().len(), 2, "{fused}");
    assert!(
        fused["public_memory"]["memories"]["device_aliases"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["alias"] == "宝宝房"),
        "{fused}"
    );
    assert!(
        fused["public_memory"]["memories"]["reply_preferences"]
            .as_array()
            .is_some_and(|a| !a.is_empty()),
        "{fused}"
    );
    assert_eq!(fused["private_memory"]["reason"], "model_bypassed", "{fused}");
    assert!(
        fused["private_memory"]["memories"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["id"] == "pm_daikin_sleep"),
        "{fused}"
    );
    assert_eq!(fused["private_context"]["reason"], "model_bypassed", "{fused}");
    let ctx_ids: Vec<&str> = fused["private_context"]["turns"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["turn_id"].as_str())
        .collect();
    assert!(ctx_ids.contains(&"t_hist_daikin"), "{fused}");
    assert!(!ctx_ids.contains(&"t_recent_lead"), "{fused}");

    let (st_uclaw, fused_uclaw) = send_req(&uclaw.path, "POST", "/v1/recall/fused", &h_a, Some(query_body)).await;
    assert_eq!(st_uclaw, 200, "{fused_uclaw}");
    assert!(
        fused_uclaw["public_memory"]["memories"]["device_aliases"]
            .as_array()
            .is_some_and(|a| !a.is_empty()),
        "{fused_uclaw}"
    );
    assert!(fused_uclaw["private_memory"]["memories"].as_array().unwrap().is_empty(), "{fused_uclaw}");
    assert!(fused_uclaw["private_context"]["turns"].as_array().unwrap().is_empty(), "{fused_uclaw}");

    let (st_bad, _) = send_req(
        &ha.path,
        "POST",
        "/v1/recall/fused",
        &h_a,
        Some(json!({"thread_id": "thr-fused", "query": "保修期", "recent_turn_count": 0})),
    )
    .await;
    assert_eq!(st_bad, 400);

    ha.stop().await;
    uclaw.stop().await;
}
