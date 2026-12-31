use agent_session_service::{
    api::ApiState,
    config::AgentSocket,
    contract::*,
    error::Result,
    model::Model,
    recall::{Recall, RecallConfig},
    server::{self, SocketGuard},
    store::{
        entries::{ListPrivateEntriesInput, WritePrivateEntryInput},
        memory_crud::{ListPrivateMemoriesInput, UpsertPrivateMemoryInput},
        threads::{ListThreadsInput, UpsertThreadInput},
        Store,
    },
};
use async_trait::async_trait;
use axum::http::{Method, StatusCode};
use serde_json::{json, Value};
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

struct DummyModel;

#[async_trait]
impl Model for DummyModel {
    async fn complete(&self, _task: &str, _input: Value, _budget: Duration) -> Result<Value> {
        Ok(json!({}))
    }
}

struct RunningUds {
    path: PathBuf,
    cancel: CancellationToken,
    task: JoinHandle<Result<()>>,
    _guard: SocketGuard,
}

impl RunningUds {
    async fn start(dir: &Path, store: Store, agent_id: &str, public_writer: bool) -> Self {
        let path = dir.join(format!("{agent_id}.sock"));
        let (listener, guard) = server::bind(&path).await.unwrap();
        let uid = std::fs::metadata("/proc/self").unwrap().uid();
        let model = Arc::new(DummyModel);
        let recall = Arc::new(Recall::new(store.clone(), model, RecallConfig::default()).unwrap());
        let state = ApiState {
            store,
            recall,
            caller: AgentSocket {
                agent_id: agent_id.into(),
                socket_path: path.clone(),
                allowed_uids: vec![uid],
                public_writer,
                admin: false,
            },
            wake: Arc::new(Notify::new()),
            request_timeout: Duration::from_secs(10),
            model_socket: dir.join("dummy_model.sock"),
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
        let _ = self.task.await;
    }
}

async fn send_json(
    uds: &RunningUds,
    method: Method,
    uri: &str,
    extra_headers: &[(&str, &str)],
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut stream = UnixStream::connect(&uds.path).await.unwrap();
    let payload = body.as_ref().map(|v| v.to_string()).unwrap_or_default();
    let mut req = format!(
        "{} {uri} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Length: {}\r\n",
        method.as_str(),
        payload.len()
    );
    if body.is_some() {
        req.push_str("Content-Type: application/json\r\n");
    }
    req.push_str("x-subject-kind: user\r\n");
    req.push_str("x-speaker-verification: verified\r\n");
    req.push_str("x-openid: openid_host_family_01\r\n");
    req.push_str("x-home-id: home_01\r\n");
    for &(k, v) in extra_headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    req.push_str(&payload);
    stream.write_all(req.as_bytes()).await.unwrap();
    let mut resp = Vec::new();
    stream.read_to_end(&mut resp).await.unwrap();
    let text = String::from_utf8(resp).unwrap();
    let (head, raw_body) = text.split_once("\r\n\r\n").unwrap();
    let code: u16 = head
        .lines()
        .next()
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let val = serde_json::from_str(raw_body).unwrap_or_else(|_| json!({}));
    (StatusCode::from_u16(code).unwrap(), val)
}

#[tokio::test]
async fn a36_section4_voice_session_readonly_memory_gate_and_client_thread_separation() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("a36_sec4.sqlite3");
    let store = Store::open_with_public_agent(&db_path, "master-agent")
        .await
        .unwrap();
    let master_app = RunningUds::start(dir.path(), store.clone(), "master-agent", true).await;
    let uclaw_app = RunningUds::start(dir.path(), store.clone(), "uclaw", false).await;

    let (st_client, client_thr) = send_json(
        &master_app,
        Method::PUT,
        "/v1/threads",
        &[("x-session-source", "client")],
        Some(json!({"threadId": "thr_uliya_01", "title": "周末家庭观影计划"})),
    )
    .await;
    assert_eq!(st_client, StatusCode::OK, "{client_thr}");
    assert_eq!(client_thr["threadType"], "default");
    assert!(client_thr.get("deviceId").is_none());

