use agent_session_service::{
    api::{self, ApiState},
    config::AgentSocket,
    contract::{
        MaintenanceUpdate, MessageInput, Role, Scope, SecurityTier, SharedUpdate, SubjectKind,
        DEFAULT_PUBLIC_AGENT, HOME_SHARED_OWNER,
    },
    error::Result,
    model::Model,
    recall::{Recall, RecallConfig},
    server::{self, SocketGuard},
    shared::Operation,
    store::Store,
};
use async_trait::async_trait;
use axum::http::{HeaderMap, HeaderName, HeaderValue};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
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
        panic!("stage1 test must not call model")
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

async fn post_raw(
    socket: &Path,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&str>,
) -> (u16, Value) {
    let mut stream = UnixStream::connect(socket).await.unwrap();
    let payload = body.unwrap_or("");
    let mut req = format!(
        "POST {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Length: {}\r\n",
        payload.len()
    );
    if body.is_some() {
        req.push_str("Content-Type: application/json\r\n");
    }
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    req.push_str(payload);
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
    let json_body = serde_json::from_str(raw_body).unwrap_or_else(|_| json!({"raw": raw_body}));
    (status, json_body)
}

fn make_headers(pairs: &[(&str, &str)]) -> HeaderMap {
    let mut map = HeaderMap::new();
    for (k, v) in pairs {
        map.append(
            HeaderName::from_bytes(k.as_bytes()).unwrap(),
            HeaderValue::from_str(v).unwrap(),
        );
    }
    map
}

fn test_scope(owner: &str, home: &str, thread: &str, agent: &str) -> Scope {
    Scope {
        owner_id: owner.into(),
        home_id: home.into(),
        thread_id: thread.into(),
        agent_id: agent.into(),
    }
}

