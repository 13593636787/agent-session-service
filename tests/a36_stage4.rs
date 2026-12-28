use agent_session_service::{
    api::ApiState,
    config::{AgentSocket, CliOverrides, Config},
    contract::{MaintenanceUpdate, Scope},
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
        panic!("stage4 test must not call model")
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
async fn unified_public_memory_crud_acl_six_categories_cas_and_tombstones() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("stage4_public.sqlite");
    let store = Store::open_with_public_agent(&db_path, "master-agent")
        .await
        .unwrap()
        .with_dream_min_interval_ms(0);
    let master = Running::start(dir.path(), store.clone(), "master-agent", false, true).await;
    let ha = Running::start(dir.path(), store.clone(), "ha_agent", false, false).await;
    let uclaw = Running::start(dir.path(), store.clone(), "uclaw", false, false).await;

    let h_a = hdr_verified("alice", "h1");
    let h_b = hdr_verified("bob", "h1");
    let h_a_unver = hdr_unverified("alice", "h1");
    let h_dev = hdr_device("dev:h1:sn01");

    let (st, _) = send_req(&master.path, "GET", "/v1/memories/shared", &h_a, None).await;
    assert_eq!(st, 404);
    let (st, _) = send_req(&uclaw.path, "GET", "/v1/memories/private", &h_a, None).await;
    assert_eq!(st, 404);

    let (st, _) = send_req(
        &master.path,
        "PUT",
        "/v1/memory/public",
        &h_a_unver,
        Some(json!({
            "category": "device_aliases",
            "memory_key": "kids_room",
            "value": {"alias": "宝宝房", "map": "儿童房"},
            "expected_revision": 0
        })),
    )
    .await;
    assert_eq!(st, 403);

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
    assert_eq!(st, 403);

    let (st, _) = send_req(
        &uclaw.path,
        "PUT",
        "/v1/memory/public",
        &h_a,
        Some(json!({
            "category": "reply_preferences",
            "memory_key": "style",
            "value": {"text": "简洁回答"},
            "expected_revision": 0
        })),
    )
    .await;
    assert_eq!(st, 403);

    for bad_cat in ["home.space_alias", "archive.explicit_rule", "profile.address_term", "media.preference"] {
        let (st, body) = send_req(
            &master.path,
            "PUT",
            "/v1/memory/public",
            &h_a,
            Some(json!({
                "category": bad_cat,
                "memory_key": "k1",
                "value": {"text": "legacy"}
            })),
        )
        .await;
        assert_eq!(st, 400, "expected 400 for {bad_cat}, got {body}");
        assert_eq!(body["error"]["code"], "unsupported_public_category");
    }

    let (st, created_home) = send_req(
        &master.path,
        "PUT",
        "/v1/memory/public",
        &h_a,
        Some(json!({
            "category": "device_aliases",
            "scope_type": "home",
            "memory_key": "kids_room",
            "value": {"alias": "宝宝房", "map": "次卧"},
            "expected_revision": 0
        })),
    )
    .await;
    assert_eq!(st, 200, "master upsert device_aliases failed: {created_home}");
    assert_eq!(created_home["memory"]["revision"], 1);
    let home_mem_id = created_home["memory"]["memory_id"].as_str().unwrap().to_owned();

    let (st, created_user) = send_req(
        &master.path,
        "PUT",
        "/v1/memory/public",
        &h_a,
        Some(json!({
            "category": "volume_preference",
            "memory_key": "default",
            "value": {"defaultVolumeCap": "30"},
            "expected_revision": 0
        })),
    )
    .await;
    assert_eq!(st, 200, "master put volume_preference failed: {created_user}");
    let user_mem_id = created_user["memory"]["memory_id"].as_str().unwrap().to_owned();

    let (st, _) = send_req(
        &master.path,
        "PUT",
        "/v1/memory/public",
        &h_a,
        Some(json!({
            "category": "device_aliases",
            "memory_key": "kids_room",
            "value": {"alias": "宝宝房", "map": "主卧"},
            "expected_revision": 0
        })),
    )
    .await;
    assert_eq!(st, 409);

    let (st, updated_home) = send_req(
        &master.path,
        "PUT",
        "/v1/memory/public",
        &h_b,
        Some(json!({
            "category": "device_aliases",
            "memory_key": "kids_room",
            "value": {"alias": "宝宝房", "map": "儿童次卧"},
            "expected_revision": 1
        })),
    )
    .await;
    assert_eq!(st, 200, "bob home CAS update failed: {updated_home}");
    assert_eq!(updated_home["memory"]["revision"], 2);
    assert_eq!(updated_home["memory"]["memory_id"], home_mem_id);

    let (st, updated_by_id) = send_req(
        &master.path,
        "PUT",
        "/v1/memory/public",
        &h_a,
        Some(json!({
            "memory_id": user_mem_id,
            "category": "volume_preference",
            "value": {"defaultVolumeCap": "25"},
            "expected_revision": 1
        })),
    )
    .await;
    assert_eq!(st, 200, "update public by id failed: {updated_by_id}");
    assert_eq!(updated_by_id["memory"]["revision"], 2);

    let (st, dev_list) = send_req(&uclaw.path, "GET", "/v1/memory/public", &h_dev, None).await;
    assert_eq!(st, 200);
    assert_eq!(dev_list["memories"].as_array().unwrap().len(), 1);
    assert_eq!(dev_list["memories"][0]["category"], "device_aliases");
    assert_eq!(dev_list["categories"].as_array().unwrap().len(), 1);

    let (st, _) = send_req(
        &uclaw.path,
        "GET",
        "/v1/memory/public?scope_type=user",
        &h_dev,
        None,
    )
    .await;
    assert_eq!(st, 403);

    let (st, _) = send_req(
        &uclaw.path,
        "DELETE",
        &format!("/v1/memory/public?memory_id={home_mem_id}"),
        &h_a,
        None,
    )
    .await;
    assert_eq!(st, 403);

    let (st, del_ok) = send_req(
        &master.path,
        "DELETE",
        &format!("/v1/memory/public?memory_id={home_mem_id}&expected_revision=2"),
        &h_a,
        None,
    )
    .await;
    assert_eq!(st, 200, "delete public failed: {del_ok}");
    assert_eq!(del_ok["deleted"], true);
    assert_eq!(del_ok["revision"], 3);
    let del_ts = del_ok["deleted_at_ms"].as_i64().unwrap();

    let (st, del_idem) = send_req(
        &master.path,
        "DELETE",
        &format!("/v1/memory/public?memory_id={home_mem_id}"),
        &h_a,
        None,
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(del_idem["already_deleted"], true);

    let (st, _) = send_req(
        &master.path,
        "PUT",
        "/v1/memory/public",
        &h_a,
        Some(json!({
            "category": "device_aliases",
            "memory_key": "kids_room",
            "value": {"alias": "宝宝房", "map": "新次卧"},
            "expected_revision": 0
        })),
    )
    .await;
    assert_eq!(st, 409);

    let (st, recreated) = send_req(
        &master.path,
        "PUT",
        "/v1/memory/public",
        &h_a,
        Some(json!({
            "category": "device_aliases",
            "memory_key": "kids_room",
            "value": {"alias": "宝宝房", "map": "新次卧"},
            "expected_revision": 3
        })),
    )
    .await;
    assert_eq!(st, 200, "recreate with tombstone rev failed: {recreated}");
    assert_eq!(recreated["memory"]["revision"], 4);
    assert_ne!(recreated["memory"]["memory_id"], home_mem_id);

    let (st, a_list) = send_req(
        &master.path,
        "GET",
        &format!("/v1/memory/public?include_tombstones_since_ms={del_ts}"),
        &h_a,
        None,
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(a_list["memories"].as_array().unwrap().len(), 2);
    assert_eq!(a_list["tombstones"].as_array().unwrap().len(), 1);
    assert_eq!(a_list["tombstones"][0]["memory_id"], home_mem_id);

    let (st, bad_q) = send_req(
        &master.path,
        "GET",
        "/v1/memory/public?unknown_field=1",
        &h_a,
        None,
    )
    .await;
    assert_eq!(st, 400);
    assert_eq!(bad_q["error"]["code"], "invalid_query");

    let (st, _) = send_req(
        &master.path,
        "POST",
        "/v1/memory/public/state",
        &h_a,
        Some(json!({"thread_id": "t-interop"})),
    )
    .await;
    assert_eq!(st, 404);
    assert_eq!(a_list["categories"].as_array().unwrap().len(), 2);

    let (st, pub_recall) = send_req(
        &ha.path,
        "POST",
        "/v1/memory/public/recall",
        &h_a,
        Some(json!({"thread_id": "t-interop", "query": "打开宝宝房的灯"})),
    )
    .await;
    assert_eq!(st, 200, "public/recall interop failed: {pub_recall}");
    assert!(
        pub_recall["memories"]["device_aliases"]
            .as_array()
            .is_some_and(|arr| !arr.is_empty()),
        "expected public recall device_aliases: {pub_recall}"
    );

    let (st, _) = send_req(
        &uclaw.path,
        "DELETE",
        "/v1/memory/public?all=true",
        &h_a,
        None,
    )
    .await;
    assert_eq!(st, 403);
    let (st, cleared) = send_req(
        &master.path,
        "DELETE",
        "/v1/memory/public?all=true",
        &h_a,
        None,
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(cleared["cleared"], true);
    let (st, after_clear) = send_req(&master.path, "GET", "/v1/memory/public", &h_a, None).await;
    assert_eq!(st, 200);
    assert!(after_clear["memories"].as_array().unwrap().is_empty());

    master.stop().await;
    ha.stop().await;
    uclaw.stop().await;
}

#[tokio::test]
async fn unified_private_memory_crud_uclaw_md_bridge_recall_and_maintenance_interop() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("stage4_private.sqlite");
    let store = Store::open_with_public_agent(&db_path, "master-agent")
        .await
        .unwrap()
        .with_dream_min_interval_ms(0);
    let ha = Running::start(dir.path(), store.clone(), "ha_agent", false, false).await;
    let uclaw = Running::start(dir.path(), store.clone(), "uclaw", false, false).await;

    let h_a = hdr_verified("alice", "h1");
    let h_a_h2 = hdr_verified("alice", "h2");
    let h_a_unver = hdr_unverified("alice", "h1");

    {
        let c = Connection::open(&db_path).unwrap();
        let kv_exists: i64 = c
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE type='table' AND name='private_kv_memories'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(kv_exists, 0);
    }

    let (st, _) = send_req(
        &uclaw.path,
        "PUT",
        "/v1/memory/private",
        &h_a_unver,
        Some(json!({
            "namespace": "workspace",
            "memory_key": "MEMORY.md",
            "text": "# private"
        })),
    )
    .await;
    assert_eq!(st, 403);

    let (st, _) = send_req(
        &uclaw.path,
        "PUT",
        "/v1/memory/private",
        &h_a,
        Some(json!({
            "agent_id": "ha_agent",
            "namespace": "workspace",
            "memory_key": "MEMORY.md",
            "text": "# spoof"
        })),
    )
    .await;
    assert_eq!(st, 403);

    let (st, _) = send_req(
        &uclaw.path,
        "PUT",
        "/v1/memory/private",
        &h_a,
        Some(json!({
            "namespace": "..",
            "memory_key": "MEMORY.md",
            "text": "# traversal"
        })),
    )
    .await;
    assert_eq!(st, 400);

    let (st, _) = send_req(
        &uclaw.path,
        "PUT",
        "/v1/memory/private",
        &h_a,
        Some(json!({
            "text": {"json_not_allowed": true}
        })),
    )
    .await;
    assert_eq!(st, 422);

    let (st, archive_rule) = send_req(
        &uclaw.path,
        "PUT",
        "/v1/memory/private",
        &h_a,
        Some(json!({
            "text": "发票归档规则：所有电子发票按开票月份归档到 /NAS/财务/发票/YYYY-MM 目录。",
            "recall_triggers": ["发票", "归档", "财务", "电子发票"],
            "validity_date": "2099-12-31"
        })),
    )
    .await;
    assert_eq!(st, 200, "create plain-text archive rule failed: {archive_rule}");
    let rule_id = archive_rule["memory"]["id"].as_str().unwrap().to_owned();
    assert_eq!(archive_rule["memory"]["row_revision"], 1);

    let (st, put1) = send_req(
        &uclaw.path,
        "PUT",
        "/v1/memory/private",
        &h_a,
        Some(json!({
            "namespace": "workspace",
            "memory_key": "MEMORY.md",
            "text": "# Alice Home1 Memory\n家里路由器管理地址为 192.168.31.1，备份盘挂载在 /volume2/backup。",
            "recall_triggers": ["路由器", "备份盘", "MEMORY.md"],
            "expected_revision": 0
        })),
    )
    .await;
    assert_eq!(st, 200, "put virtual md failed: {put1}");
    assert_eq!(put1["memory"]["row_revision"], 1);
    let md_id = put1["memory"]["id"].as_str().unwrap().to_owned();

    let (st, put_h2) = send_req(
        &uclaw.path,
        "PUT",
        "/v1/memory/private",
        &h_a_h2,
        Some(json!({
            "namespace": "workspace",
            "memory_key": "MEMORY.md",
            "text": "# Alice Home2 Memory",
            "expected_revision": 0
        })),
    )
    .await;
    assert_eq!(st, 200, "home isolation failed: {put_h2}");

    let (st, _) = send_req(
        &uclaw.path,
        "PUT",
        "/v1/memory/private",
        &h_a,
        Some(json!({
            "namespace": "workspace",
            "memory_key": "MEMORY.md",
            "text": "# conflict",
            "expected_revision": 0
        })),
    )
    .await;
    assert_eq!(st, 409);

    let (st, put2) = send_req(
        &uclaw.path,
        "PUT",
        "/v1/memory/private",
        &h_a,
        Some(json!({
            "namespace": "workspace",
            "memory_key": "MEMORY.md",
            "text": "# Alice Home1 Memory v2\n备份盘已迁移到 /volume3/backup。",
            "recall_triggers": ["备份盘", "volume3"],
            "expected_revision": 1
        })),
    )
    .await;
    assert_eq!(st, 200, "cas update virtual md failed: {put2}");
    assert_eq!(put2["memory"]["row_revision"], 2);
    assert_eq!(put2["memory"]["id"], md_id);

    let (st, ha_list) = send_req(&ha.path, "GET", "/v1/memory/private", &h_a, None).await;
    assert_eq!(st, 200);
    assert_eq!(ha_list["memories"].as_array().unwrap().len(), 0);

    let (st, _) = send_req(
        &uclaw.path,
        "POST",
        "/v1/memory/private/state",
        &h_a,
        Some(json!({"thread_id": "t-uclaw"})),
    )
    .await;
    assert_eq!(st, 404);

    let (st, uclaw_state) = send_req(&uclaw.path, "GET", "/v1/memory/private", &h_a, None).await;
    assert_eq!(st, 200, "GET /v1/memory/private failed: {uclaw_state}");
    assert_eq!(uclaw_state["memories"].as_array().unwrap().len(), 2);
    assert!(uclaw_state["content_bytes"].as_u64().unwrap() > 0);

    let (st, recall_res) = send_req(
        &uclaw.path,
        "POST",
        "/v1/memory/private/recall",
        &h_a,
        Some(json!({
            "thread_id": "t-uclaw",
            "query": "电子发票怎么归档到财务目录",
            "timeout_ms": 0,
            "lang": "zh-Hans"
        })),
    )
    .await;
    assert_eq!(st, 200, "private/recall interop failed: {recall_res}");
    let recalled = recall_res["memories"].as_array().unwrap();
    assert!(!recalled.is_empty(), "explicit memory should be recalled: {recall_res}");
    assert!(
        recalled
            .iter()
            .any(|m| m["text"].as_str().unwrap_or("").contains("电子发票")),
        "expected archive rule in recalled memories: {recall_res}"
    );

    let (st, ws_list) = send_req(
        &uclaw.path,
        "GET",
        "/v1/memory/private?namespace=workspace",
        &h_a,
        None,
    )
    .await;
    assert_eq!(st, 200, "GET private workspace failed: {ws_list}");
    let vmems = ws_list["memories"].as_array().unwrap();
    assert_eq!(vmems.len(), 1);
    assert_eq!(vmems[0]["memory_key"], "MEMORY.md");
    assert!(vmems[0]["text"].as_str().unwrap().contains("volume3"));

    let (st, _) = send_req(
        &uclaw.path,
        "POST",
        "/v1/messages",
        &h_a,
        Some(json!({
            "thread_id": "t-uclaw",
            "message": {
                "turn_id": "turn-m1",
                "message_id": "m-u1",
                "ordinal": 0,
                "role": "user",
                "content": "提醒一下备份盘信息"
            }
        })),
    )
    .await;
    assert_eq!(st, 200);
    let (st, _) = send_req(
        &uclaw.path,
        "POST",
        "/v1/messages",
        &h_a,
        Some(json!({
            "thread_id": "t-uclaw",
            "message": {
                "turn_id": "turn-m1",
                "message_id": "m-a1",
                "ordinal": 1,
                "role": "assistant",
                "content": "好的"
            }
        })),
    )
    .await;
    assert_eq!(st, 200);

    let job = store.claim_job_kind("memory").await.unwrap().unwrap();
    let owner_id = job.job.scope.owner_id.clone();
    let mut snap = store
        .private(Scope {
            owner_id: owner_id.clone(),
            home_id: "h1".into(),
            thread_id: "t-uclaw".into(),
            agent_id: "uclaw".into(),
        })
        .await
        .unwrap();
    for e in &mut snap.entries {
        if e.id == md_id {
            e.text = "# Alice Home1 Memory v2 (merged by maintenance)".into();
        }
    }
    store
        .finish_job(
            job,
            MaintenanceUpdate {
                private: Some(snap),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    let (st, after_maint) = send_req(
        &uclaw.path,
        "GET",
        "/v1/memory/private?namespace=workspace&memory_key=MEMORY.md",
        &h_a,
        None,
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(after_maint["memories"].as_array().unwrap().len(), 1);
    assert_eq!(after_maint["memories"][0]["id"], md_id);
    assert_eq!(after_maint["memories"][0]["row_revision"], 3);
    assert!(after_maint["memories"][0]["text"]
        .as_str()
        .unwrap()
        .contains("merged by maintenance"));

    let (st, upd_rule) = send_req(
        &uclaw.path,
        "PUT",
        "/v1/memory/private",
        &h_a,
        Some(json!({
            "id": rule_id,
            "text": "发票归档规则：按季度归档到 /NAS/财务/发票/YYYY-Q。",
            "expected_revision": 1
        })),
    )
    .await;
    assert_eq!(st, 200, "update private by id failed: {upd_rule}");
    assert_eq!(upd_rule["memory"]["row_revision"], 2);

    let (st, _) = send_req(
        &uclaw.path,
        "DELETE",
        &format!("/v1/memory/private?id={rule_id}&expected_revision=1"),
        &h_a,
        None,
    )
    .await;
    assert_eq!(st, 409);

    let (st, del_rule) = send_req(
        &uclaw.path,
        "DELETE",
        &format!("/v1/memory/private?id={rule_id}&expected_revision=2"),
        &h_a,
        None,
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(del_rule["deleted"], true);

    let (st, _) = send_req(
        &uclaw.path,
        "DELETE",
        "/v1/memory/private?namespace=workspace&memory_key=MEMORY.md&expected_revision=2",
        &h_a,
        None,
    )
    .await;
    assert_eq!(st, 409);

    let (st, del_md) = send_req(
        &uclaw.path,
        "DELETE",
        "/v1/memory/private?namespace=workspace&memory_key=MEMORY.md&expected_revision=3",
        &h_a,
        None,
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(del_md["deleted"], true);

    let (st, h2_still) = send_req(
        &uclaw.path,
        "GET",
        "/v1/memory/private?namespace=workspace",
        &h_a_h2,
        None,
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(h2_still["memories"].as_array().unwrap().len(), 1);

    let (st, h2_clear) = send_req(
        &uclaw.path,
        "DELETE",
        "/v1/memory/private?all=true",
        &h_a_h2,
        None,
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(h2_clear["cleared"], true);
    let (st, h2_empty) = send_req(
        &uclaw.path,
        "GET",
        "/v1/memory/private?namespace=workspace",
        &h_a_h2,
        None,
    )
    .await;
    assert_eq!(st, 200);
    assert!(h2_empty["memories"].as_array().unwrap().is_empty());

    let storage_dir = dir.path().join("nas_storage");
    std::fs::create_dir_all(&storage_dir).unwrap();
    let console_cfg = dir.path().join("console_config.json");
    std::fs::write(
        &console_cfg,
        json!({"storage_path": storage_dir.to_str().unwrap()}).to_string(),
    )
    .unwrap();
    let toml_with_admin = format!(
        "{}\n[[agents]]\nagent_id = \"admin\"\nsocket_path = \"/run/agent-session/admin.sock\"\nallowed_uids = [1009]\npublic_writer = false\nadmin = true\n",
        include_str!("../config/service.example.toml")
    );
    let mut cfg = Config::parse(&toml_with_admin).unwrap();
    let cli = CliOverrides::parse_args([
        "ug-agent-sessiond",
        "--config",
        "/etc/service.toml",
        "--console-config",
        console_cfg.to_str().unwrap(),
        "--public-writer",
        "ha_agent",
        "--ha-peer-uid",
        "2001",
        "--uclaw-peer-uid",
        "2002",
        "--admin-peer-uid",
        "2003",
    ])
    .unwrap();
    cfg.apply_overrides(&cli).unwrap();
    assert_eq!(
        cfg.database_path,
        storage_dir.join("agent-session").join("session.sqlite")
    );
    assert!(cfg
        .agents
        .iter()
        .any(|a| a.agent_id == "ha_agent" && a.public_writer && a.allowed_uids == vec![2001]));
    assert!(cfg
        .agents
        .iter()
        .any(|a| a.agent_id == "uclaw" && !a.public_writer && a.allowed_uids == vec![2002]));
    assert!(cfg
        .agents
        .iter()
        .any(|a| a.admin && a.allowed_uids == vec![2003]));

    let bad_console = dir.path().join("bad_console.json");
    std::fs::write(
        &bad_console,
        json!({"storage_path": "/tmp/../etc"}).to_string(),
    )
    .unwrap();
    let bad_cli = CliOverrides::parse_args([
        "ug-agent-sessiond",
        "--config",
        "/etc/service.toml",
        "--console-config",
        bad_console.to_str().unwrap(),
    ])
    .unwrap();
    assert!(cfg.clone().apply_overrides(&bad_cli).is_err());

    let no_admin_cfg = Config::parse(include_str!("../config/service.example.toml")).unwrap();
    let unmatched_admin = CliOverrides::parse_args([
        "ug-agent-sessiond",
        "--config",
        "/etc/service.toml",
        "--admin-peer-uid",
        "2003",
    ])
    .unwrap();
    assert!(no_admin_cfg.clone().apply_overrides(&unmatched_admin).is_err());

    ha.stop().await;
    uclaw.stop().await;
}

#[tokio::test]
async fn manage_memory_flag_controls_jobs_dream_and_manual_memory_write() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("stage4_manage_memory.sqlite");
    let store = Store::open_with_public_agent(&db_path, "master-agent")
        .await
        .unwrap()
        .with_dream_min_interval_ms(0);
    let master = Running::start(dir.path(), store.clone(), "master-agent", false, true).await;
    let uclaw = Running::start(dir.path(), store.clone(), "uclaw", false, false).await;
    let h_a = hdr_verified("alice", "h1");

    let (st, w_u) = send_req(
        &uclaw.path,
        "POST",
        "/v1/messages",
        &h_a,
        Some(json!({
            "thread_id": "t-nomem",
            "manage_memory": false,
            "message": {
                "turn_id": "turn-1",
                "message_id": "nm-u1",
                "ordinal": 0,
                "role": "user",
                "content": "我下周三去北京出差，先只存聊天记录不走自动记忆"
            }
        })),
    )
    .await;
    assert_eq!(st, 200, "write user manage_memory=false failed: {w_u}");

    let (st, w_a) = send_req(
        &uclaw.path,
        "POST",
        "/v1/messages",
        &h_a,
        Some(json!({
            "thread_id": "t-nomem",
            "manage_memory": false,
            "message": {
                "turn_id": "turn-1",
                "message_id": "nm-a1",
                "ordinal": 1,
                "role": "assistant",
                "content": "已仅存储对话内容"
            }
        })),
    )
    .await;
    assert_eq!(st, 200, "write assistant manage_memory=false failed: {w_a}");
    assert_eq!(w_a["completed"], true);

    {
        let c = Connection::open(&db_path).unwrap();
        let job_cnt: i64 = c
            .query_row("SELECT count(*) FROM jobs", [], |r| r.get(0))
            .unwrap();
        assert_eq!(job_cnt, 0, "manage_memory=false must enqueue zero jobs");
        let mm_sum: i64 = c
            .query_row(
                "SELECT sum(manage_memory) FROM private_messages WHERE thread_id='t-nomem'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(mm_sum, 0);
    }

    let (st, recent) = send_req(
        &uclaw.path,
        "POST",
        "/v1/context/private/recent",
        &h_a,
        Some(json!({"thread_id": "t-nomem", "turn_count": 5})),
    )
    .await;
    assert_eq!(st, 200, "private/recent failed: {recent}");
    assert!(
        recent.to_string().contains("北京出差"),
        "expected stored message in private/recent: {recent}"
    );

    let (st, search) = send_req(
        &uclaw.path,
        "POST",
        "/v1/context/private/search",
        &h_a,
        Some(json!({
            "thread_id": "t-nomem",
            "query": "北京出差",
            "timeout_ms": 0,
            "lang": "zh-Hans"
        })),
    )
    .await;
    assert_eq!(st, 200, "private/search failed: {search}");
    assert!(
        search.to_string().contains("北京出差"),
        "expected stored message in private/search: {search}"
    );

    let (st, _) = send_req(
        &uclaw.path,
        "POST",
        "/v1/memory/write",
        &h_a,
        Some(json!({
            "thread_id": "t-nomem",
            "turn_id": "turn-1"
        })),
    )
    .await;
    assert_eq!(st, 404);

    let owner_id: String = {
        let c = Connection::open(&db_path).unwrap();
        c.query_row(
            "SELECT owner_id FROM private_messages WHERE thread_id='t-nomem' LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap()
    };
    let enq_err = store
        .enqueue_memory(
            Scope {
                owner_id,
                home_id: "h1".into(),
                thread_id: "t-nomem".into(),
                agent_id: "uclaw".into(),
            },
            "turn-1".into(),
        )
        .await
        .unwrap_err();
    assert!(
        enq_err.to_string().contains("memory_management_disabled"),
        "unexpected enqueue error: {enq_err}"
    );

    let (st, _) = send_req(
        &master.path,
        "PUT",
        "/v1/threads",
        &h_a,
        Some(json!({"threadId": "t-app-nomem"})),
    )
    .await;
    assert_eq!(st, 200);

    let (st, _) = send_req(
        &master.path,
        "POST",
        "/v1/messages",
        &h_a,
        Some(json!({
            "thread_id": "t-app-nomem",
            "manage_memory": false,
            "message": {"turn_id": "app-t1", "message_id": "app-u1", "ordinal": 0, "role": "user", "content": "只存储不提记忆"}
        })),
    )
    .await;
    assert_eq!(st, 200);
    let (st, _) = send_req(
        &master.path,
        "POST",
        "/v1/messages",
        &h_a,
        Some(json!({
            "thread_id": "t-app-nomem",
            "manage_memory": false,
            "message": {"turn_id": "app-t1", "message_id": "app-a1", "ordinal": 1, "role": "assistant", "content": "收到"}
        })),
    )
    .await;
    assert_eq!(st, 200);

    {
        let c = Connection::open(&db_path).unwrap();
        let job_cnt: i64 = c
            .query_row("SELECT count(*) FROM jobs", [], |r| r.get(0))
            .unwrap();
        assert_eq!(job_cnt, 0, "manage_memory=false must enqueue zero jobs");
    }

    let (st, _) = send_req(
        &uclaw.path,
        "POST",
        "/v1/messages",
        &h_a,
        Some(json!({
            "thread_id": "t-default-true",
            "message": {
                "turn_id": "turn-2",
                "message_id": "df-u1",
                "ordinal": 0,
                "role": "user",
                "content": "默认开启记忆维护"
            }
        })),
    )
    .await;
    assert_eq!(st, 200);
    let (st, _) = send_req(
        &uclaw.path,
        "POST",
        "/v1/messages",
        &h_a,
        Some(json!({
            "thread_id": "t-default-true",
            "message": {
                "turn_id": "turn-2",
                "message_id": "df-a1",
                "ordinal": 1,
                "role": "assistant",
                "content": "好的"
            }
        })),
    )
    .await;
    assert_eq!(st, 200);

    {
        let c = Connection::open(&db_path).unwrap();
        let job_cnt: i64 = c
            .query_row(
                "SELECT count(*) FROM jobs WHERE thread_id='t-default-true'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(job_cnt, 1, "default manage_memory=true should enqueue memory job");
    }

    let mem_job = store.claim_job_kind("memory").await.unwrap().unwrap();
    store
        .finish_job(mem_job, MaintenanceUpdate::default())
        .await
        .unwrap();
    {
        let c = Connection::open(&db_path).unwrap();
        c.execute(
            "UPDATE private_state SET changes = 5, last_dream_at_ms = 0 WHERE agent_id='uclaw'",
            params![],
        )
        .unwrap();
    }
    let dream_job = store.claim_job_kind("dream").await.unwrap().unwrap();
    let dream_page = &dream_job.dream;
    assert_eq!(dream_page.messages.len(), 2);
    assert!(dream_page
        .messages
        .iter()
        .all(|m| m.thread_id == "t-default-true"));

    master.stop().await;
    uclaw.stop().await;
}