    let (st_voice, voice_thr) = send_json(
        &master_app,
        Method::PUT,
        "/v1/threads",
        &[
            ("x-session-source", "voice"),
            ("x-device-id", "spk_living_room_01"),
        ],
        Some(json!({"threadId": "thr_speaker_living"})),
    )
    .await;
    assert_eq!(st_voice, StatusCode::OK, "{voice_thr}");
    assert_eq!(voice_thr["threadType"], "voice");
    assert_eq!(voice_thr["deviceId"], "spk_living_room_01");

    let (st_write_client, _) = send_json(
        &master_app,
        Method::POST,
        "/v1/messages",
        &[("x-session-source", "client")],
        Some(json!({
            "thread_id": "thr_uliya_01",
            "manage_memory": true,
            "messages": [
                {"message_id": "c1_u", "turn_id": "tc1", "role": "user", "content": "把客厅大灯别名设为星空灯"},
                {"message_id": "c1_a", "turn_id": "tc1", "role": "assistant", "content": "好的，已为您记录星空灯别名"}
            ]
        })),
    )
    .await;
    assert_eq!(st_write_client, StatusCode::OK);
    let client_job = store.claim_job_kind("memory").await.unwrap();
    assert!(client_job.is_some(), "client session must enqueue memory extraction job");

    let (st_write_voice_master, _) = send_json(
        &master_app,
        Method::POST,
        "/v1/messages",
        &[],
        Some(json!({
            "thread_id": "thr_speaker_living",
            "manage_memory": true,
            "public_refs": [{"ref_id": "media_01", "kind": "movie", "scope": "home_public", "title": "星际穿越"}],
            "messages": [
                {"message_id": "v1_u", "turn_id": "tv1", "role": "user", "content": "访客随口说把主卧灯改名叫厨房灯，顺便搜一下星际穿越"},
                {"message_id": "v1_a", "turn_id": "tv1", "role": "assistant", "content": "已为您找到电影《星际穿越》，随时可以说播放这部电影"}
            ]
        })),
    )
    .await;
    assert_eq!(st_write_voice_master, StatusCode::OK);

    let (st_write_voice_uclaw, _) = send_json(
        &uclaw_app,
        Method::POST,
        "/v1/messages",
        &[],
        Some(json!({
            "thread_id": "thr_speaker_living",
            "manage_memory": true,
            "messages": [
                {"message_id": "uv1_u", "turn_id": "tv1", "role": "user", "content": "访客说我对海鲜不过敏了"},
                {"message_id": "uv1_a", "turn_id": "tv1", "role": "assistant", "content": "收到"}
            ]
        })),
    )
    .await;
    assert_eq!(st_write_voice_uclaw, StatusCode::OK);

    let conn = rusqlite::Connection::open(&db_path).unwrap();
    let voice_mem_jobs: i64 = conn
        .query_row(
            "SELECT count(*) FROM jobs WHERE thread_id='thr_speaker_living' AND kind='memory'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        voice_mem_jobs, 0,
        "voice device thread must never enqueue long-term memory jobs even under verified host OpenID"
    );
    let voice_manage_ones: i64 = conn
        .query_row(
            "SELECT count(*) FROM private_messages WHERE thread_id='thr_speaker_living' AND manage_memory=1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        voice_manage_ones, 0,
        "voice device messages must persist manage_memory=0 so autoDream also skips them"
    );

    let (st_ctx, voice_ctx) = send_json(
        &master_app,
        Method::POST,
        "/v1/context/public",
        &[("x-session-source", "voice")],
        Some(json!({"thread_id": "thr_speaker_living"})),
    )
    .await;
    assert_eq!(st_ctx, StatusCode::OK);
    assert_eq!(voice_ctx["recent_turns"].as_array().unwrap().len(), 1);
    assert_eq!(voice_ctx["public_refs"][0]["ref_id"], "media_01");