async fn write_turn(store: &Store, s: &Scope, turn: &str, text: &str) {
    store
        .append(
            s.clone(),
            MessageInput {
                message_id: format!("{turn}-u"),
                turn_id: turn.into(),
                ordinal: 0,
                role: Role::User,
                content: text.into(),
                lang: "zh-Hans".into(),
            },
        )
        .await
        .unwrap();
    store
        .append(
            s.clone(),
            MessageInput {
                message_id: format!("{turn}-a"),
                turn_id: turn.into(),
                ordinal: 1,
                role: Role::Assistant,
                content: "好的".into(),
                lang: "zh-Hans".into(),
            },
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn v15_to_v16_migration_merges_home_shared_categories_and_passes_fk_check() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("legacy_v15.sqlite");
    {
        let c = Connection::open(&db_path).unwrap();
        c.execute_batch(
            "PRAGMA foreign_keys = ON;
             PRAGMA application_id = 1095978290;
             CREATE TABLE owner_state (
               owner_id TEXT NOT NULL, home_id TEXT NOT NULL,
               generation INTEGER NOT NULL DEFAULT 0, shared_barrier INTEGER NOT NULL DEFAULT 0,
               PRIMARY KEY(owner_id,home_id)
             );
             CREATE TABLE private_state (
               owner_id TEXT NOT NULL,home_id TEXT NOT NULL,agent_id TEXT NOT NULL,
               revision INTEGER NOT NULL DEFAULT 0, changes INTEGER NOT NULL DEFAULT 0,
               barrier INTEGER NOT NULL DEFAULT 0, dream_cursor INTEGER NOT NULL DEFAULT 0,
               last_dream_at_ms INTEGER NOT NULL DEFAULT 0,
               PRIMARY KEY(owner_id,home_id,agent_id)
             );
             CREATE TABLE turns (
               owner_id TEXT NOT NULL,home_id TEXT NOT NULL,thread_id TEXT NOT NULL,agent_id TEXT NOT NULL,turn_id TEXT NOT NULL,
               created_at_ms INTEGER NOT NULL,completed_at_ms INTEGER,
               last_seq INTEGER NOT NULL DEFAULT 0,next_ordinal INTEGER NOT NULL DEFAULT 0,
               memory_done INTEGER NOT NULL DEFAULT 0,summary_done INTEGER NOT NULL DEFAULT 0,
               memory_done_seq INTEGER NOT NULL DEFAULT 0,
               PRIMARY KEY(owner_id,home_id,thread_id,agent_id,turn_id)
             );
             CREATE TABLE private_messages (
               seq INTEGER PRIMARY KEY AUTOINCREMENT,
               owner_id TEXT NOT NULL,home_id TEXT NOT NULL,thread_id TEXT NOT NULL,agent_id TEXT NOT NULL,
               turn_id TEXT NOT NULL,message_id TEXT NOT NULL,ordinal INTEGER NOT NULL,
               role TEXT NOT NULL, memory_extracted INTEGER NOT NULL DEFAULT 0,
               memory_extracted_at_ms INTEGER,
               content TEXT NOT NULL,content_folded TEXT NOT NULL,lang TEXT NOT NULL DEFAULT 'zh-Hans',created_at_ms INTEGER NOT NULL
             );
             CREATE VIRTUAL TABLE private_messages_fts USING fts5(scope_key, bigrams, tokenize='unicode61 remove_diacritics 0');
             CREATE TABLE public_messages (
               seq INTEGER PRIMARY KEY,
               owner_id TEXT NOT NULL,home_id TEXT NOT NULL,thread_id TEXT NOT NULL,
               turn_id TEXT NOT NULL,message_id TEXT NOT NULL,ordinal INTEGER NOT NULL,
               role TEXT NOT NULL,content TEXT NOT NULL,lang TEXT NOT NULL DEFAULT 'zh-Hans',created_at_ms INTEGER NOT NULL
             );
             CREATE TABLE summaries (
               owner_id TEXT NOT NULL,home_id TEXT NOT NULL,thread_id TEXT NOT NULL,
               document_json TEXT NOT NULL DEFAULT '{}',
               text TEXT NOT NULL,through_seq INTEGER NOT NULL,revision INTEGER NOT NULL,updated_at_ms INTEGER NOT NULL,
               PRIMARY KEY(owner_id,home_id,thread_id)
             );
             CREATE TABLE shared_memories (
               owner_id TEXT NOT NULL,home_id TEXT NOT NULL,id TEXT NOT NULL,category TEXT NOT NULL,
               value_json TEXT NOT NULL,create_time TEXT NOT NULL,revision INTEGER NOT NULL,updated_at_ms INTEGER NOT NULL,
               PRIMARY KEY(owner_id,home_id,category,id)
             );
             CREATE TABLE shared_category_state (
               owner_id TEXT NOT NULL,home_id TEXT NOT NULL,category TEXT NOT NULL,
               revision INTEGER NOT NULL DEFAULT 0,updated_at_ms INTEGER NOT NULL,
               PRIMARY KEY(owner_id,home_id,category)
             );
             CREATE TABLE shared_sources (
               owner_id TEXT NOT NULL,home_id TEXT NOT NULL,category TEXT NOT NULL,thread_id TEXT NOT NULL,
               PRIMARY KEY(owner_id,home_id,category,thread_id),
               FOREIGN KEY(owner_id,home_id,category) REFERENCES shared_category_state(owner_id,home_id,category) ON DELETE CASCADE
             );
             CREATE TABLE private_memories (
               owner_id TEXT NOT NULL,home_id TEXT NOT NULL,agent_id TEXT NOT NULL,id TEXT NOT NULL,
               text TEXT NOT NULL,kind TEXT NOT NULL,
               created_at_ms INTEGER NOT NULL,create_time TEXT NOT NULL DEFAULT '',validity_date TEXT NOT NULL DEFAULT '',updated_at_ms INTEGER NOT NULL,last_accessed_at_ms INTEGER NOT NULL,
               source_thread_id TEXT NOT NULL,source_turn_id TEXT NOT NULL,
               user_asserted INTEGER NOT NULL DEFAULT 0,evidence TEXT NOT NULL DEFAULT '',recall_triggers_json TEXT NOT NULL DEFAULT '[]',usage_json TEXT NOT NULL DEFAULT '{}',
               PRIMARY KEY(owner_id,home_id,agent_id,id)
             );
             CREATE TABLE private_sources (
               owner_id TEXT NOT NULL,home_id TEXT NOT NULL,agent_id TEXT NOT NULL,thread_id TEXT NOT NULL,
               PRIMARY KEY(owner_id,home_id,agent_id,thread_id)
             );
             CREATE TABLE jobs (
               id INTEGER PRIMARY KEY AUTOINCREMENT,
               owner_id TEXT NOT NULL,home_id TEXT NOT NULL,thread_id TEXT NOT NULL,agent_id TEXT NOT NULL,turn_id TEXT NOT NULL,
               message_seq INTEGER NOT NULL, kind TEXT NOT NULL, generation INTEGER NOT NULL,
               attempts INTEGER NOT NULL DEFAULT 0, state TEXT NOT NULL DEFAULT 'pending',
               lease_until_ms INTEGER NOT NULL DEFAULT 0, next_at_ms INTEGER NOT NULL DEFAULT 0,
               last_error TEXT, created_at_ms INTEGER NOT NULL, updated_at_ms INTEGER NOT NULL,
               dream_through_seq INTEGER, dream_start_cursor INTEGER, dream_page_end_seq INTEGER, dream_start_changes INTEGER
             );
             CREATE TABLE maintenance_queues (
               owner_id TEXT NOT NULL,home_id TEXT NOT NULL,agent_id TEXT NOT NULL,kind TEXT NOT NULL,thread_key TEXT NOT NULL,
               last_dispatch INTEGER NOT NULL DEFAULT 0, last_completed_seq INTEGER NOT NULL DEFAULT 0,
               PRIMARY KEY(owner_id,home_id,agent_id,kind,thread_key)
             );
             CREATE TABLE dead_jobs (
               job_id INTEGER PRIMARY KEY, status TEXT NOT NULL, recovery_attempts INTEGER NOT NULL DEFAULT 0,
               failed_at_ms INTEGER NOT NULL, review_reason TEXT, decision_note TEXT
             );
             CREATE TABLE maintenance_notifications (
               id INTEGER PRIMARY KEY AUTOINCREMENT, job_id INTEGER NOT NULL UNIQUE,
               code TEXT NOT NULL, created_at_ms INTEGER NOT NULL, acknowledged_at_ms INTEGER
             );
             PRAGMA user_version = 15;",
        )
        .unwrap();

        c.execute(
            "INSERT INTO owner_state(owner_id,home_id,generation,shared_barrier) VALUES('usr:alice','h1',1,10),('usr:bob','h1',1,25)",
            [],
        )
        .unwrap();
        c.execute(
            "INSERT INTO shared_category_state(owner_id,home_id,category,revision,updated_at_ms) VALUES
             ('usr:alice','h1','device_aliases',2,1000),
             ('usr:bob','h1','device_aliases',4,2000),
             ('usr:alice','h1','reply_preferences',3,1500)",
            [],
        )
        .unwrap();
        c.execute(
            "INSERT INTO shared_sources(owner_id,home_id,category,thread_id) VALUES
             ('usr:alice','h1','device_aliases','t1'),
             ('usr:bob','h1','device_aliases','t2'),
             ('usr:alice','h1','reply_preferences','t1')",
            [],
        )
        .unwrap();
        c.execute(
            "INSERT INTO shared_memories(owner_id,home_id,id,category,value_json,create_time,revision,updated_at_ms) VALUES
             ('usr:alice','h1','c0','device_aliases','{\"alias\":\"宝宝房\",\"map\":\"旧儿童房\"}','2026-01-01',2,1000),
             ('usr:bob','h1','c0','device_aliases','{\"alias\":\"宝宝房\",\"map\":\"新儿童房\"}','2026-01-02',4,2000),
             ('usr:alice','h1','c1','device_aliases','{\"alias\":\"客厅大灯\",\"map\":\"客厅主灯\"}','2026-01-01',2,1100),
             ('usr:alice','h1','c0','clarification_defaults','{\"raw\":\"alice-fallback\"}','2026-01-01',1,1200),
             ('usr:bob','h1','c0','clarification_defaults','{\"raw\":\"bob-fallback\"}','2026-01-02',1,1300),
             ('usr:alice','h1','c0','reply_preferences','{\"text\":\"简洁\"}','2026-01-01',3,1500)",
            [],
        )
        .unwrap();
    }

    let store = Store::open(&db_path).await.unwrap();
    let c = Connection::open(&db_path).unwrap();
    assert_eq!(
        c.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        20
    );
    let dlq_tables: i64 = c
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE type='table' AND name IN ('dead_jobs','maintenance_notifications')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(dlq_tables, 0);
    let fk_count: usize = {
        let mut stmt = c.prepare("PRAGMA foreign_key_check").unwrap();
        stmt.query_map([], |_| Ok(())).unwrap().count()
    };
    assert_eq!(fk_count, 0);

    let alice_shared = store
        .shared_for_tier(
            test_scope("usr:alice", "h1", "t1", DEFAULT_PUBLIC_AGENT),
            SecurityTier::Verified,
        )
        .await
        .unwrap();
    let aliases = alice_shared
        .iter()
        .find(|c| c.category == "device_aliases")
        .unwrap();
    assert_eq!(aliases.revision, 4);
    let alias_items = aliases.value.as_array().unwrap();
    assert_eq!(alias_items.len(), 2);
    assert!(alias_items
        .iter()
        .any(|i| i.get("alias") == Some(&json!("宝宝房")) && i.get("map") == Some(&json!("新儿童房"))));
    assert!(alice_shared
        .iter()
        .any(|c| c.category == "reply_preferences"));

    let clarify = alice_shared
        .iter()
        .find(|c| c.category == "clarification_defaults")
        .unwrap();
    assert_eq!(clarify.value.as_array().unwrap().len(), 2);

    let bob_unverified = store
        .shared_for_tier(
            test_scope("usr:bob", "h1", "t2", DEFAULT_PUBLIC_AGENT),
            SecurityTier::UnverifiedVoice,
        )
        .await
        .unwrap();
    assert_eq!(bob_unverified.len(), 2);
    assert!(bob_unverified.iter().all(|c| c.category == "device_aliases" || c.category == "clarification_defaults"));

    let dev_public = store
        .shared_for_tier(
            test_scope("dev:h1:sn01", "h1", "t3", DEFAULT_PUBLIC_AGENT),
            SecurityTier::DevicePublic,
        )
        .await
        .unwrap();
    assert_eq!(dev_public.len(), 2);
    assert!(dev_public.iter().all(|c| c.category == "device_aliases" || c.category == "clarification_defaults"));

    let uid_empty: i64 = c
        .query_row(
            "SELECT count(*) FROM shared_memories WHERE memory_uid = ''",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(uid_empty, 0);

    let home_barrier: i64 = c
        .query_row(
            "SELECT shared_barrier FROM owner_state WHERE owner_id=?1 AND home_id='h1'",
            params![HOME_SHARED_OWNER],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(home_barrier, 0);

    drop(store);
    let _reopened = Store::open(&db_path).await.unwrap();
}

#[tokio::test]
async fn v16_to_v17_migration_moves_kv_to_private_and_prunes_legacy_shared_categories() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("legacy_v16.sqlite");
    {
        let store = Store::open(&db_path).await.unwrap();
        drop(store);
        let c = Connection::open(&db_path).unwrap();
        c.execute_batch(
            "PRAGMA foreign_keys = OFF;
             CREATE TABLE private_kv_memories (
               owner_id TEXT NOT NULL,
               home_id TEXT NOT NULL,
               agent_id TEXT NOT NULL,
               namespace TEXT NOT NULL,
               memory_key TEXT NOT NULL,
               value_json TEXT NOT NULL,
               revision INTEGER NOT NULL DEFAULT 1,
               updated_at_ms INTEGER NOT NULL,
               PRIMARY KEY(owner_id,home_id,agent_id,namespace,memory_key)
             );
             INSERT INTO private_kv_memories(owner_id,home_id,agent_id,namespace,memory_key,value_json,revision,updated_at_ms) VALUES
               ('usr:alice','h1','uclaw','workspace','MEMORY.md','\"# Alice Notes\"',3,5000),
               ('usr:alice','h1','uclaw','rules','invoice','{\"groupBy\":\"month\"}',2,5100);
             INSERT INTO shared_category_state(owner_id,home_id,category,revision,updated_at_ms) VALUES
               ('__home__','h1','device_aliases',1,1000),
               ('__home__','h1','home.space_alias',1,1000),
               ('usr:alice','h1','archive.explicit_rule',1,1000);
             INSERT INTO shared_memories(owner_id,home_id,id,category,value_json,create_time,revision,updated_at_ms,scope_type,memory_key,memory_uid,source_agent_id,source_turn_id,deleted_at_ms) VALUES
               ('__home__','h1','c0','device_aliases','{\"alias\":\"宝宝房\",\"map\":\"儿童房\"}','2026-01-01',1,1000,'home','宝宝房','shm_ok','master-agent',NULL,NULL),
               ('__home__','h1','c0','home.space_alias','{\"alias\":\"孩子房\",\"canonicalRoom\":\"次卧\"}','2026-01-01',1,1000,'home','kids','shm_old1','ha_agent',NULL,NULL),
               ('usr:alice','h1','c0','archive.explicit_rule','{\"domain\":\"invoice\"}','2026-01-01',1,1000,'user','inv','shm_old2','uclaw',NULL,NULL);
             PRAGMA user_version = 16;
             PRAGMA foreign_keys = ON;",
        )
        .unwrap();
    }

    let store = Store::open(&db_path).await.unwrap();
    let c = Connection::open(&db_path).unwrap();
    assert_eq!(
        c.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        20
    );
    let kv_table_exists: i64 = c
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE type='table' AND name='private_kv_memories'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(kv_table_exists, 0);

    let (md_text, md_rev): (String, i64) = c
        .query_row(
            "SELECT text, row_revision FROM private_memories WHERE owner_id='usr:alice' AND home_id='h1' AND agent_id='uclaw' AND namespace='workspace' AND memory_key='MEMORY.md'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(md_text, "# Alice Notes");
    assert_eq!(md_rev, 3);

    let (rule_text, rule_rev): (String, i64) = c
        .query_row(
            "SELECT text, row_revision FROM private_memories WHERE owner_id='usr:alice' AND home_id='h1' AND agent_id='uclaw' AND namespace='rules' AND memory_key='invoice'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert!(rule_text.contains("groupBy"));
    assert_eq!(rule_rev, 2);

    let shared_cats: Vec<String> = {
        let mut stmt = c
            .prepare("SELECT DISTINCT category FROM shared_memories ORDER BY category")
            .unwrap();
        stmt.query_map([], |r| r.get(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect()
    };
    assert_eq!(shared_cats, vec!["device_aliases".to_owned()]);

    let fk_count: usize = {
        let mut stmt = c.prepare("PRAGMA foreign_key_check").unwrap();
        stmt.query_map([], |_| Ok(())).unwrap().count()
    };
    assert_eq!(fk_count, 0);
    drop(store);
}

#[tokio::test]
async fn security_tier_header_parsing_and_forgery_matrix() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(":memory:").await.unwrap();
    let state = ApiState {
        store: store.clone(),
        recall: Arc::new(
            Recall::new(store, Arc::new(NoModel), RecallConfig::default()).unwrap(),
        ),
        caller: AgentSocket {
            agent_id: "ha_agent".into(),
            socket_path: dir.path().join("ha_agent.sock"),
            allowed_uids: vec![],
            public_writer: true,
            admin: false,
        },
        wake: Arc::new(Notify::new()),
        request_timeout: Duration::from_secs(2),
        model_socket: dir.path().join("model.sock"),
    };

    let h_verified = make_headers(&[
        ("x-subject-kind", "user"),
        ("x-speaker-verification", "verified"),
        ("x-openid", "openid-1"),
        ("x-home-id", "home-1"),
    ]);
    let p_verified = api::principal(&state, &h_verified, Some("ha_agent"), Some("home-1")).unwrap();
    assert_eq!(p_verified.subject_kind, SubjectKind::User);
    assert_eq!(p_verified.security_tier, SecurityTier::Verified);
    assert_eq!(p_verified.home_id, "home-1");
    assert!(p_verified.owner_id.starts_with("usr:"));

    let h_unverified = make_headers(&[
        ("x-subject-kind", "user"),
        ("x-speaker-verification", "device_bound_unverified"),
        ("x-openid", "openid-1"),
        ("x-home-id", "home-1"),
    ]);
    let p_unverified = api::principal(&state, &h_unverified, None, None).unwrap();
    assert_eq!(p_unverified.security_tier, SecurityTier::UnverifiedVoice);
    assert_eq!(p_unverified.owner_id, p_verified.owner_id);

    let h_device = make_headers(&[
        ("x-subject-kind", "device_public"),
        ("x-speaker-verification", "public_unverified"),
        ("x-device-principal", "dev:home-1:sn-abc"),
    ]);
    let p_device = api::principal(&state, &h_device, None, Some("home-1")).unwrap();
    assert_eq!(p_device.subject_kind, SubjectKind::DevicePublic);
    assert_eq!(p_device.security_tier, SecurityTier::DevicePublic);
    assert_eq!(p_device.owner_id, "dev:home-1:sn-abc");
    assert_eq!(p_device.home_id, "home-1");

    let forged_cases = vec![
        make_headers(&[
            ("x-subject-kind", "user"),
            ("x-speaker-verification", "verified"),
            ("x-openid", "openid-1"),
            ("x-home-id", "home-1"),
            ("x-device-principal", "dev:home-1:sn"),
        ]),
        make_headers(&[
            ("x-subject-kind", "device_public"),
            ("x-speaker-verification", "public_unverified"),
            ("x-device-principal", "dev:home-1:sn"),
            ("x-openid", "openid-1"),
        ]),
        make_headers(&[
            ("x-subject-kind", "device_public"),
            ("x-speaker-verification", "public_unverified"),
            ("x-device-principal", "dev:home-1:sn"),
            ("x-home-id", "home-2"),
        ]),
        make_headers(&[
            ("x-subject-kind", "device_public"),
            ("x-speaker-verification", "public_unverified"),
            ("x-device-principal", "dev:home-1:sn:extra"),
        ]),
        make_headers(&[
            ("x-subject-kind", "device_public"),
            ("x-speaker-verification", "verified"),
            ("x-device-principal", "dev:home-1:sn"),
        ]),
        make_headers(&[
            ("x-subject-kind", "user"),
            ("x-speaker-verification", "public_unverified"),
            ("x-openid", "openid-1"),
            ("x-home-id", "home-1"),
        ]),
    ];
    for headers in forged_cases {
        assert!(api::principal(&state, &headers, None, None).is_err());
    }
    assert!(api::principal(&state, &h_verified, Some("master-agent"), None).is_err());
    assert!(api::principal(&state, &h_verified, None, Some("home-2")).is_err());
}

#[tokio::test]
async fn dual_scope_shared_memory_tombstones_and_home_serialization() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("dual_scope.sqlite");
    let store = Store::open(&db_path).await.unwrap();
    let alice = test_scope("usr:alice", "home-1", "t-a", DEFAULT_PUBLIC_AGENT);
    let bob = test_scope("usr:bob", "home-1", "t-b", DEFAULT_PUBLIC_AGENT);
    let charlie = test_scope("usr:charlie", "home-2", "t-c", DEFAULT_PUBLIC_AGENT);

    write_turn(&store, &alice, "turn-1", "宝宝房就是儿童房，以后回复简洁").await;
    write_turn(&store, &bob, "turn-1", "书房就是工作间").await;

    let job1 = store
        .claim_job_kind("memory")
        .await
        .unwrap()
        .unwrap();
    let blocked_job2 = store
        .claim_job_kind("memory")
        .await
        .unwrap();
    assert!(blocked_job2.is_none());

    store
        .finish_job(
            job1,
            MaintenanceUpdate {
                shared: vec![
                    SharedUpdate {
                        id: String::new(),
                        category: "device_aliases".into(),
                        operation: Operation::Insert,
                        value: json!({"alias": "宝宝房", "map": "儿童房"}),
                        expected_revision: 0,
                    },
                    SharedUpdate {
                        id: String::new(),
                        category: "reply_preferences".into(),
                        operation: Operation::Insert,
                        value: json!({"text": "简洁"}),
                        expected_revision: 0,
                    },
                ],
                ..Default::default()
            },
        )
        .await
        .unwrap();

    let job2 = store
        .claim_job_kind("memory")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(job2.job.scope.owner_id, "usr:bob");
    store
        .finish_job(
            job2,
            MaintenanceUpdate {
                shared: vec![SharedUpdate {
                    id: "c0".into(),
                    category: "device_aliases".into(),
                    operation: Operation::Delete,
                    value: Value::Null,
                    expected_revision: 1,
                }],
                ..Default::default()
            },
        )
        .await
        .unwrap();

    let c = Connection::open(&db_path).unwrap();
    let tombstone_ts: Option<i64> = c
        .query_row(
            "SELECT deleted_at_ms FROM shared_memories WHERE owner_id=?1 AND home_id='home-1' AND category='device_aliases' AND id='c0'",
            params![HOME_SHARED_OWNER],
            |r| r.get(0),
        )
        .unwrap();
    assert!(tombstone_ts.is_some());

    let cat_rev: i64 = c
        .query_row(
            "SELECT revision FROM shared_category_state WHERE owner_id=?1 AND home_id='home-1' AND category='device_aliases'",
            params![HOME_SHARED_OWNER],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(cat_rev, 2);

    let alice_visible = store.shared(alice.clone()).await.unwrap();
    assert_eq!(alice_visible.len(), 1);
    assert_eq!(alice_visible[0].category, "reply_preferences");

    let bob_visible = store.shared(bob.clone()).await.unwrap();
    assert!(bob_visible.is_empty());

    let charlie_visible = store.shared(charlie).await.unwrap();
    assert!(charlie_visible.is_empty());

    write_turn(&store, &alice, "turn-2", "再试试覆盖墓碑").await;
    let job3 = store.claim_job_kind("memory").await.unwrap().unwrap();
    let res = store
        .finish_job(
            job3,
            MaintenanceUpdate {
                shared: vec![SharedUpdate {
                    id: "c0".into(),
                    category: "device_aliases".into(),
                    operation: Operation::Update,
                    value: json!({"alias": "宝宝房", "map": "复活"}),
                    expected_revision: 2,
                }],
                ..Default::default()
            },
        )
        .await;
    assert!(res.is_err());
}

#[tokio::test]
async fn admin_subject_purge_routes_enforce_acl_and_erase_across_homes() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("purge.sqlite");
    let store = Store::open(&db_path).await.unwrap();

    let raw_openid = "openid-purge-target";
    let digest = Sha256::digest(raw_openid.as_bytes());
    let owner_id = format!("usr:{digest:x}");

    let s_h1 = test_scope(&owner_id, "h1", "t1", DEFAULT_PUBLIC_AGENT);
    let s_h2 = test_scope(&owner_id, "h2", "t2", DEFAULT_PUBLIC_AGENT);
    let other = test_scope("usr:other", "h1", "t3", DEFAULT_PUBLIC_AGENT);

    write_turn(&store, &s_h1, "turn-1", "宝宝房就是儿童房").await;
    write_turn(&store, &s_h2, "turn-1", "另一套房").await;
    write_turn(&store, &other, "turn-1", "其他用户").await;

    {
        let c = Connection::open(&db_path).unwrap();
        c.execute(
            "INSERT OR IGNORE INTO public_threads(owner_id,home_id,thread_id,subject_kind,security_tier,thread_type,created_at_ms,updated_at_ms,last_activated_at_ms)
             VALUES(?1,'h1','t1','user','verified','default',100,100,100),(?1,'h2','t2','user','verified','default',100,100,100)",
            params![owner_id],
        )
        .unwrap();
        c.execute(
            "INSERT INTO agent_private_entries(owner_id,home_id,security_tier,scope_key,thread_id,agent_id,parent_turn_id,entry_kind,payload_json,expires_at_ms,idempotency_key,created_at_ms)
             VALUES(?1,'h1','verified','ephemeral:s1',NULL,'uclaw','t1','note','{}',9999999999999,'k1',100)",
            params![owner_id],
        )
        .unwrap();
        c.execute(
            "INSERT INTO private_memories(owner_id,home_id,agent_id,id,text,kind,created_at_ms,create_time,validity_date,updated_at_ms,last_accessed_at_ms,source_thread_id,source_turn_id,user_asserted,evidence,recall_triggers_json,usage_json,namespace,memory_key,row_revision)
             VALUES(?1,'h1','uclaw','pm_purge_1','plain private text','memory',100,'2026-01-01','',100,100,'','',1,'','[]','{}','default','k',1)",
            params![owner_id],
        )
        .unwrap();
        c.execute(
            "INSERT INTO shared_category_state(owner_id,home_id,category,revision,updated_at_ms) VALUES(?1,'h1','device_aliases',1,100)",
            params![HOME_SHARED_OWNER],
        )
        .unwrap();
        c.execute(
            "INSERT INTO shared_memories(owner_id,home_id,id,category,value_json,create_time,revision,updated_at_ms,scope_type,memory_key,memory_uid,source_agent_id,source_turn_id,deleted_at_ms)
             VALUES(?1,'h1','c0','device_aliases','{\"alias\":\"灯\",\"map\":\"主灯\"}','2026-01-01',1,100,'home','','shm_test1','ha_agent','turn-1',NULL)",
            params![HOME_SHARED_OWNER],
        )
        .unwrap();
    }

    let admin = Running::start(dir.path(), store.clone(), "admin", true, false).await;
    let agent = Running::start(dir.path(), store.clone(), "ha_agent", false, true).await;

    let (st, _) = post_raw(
        &agent.path,
        &format!("/v1/admin/subjects/{owner_id}:purge"),
        &[],
        None,
    )
    .await;
    assert_eq!(st, 403);

    let (st, _) = post_raw(
        &admin.path,
        &format!("/v1/admin/subjects/{HOME_SHARED_OWNER}:purge"),
        &[],
        None,
    )
    .await;
    assert_eq!(st, 400);

    let (st, _) = post_raw(
        &admin.path,
        &format!("/v1/admin/subjects/{owner_id}:purge"),
        &[],
        Some(r#"{"raw_openid":"wrong-openid"}"#),
    )
    .await;
    assert_eq!(st, 400);

    let (st, _) = post_raw(
        &admin.path,
        &format!("/v1/admin/subjects/{owner_id}:purge"),
        &[],
        Some(r#"{"include_home":true}"#),
    )
    .await;
    assert_eq!(st, 400);

    let (st, body) = post_raw(
        &admin.path,
        &format!("/v1/admin/subjects/{owner_id}:purge"),
        &[],
        Some(&format!(r#"{{"raw_openid":"{raw_openid}"}}"#)),
    )
    .await;
    assert_eq!(st, 200, "unexpected purge body: {body}");
    assert_eq!(body["status"], "purged");

    {
        let c = Connection::open(&db_path).unwrap();
        for table in [
            "public_threads",
            "turns",
            "private_messages",
            "public_messages",
            "agent_private_entries",
            "private_memories",
            "jobs",
            "owner_state",
        ] {
            let cnt: i64 = c
                .query_row(
                    &format!("SELECT count(*) FROM {table} WHERE owner_id=?1"),
                    params![owner_id],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(cnt, 0, "table {table} should be empty for purged subject");
        }
        let home_alive: i64 = c
            .query_row(
                "SELECT count(*) FROM shared_memories WHERE owner_id=?1 AND home_id='h1' AND deleted_at_ms IS NULL",
                params![HOME_SHARED_OWNER],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(home_alive, 1);
    }

    let (st, _) = post_raw(
        &admin.path,
        "/v1/admin/subjects/dev:h1:sn99/purge",
        &[],
        Some(r#"{"homeId":"h1","includeHome":true}"#),
    )
    .await;
    assert_eq!(st, 403);

    let (st, _) = post_raw(
        &admin.path,
        "/v1/admin/subjects/dev:h1:sn99:purge",
        &[],
        Some(r#"{"homeId":"h2","includeHome":true}"#),
    )
    .await;
    assert_eq!(st, 400);

    let (st, _) = post_raw(
        &admin.path,
        "/v1/admin/subjects/dev:h1:sn99:purge",
        &[],
        Some(r#"{"homeId":"h1","includeHome":true}"#),
    )
    .await;
    assert_eq!(st, 200);
    {
        let c = Connection::open(&db_path).unwrap();
        let dev_owner_rows: i64 = c
            .query_row(
                "SELECT count(*) FROM owner_state WHERE owner_id='dev:h1:sn99'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(dev_owner_rows, 0);
    }
    {
        let c = Connection::open(&db_path).unwrap();
        let home_alive: i64 = c
            .query_row(
                "SELECT count(*) FROM shared_memories WHERE owner_id=?1 AND home_id='h1' AND deleted_at_ms IS NULL",
                params![HOME_SHARED_OWNER],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(home_alive, 0);
    }

    assert_eq!(store.recent(other, false, 5).await.unwrap().len(), 1);

    admin.stop().await;
    agent.stop().await;
}