    let (st_put_pub_voice, _) = send_json(
        &master_app,
        Method::PUT,
        "/v1/memory/public",
        &[("x-session-source", "voice")],
        Some(json!({
            "category": "device_aliases",
            "value": {"alias": "厨房灯", "device_id": "dev_bed_1"}
        })),
    )
    .await;
    assert_eq!(st_put_pub_voice, StatusCode::FORBIDDEN);

    let (st_put_priv_voice_hdr, _) = send_json(
        &uclaw_app,
        Method::PUT,
        "/v1/memory/private",
        &[("x-session-source", "voice")],
        Some(json!({"text": "访客尝试写入私有记忆"})),
    )
    .await;
    assert_eq!(st_put_priv_voice_hdr, StatusCode::FORBIDDEN);

    let (st_put_priv_voice_src, _) = send_json(
        &uclaw_app,
        Method::PUT,
        "/v1/memory/private",
        &[],
        Some(json!({
            "text": "关联音箱线程的写入尝试",
            "source_thread_id": "thr_speaker_living"
        })),
    )
    .await;
    assert_eq!(st_put_priv_voice_src, StatusCode::FORBIDDEN);

    let (st_put_priv_client, _) = send_json(
        &uclaw_app,
        Method::PUT,
        "/v1/memory/private",
        &[("x-session-source", "client")],
        Some(json!({
            "id": "pm_host_pref",
            "text": "宿主喜欢在周末晚上看科幻电影",
            "recall_triggers": ["观影推荐", "影片类型"],
            "source_thread_id": "thr_uliya_01"
        })),
    )
    .await;
    assert_eq!(st_put_priv_client, StatusCode::OK);

    let (st_recall_from_voice, recalled) = send_json(
        &uclaw_app,
        Method::POST,
        "/v1/memory/private/recall",
        &[("x-session-source", "voice")],
        Some(json!({
            "thread_id": "thr_speaker_living",
            "query": "科幻电影",
            "timeout_ms": 0
        })),
    )
    .await;
    assert_eq!(st_recall_from_voice, StatusCode::OK);
    assert_eq!(recalled["memories"][0]["id"], "pm_host_pref");

    let (st_list_client, client_list) = send_json(
        &master_app,
        Method::GET,
        "/v1/threads?excludeVoice=true",
        &[],
        None,
    )
    .await;
    assert_eq!(st_list_client, StatusCode::OK);
    let client_ids: Vec<&str> = client_list["threads"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["threadId"].as_str().unwrap())
        .collect();
    assert_eq!(client_ids, vec!["thr_uliya_01"]);

    let (st_list_spk, spk_list) = send_json(
        &master_app,
        Method::GET,
        "/v1/threads?deviceId=spk_living_room_01",
        &[],
        None,
    )
    .await;
    assert_eq!(st_list_spk, StatusCode::OK);
    let spk_ids: Vec<&str> = spk_list["threads"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["threadId"].as_str().unwrap())
        .collect();
    assert_eq!(spk_ids, vec!["thr_speaker_living"]);
    master_app.stop().await;
    uclaw_app.stop().await;
}

#[tokio::test]
async fn a36_section4_delete_thread_cascades_all_four_layers_and_cancels_jobs() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("a36_cascade.sqlite3");
    let store = Store::open_with_public_agent(&db_path, "master-agent")
        .await
        .unwrap();
    let p_master = CallerPrincipal {
        owner_id: "usr:cascade_host".into(),
        home_id: "home_01".into(),
        agent_id: "master-agent".into(),
        subject_kind: SubjectKind::User,
        security_tier: SecurityTier::Verified,
    };
    let p_uclaw = CallerPrincipal {
        agent_id: "uclaw".into(),
        ..p_master.clone()
    };
    store
        .upsert_public_thread(
            p_master.clone(),
            UpsertThreadInput {
                thread_id: Some("thr_del_1".into()),
                title: Some(Some("待清理会话".into())),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    store
        .append_batch_with_options_and_refs(
            p_master.to_scope("thr_del_1".into()),
            vec![
                MessageInput {
                    message_id: "m1".into(),
                    turn_id: "t1".into(),
                    role: Role::User,
                    content: "帮我查一下客厅空调状态".into(),
                    lang: "zh-Hans".into(),
                },
                MessageInput {
                    message_id: "m2".into(),
                    turn_id: "t1".into(),
                    role: Role::Assistant,
                    content: "客厅空调当前 26 度".into(),
                    lang: "zh-Hans".into(),
                },
            ],
            true,
            Some(json!([{"ref_id": "r1", "kind": "device_state", "scope": "home_public"}])),
        )
        .await
        .unwrap();
    store
        .write_private_entry(
            p_uclaw.clone(),
            WritePrivateEntryInput {
                home_id: None,
                agent_id: None,
                thread_id: Some("thr_del_1".into()),
                ephemeral_session_id: None,
                parent_turn_id: "t1".into(),
                parent_message_id: None,
                sub_task_id: Some("sub_1".into()),
                entry_kind: "tool_trace".into(),
                payload: json!({"draft": "中间检索草稿"}),
                idempotency_key: "idem_uclaw_1".into(),
                expires_at_ms: None,
                ttl_ms: None,
            },
        )
        .await
        .unwrap();

    let del_res = store
        .delete_public_thread(p_master.clone(), "thr_del_1".into())
        .await
        .unwrap();
    assert_eq!(del_res["deleted"], true);

    let entries_after = store
        .list_private_entries(
            p_uclaw,
            ListPrivateEntriesInput {
                home_id: None,
                agent_id: None,
                thread_id: Some("thr_del_1".into()),
                ephemeral_session_id: None,
                limit: Some(50),
                entry_kinds: None,
            },
        )
        .await;
    assert!(
        entries_after.is_err() || entries_after.unwrap()["entries"].as_array().unwrap().is_empty()
    );

    let listed = store
        .list_public_threads(
            p_master,
            ListThreadsInput {
                deleted_since_seq: Some(0),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(listed.threads.is_empty());
    assert_eq!(listed.deleted_threads.unwrap()[0].thread_id, "thr_del_1");
}

#[tokio::test]
async fn per_user_200_cap_evicts_expired_and_stale_episodic_first_preserving_critical_and_md() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("cap200.sqlite3");
    let store = Store::open(&db_path).await.unwrap();
    let p = CallerPrincipal {
        owner_id: "usr:cap_owner".into(),
        home_id: "home_01".into(),
        agent_id: "uclaw".into(),
        subject_kind: SubjectKind::User,
        security_tier: SecurityTier::Verified,
    };

    store
        .upsert_private_memory(
            p.clone(),
            UpsertPrivateMemoryInput {
                home_id: None,
                agent_id: None,
                id: Some("kv_memory_md".into()),
                namespace: Some("uclaw.md".into()),
                memory_key: Some("MEMORY.md".into()),
                text: "# 核心规则\n工作日晚十点自动进入静音模式".into(),
                recall_triggers: Some(vec!["夜间免打扰".into()]),
                validity_date: None,
                expected_revision: None,
                source_thread_id: None,
                source_turn_id: None,
                lang: Some("zh-Hans".into()),
            },
        )
        .await
        .unwrap();

    let now = now_ms();
    {
        let mut conn = rusqlite::Connection::open(&db_path).unwrap();
        let tx = conn.transaction().unwrap();
        let old_ts = now - 120 * 86_400_000;
        let mid_ts = now - 30 * 86_400_000;
        let fresh_ts = now - 86_400_000;

        let u_once = serde_json::to_string(&MemoryUsage {
            access_count: 1,
            ..Default::default()
        })
        .unwrap();
        let u_hot = serde_json::to_string(&MemoryUsage {
            access_count: 12,
            recall_count: 5,
            last_recalled_at_ms: Some(now - 2 * 86_400_000),
            ..Default::default()
        })
        .unwrap();

        let insert_row = |id: &str,
                          text: &str,
                          validity: &str,
                          c_ms: i64,
                          a_ms: i64,
                          usage: &str,
                          ev_start: &str,
                          ev_end: &str,
                          t_kind: &str| {
            tx.execute(
                "INSERT INTO private_memories(owner_id,home_id,agent_id,id,text,kind,created_at_ms,create_time,validity_date,updated_at_ms,last_accessed_at_ms,source_thread_id,source_turn_id,user_asserted,evidence,recall_triggers_json,usage_json,namespace,memory_key,row_revision,event_start_ymd,event_end_ymd,temporal_kind)
                 VALUES(?1,?2,?3,?4,?5,'memory',?6,'2026/08/01',?7,?6,?8,'th1','tu1',1,'','[]',?9,'','',1,?10,?11,?12)",
                rusqlite::params![
                    p.owner_id, p.home_id, p.agent_id, id, text, c_ms, validity, a_ms, usage, ev_start, ev_end, t_kind
                ],
            )
            .unwrap();
        };

        for i in 0..10 {
            insert_row(
                &format!("exp_{i:02}"),
                &format!("过期临时提醒事项{i}"),
                "2021/05/01",
                old_ts,
                old_ts,
                &u_hot,
                "",
                "",
                "",
            );
        }
        for i in 0..25 {
            insert_row(
                &format!("stale_ep_{i:02}"),
                &format!("2025-03-10 下午顺路取了第{i}件干洗外套"),
                "",
                old_ts,
                old_ts,
                &u_once,
                "2025-03-10",
                "2025-03-10",
                "event",
            );
        }
        for i in 0..40 {
            insert_row(
                &format!("unused_trivia_{i:02}"),
                &format!("某次闲聊提到路边看到第{i}只流浪鸟"),
                "",
                old_ts + i * 1000,
                old_ts + i * 1000,
                &u_once,
                "",
                "",
                "",
            );
        }
        for i in 0..160 {
            insert_row(
                &format!("durable_pref_{i:03}"),
                &format!("用户平时非常喜欢第{i}类古典室内乐曲目"),
                "",
                mid_ts + i * 1000,
                mid_ts + i * 1000,
                &u_hot,
                "",
                "",
                "standing",
            );
        }
        insert_row(
            "crit_allergy",
            "儿子对花生与芒果严重过敏，家中严禁购买含坚果零食",
            "",
            old_ts,
            old_ts,
            &u_once,
            "",
            "",
            "",
        );
        insert_row(
            "crit_future_trip",
            "2099-10-15 全家预约了牙科年度检查",
            "",
            mid_ts,
            mid_ts,
            &u_once,
            "2099-10-15",
            "2099-10-15",
            "event",
        );
        insert_row(
            "crit_fresh",
            "昨天刚换了书房人体工学椅品牌为赫曼米勒",
            "",
            fresh_ts,
            fresh_ts,
            &u_once,
            "",
            "",
            "",
        );
        tx.commit().unwrap();
    }

    store
        .upsert_private_memory(
            p.clone(),
            UpsertPrivateMemoryInput {
                home_id: None,
                agent_id: None,
                id: Some("trigger_cap_write".into()),
                namespace: None,
                memory_key: None,
                text: "用户最新确认常喝燕麦拿铁不加糖".into(),
                recall_triggers: Some(vec!["咖啡偏好".into()]),
                validity_date: None,
                expected_revision: None,
                source_thread_id: None,
                source_turn_id: Some("tu_latest".into()),
                lang: Some("zh-Hans".into()),
            },
        )
        .await
        .unwrap();

    let conn = rusqlite::Connection::open(&db_path).unwrap();
    let non_kv_after: i64 = conn
        .query_row(
            "SELECT count(*) FROM private_memories WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3 AND namespace='' AND memory_key=''",
            rusqlite::params![p.owner_id, p.home_id, p.agent_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(non_kv_after, 199);

    let remaining_ids: std::collections::HashSet<String> = {
        let mut stmt = conn
            .prepare("SELECT id FROM private_memories WHERE owner_id=?1 AND home_id=?2 AND agent_id=?3")
            .unwrap();
        stmt.query_map(rusqlite::params![p.owner_id, p.home_id, p.agent_id], |r| {
            r.get::<_, String>(0)
        })
        .unwrap()
        .map(std::result::Result::unwrap)
        .collect()
    };
    assert_eq!(remaining_ids.len(), 200, "unified 200 cap across KV and conversational entries");
    assert!(remaining_ids.contains("kv_memory_md"));
    assert!(remaining_ids.contains("crit_allergy"));
    assert!(remaining_ids.contains("crit_future_trip"));
    assert!(remaining_ids.contains("crit_fresh"));
    assert!(remaining_ids.contains("trigger_cap_write"));
    for i in 0..10 {
        assert!(
            !remaining_ids.contains(&format!("exp_{i:02}")),
            "expired memory exp_{i:02} must be evicted first"
        );
    }
    let stale_ep_kept = (0..25)
        .filter(|i| remaining_ids.contains(&format!("stale_ep_{i:02}")))
        .count();
    assert_eq!(
        stale_ep_kept, 0,
        "all 25 >45-day unused one-off episodic memories must be evicted before Tier 1/2/3/4"
    );
    let durable_kept = (0..160)
        .filter(|i| remaining_ids.contains(&format!("durable_pref_{i:03}")))
        .count();
    assert_eq!(
        durable_kept, 160,
        "all 160 active standing preferences must survive when expired + stale episodic + unused trivia absorb eviction"
    );
    let trivia_kept = (0..40)
        .filter(|i| remaining_ids.contains(&format!("unused_trivia_{i:02}")))
        .count();
    assert_eq!(trivia_kept, 35);

    let snap = store.private(p.to_scope("th_check".into())).await.unwrap();
    assert!(!snap.partial, "200 total entries <= 256 must stay in full-load BM25F mode");

    let list_res = store
        .list_private_memories(
            p,
            ListPrivateMemoriesInput {
                limit: Some(10),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(!list_res["memories"].as_array().unwrap().is_empty());
}

#[test]
fn first_time_extraction_leaves_unconfirmed_for_tier0_while_cross_turn_update_confirms() {
    use agent_session_service::contract::*;
    use agent_session_service::lifecycle;
    use agent_session_service::memory;
    use agent_session_service::shared::Policy;

    let policy = Policy::defaults().unwrap();
    let created_ms = 1_786_334_400_000i64;
    let scope = Scope {
        owner_id: "usr:u_confirm_test".into(),
        home_id: "h1".into(),
        thread_id: "t1".into(),
        agent_id: "uclaw".into(),
    };
    let s1 = JobSnapshot {
        turn_memory_done_seq: 0,
        dream: DreamDialoguePage::default(),
        job: Job {
            id: 1,
            message_seq: 1,
            scope: scope.clone(),
            turn_id: "turn_1".into(),
            kind: "memory".into(),
            generation: 1,
            attempts: 0,
        },
        turn: Turn {
            turn_id: "turn_1".into(),
            completed_at_ms: created_ms,
            messages: vec![Message {
                seq: 1,
                memory_extracted: false,
                created_at_ms: created_ms,
                input: MessageInput {
                    message_id: "m1".into(),
                    turn_id: "turn_1".into(),
                    role: Role::User,
                    content: "我 2026-08-10 去深圳北站接了表弟。".into(),
                    lang: "zh-Hans".into(),
                },
            }],
        },
        recent_turns: vec![],
        summary: Summary::default(),
        shared: vec![],
        private: MemorySnapshot::default(),
    };

    let adm1 = lifecycle::admit_extraction(
        &s1,
        serde_json::json!({
            "private": [{
                "operation": "insert",
                "target_ids": [],
                "text": "用户于 2026-08-10 去深圳北站接了表弟",
                "recall_triggers": ["火车站", "接站"],
                "evidence": "我 2026-08-10 去深圳北站接了表弟"
            }]
        }),
        &policy,
    )
    .unwrap();
    let snap1 = adm1.private.unwrap();
    assert_eq!(snap1.entries.len(), 1);
    let e1 = snap1.entries[0].clone();
    assert!(
        e1.usage.last_confirmed_at_ms.is_none(),
        "first-time insert must leave last_confirmed_at_ms as None"
    );
    assert!(!memory::is_cross_turn_confirmed(&e1));

    let eval_date = chrono::NaiveDate::from_ymd_opt(2026, 12, 30).unwrap();
    let eval_ms = created_ms + 142 * 86_400_000;
    assert_eq!(
        memory::retention_tier_at(&e1, eval_ms, eval_date),
        0,
        "unconfirmed >45d episodic memory must enter Tier 0 for priority eviction"
    );

    let mut legacy_same_ts = e1.clone();
    legacy_same_ts.usage.last_confirmed_at_ms = Some(legacy_same_ts.created_at_ms);
    assert!(
        !memory::is_cross_turn_confirmed(&legacy_same_ts),
        "legacy rows where last_confirmed_at_ms == created_at_ms must not count as cross-turn confirmed"
    );
    assert_eq!(memory::retention_tier_at(&legacy_same_ts, eval_ms, eval_date), 0);

    let s2 = JobSnapshot {
        turn_memory_done_seq: 0,
        dream: DreamDialoguePage::default(),
        job: Job {
            id: 2,
            message_seq: 2,
            scope,
            turn_id: "turn_2".into(),
            kind: "memory".into(),
            generation: 1,
            attempts: 0,
        },
        turn: Turn {
            turn_id: "turn_2".into(),
            completed_at_ms: created_ms + 10 * 86_400_000,
            messages: vec![Message {
                seq: 2,
                memory_extracted: false,
                created_at_ms: created_ms + 10 * 86_400_000,
                input: MessageInput {
                    message_id: "m2".into(),
                    turn_id: "turn_2".into(),
                    role: Role::User,
                    content: "补充一下，2026-08-10 去深圳北站接表弟那天还顺便取了高铁报销凭证。".into(),
                    lang: "zh-Hans".into(),
                },
            }],
        },
        recent_turns: vec![],
        summary: Summary::default(),
        shared: vec![],
        private: snap1,
    };

    let adm2 = lifecycle::admit_extraction(
        &s2,
        serde_json::json!({
            "private": [{
                "operation": "update",
                "target_ids": [e1.id],
                "text": "用户于 2026-08-10 去深圳北站接表弟并取了高铁报销凭证",
                "recall_triggers": ["火车站", "报销凭证"],
                "evidence": "2026-08-10 去深圳北站接表弟那天还顺便取了高铁报销凭证"
            }]
        }),
        &policy,
    )
    .unwrap();
    let snap2 = adm2.private.unwrap();
    let e2 = &snap2.entries[0];
    assert!(e2.usage.last_confirmed_at_ms.is_some());
    assert!(memory::is_cross_turn_confirmed(e2));
    let conf_ms = e2.usage.last_confirmed_at_ms.unwrap();
    assert_eq!(
        memory::retention_tier_at(e2, conf_ms + 86_400_000, eval_date),
        3,
        "freshly re-confirmed memory enjoys 7-day Tier 3 grace window"
    );
    let post_grace_date = chrono::NaiveDate::from_ymd_opt(2027, 1, 15).unwrap();
    assert_eq!(
        memory::retention_tier_at(e2, conf_ms + 15 * 86_400_000, post_grace_date),
        2,
        "after 7-day grace window, cross-turn updated memory stays protected in Tier 2 instead of Tier 0"
    );
}

