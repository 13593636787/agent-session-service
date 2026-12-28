use agent_session_service::{
    api::ApiState,
    config::{AgentSocket, Config},
    contract::{
        MaintenanceUpdate, MessageInput, Role, Scope, Summary, DEFAULT_PUBLIC_AGENT,
        NOTE_REFINED_BYTES, WINDOW_BYTES,
    },
    error::Result,
    lifecycle::{Maintenance, MaintenanceConfig},
    model::Model,
    recall::{Recall, RecallConfig},
    server::{self, SocketGuard},
    shared::Policy,
    store::Store,
};
use async_trait::async_trait;
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
    sync::Notify,
    task::JoinHandle,
};
use tokio_util::sync::CancellationToken;

struct ScriptedModel {
    replies: Mutex<VecDeque<(&'static str, Result<Value>)>>,
    calls: Mutex<Vec<(String, Value)>>,
}

impl ScriptedModel {
    fn new(replies: Vec<(&'static str, Result<Value>)>) -> Arc<Self> {
        Arc::new(Self {
            replies: Mutex::new(replies.into()),
            calls: Mutex::new(Vec::new()),
        })
    }

    fn recorded_tasks(&self) -> Vec<String> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .map(|(t, _)| t.clone())
            .collect()
    }
}

#[async_trait]
impl Model for ScriptedModel {
    async fn complete(&self, task: &str, input: Value, _: Duration) -> Result<Value> {
        self.calls.lock().unwrap().push((task.to_owned(), input));
        let (expected, out) = self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| panic!("unexpected model call for task={task}"));
        assert_eq!(task, expected);
        out
    }
}

struct Running {
    path: PathBuf,
    cancel: CancellationToken,
    task: JoinHandle<Result<()>>,
    _guard: SocketGuard,
}

impl Running {
    async fn start(dir: &Path, store: Store, agent: &str, public_writer: bool) -> Self {
        let path = dir.join(format!("{agent}.sock"));
        let (listener, guard) = server::bind(&path).await.unwrap();
        let state = ApiState {
            store: store.clone(),
            recall: Arc::new(
                Recall::new(store, ScriptedModel::new(vec![]), RecallConfig::default()).unwrap(),
            ),
            caller: AgentSocket {
                agent_id: agent.into(),
                socket_path: path.clone(),
                allowed_uids: vec![std::fs::metadata("/proc/self").unwrap().uid()],
                public_writer,
                admin: false,
            },
            wake: Arc::new(Notify::new()),
            request_timeout: Duration::from_secs(5),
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

async fn send_json(
    socket: &Path,
    method: &str,
    uri: &str,
    headers: &[(&str, &str)],
    body: Option<Value>,
) -> (u16, Value) {
    let mut stream = UnixStream::connect(socket).await.unwrap();
    let payload = body.as_ref().map(|v| v.to_string()).unwrap_or_default();
    let mut req = format!(
        "{method} {uri} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Length: {}\r\n",
        payload.len()
    );
    if body.is_some() {
        req.push_str("Content-Type: application/json\r\n");
    }
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes()).await.unwrap();
    stream.write_all(payload.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.unwrap();
    let text = String::from_utf8(raw).unwrap();
    let (head, body_str) = text.split_once("\r\n\r\n").unwrap();
    let status: u16 = head
        .lines()
        .next()
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let parsed = serde_json::from_str(body_str).unwrap_or_else(|_| json!({}));
    (status, parsed)
}

fn scope(owner: &str, home: &str, thread: &str, agent: &str) -> Scope {
    Scope {
        owner_id: owner.into(),
        home_id: home.into(),
        thread_id: thread.into(),
        agent_id: agent.into(),
    }
}

fn msg(turn: &str, id: &str, ordinal: u32, role: Role, content: &str) -> MessageInput {
    MessageInput {
        message_id: id.into(),
        turn_id: turn.into(),
        ordinal,
        role,
        content: content.into(),
        lang: "zh-Hans".into(),
    }
}

#[test]
fn summary_config_defaults_custom_values_and_bounds_validation() {
    let example = include_str!("../config/service.example.toml");
    let parsed = Config::parse(example).unwrap();
    assert!(parsed.maintenance.summary_enabled);
    assert_eq!(parsed.maintenance.summary_max_bytes, WINDOW_BYTES);

    let omitted = example
        .replace("summary_enabled = true\n", "")
        .replace("summary_max_bytes = 4096\n", "");
    let parsed_default = Config::parse(&omitted).unwrap();
    assert!(parsed_default.maintenance.summary_enabled);
    assert_eq!(parsed_default.maintenance.summary_max_bytes, 4096);

    let custom = example
        .replace("summary_enabled = true", "summary_enabled = false")
        .replace("summary_max_bytes = 4096", "summary_max_bytes = 2048");
    let parsed_custom = Config::parse(&custom).unwrap();
    assert!(!parsed_custom.maintenance.summary_enabled);
    assert_eq!(parsed_custom.maintenance.summary_max_bytes, 2048);

    let too_small = example.replace("summary_max_bytes = 4096", "summary_max_bytes = 512");
    assert!(Config::parse(&too_small).is_err());

    let too_large = example.replace("summary_max_bytes = 4096", "summary_max_bytes = 131072");
    assert!(Config::parse(&too_large).is_err());
}

#[tokio::test]
async fn summary_disabled_skips_enqueue_claim_and_processing() {
    let store = Store::open(":memory:")
        .await
        .unwrap()
        .with_summary_enabled(false);
    let s = scope("u1", "h1", "t1", DEFAULT_PUBLIC_AGENT);
    store
        .append(s.clone(), msg("turn1", "m1", 0, Role::User, "周六去公园野餐"))
        .await
        .unwrap();
    store
        .append(
            s.clone(),
            msg("turn1", "m2", 1, Role::Assistant, "好的，祝你周末愉快"),
        )
        .await
        .unwrap();

    assert!(store.claim_job_kind("summary").await.unwrap().is_none());
    let mem_job = store.claim_job_kind("memory").await.unwrap();
    assert!(mem_job.is_some());

    let model = ScriptedModel::new(vec![]);
    let worker = Maintenance {
        store: store.clone(),
        model: model.clone(),
        policy: Arc::new(Policy::defaults().unwrap()),
        config: MaintenanceConfig {
            summary_enabled: false,
            ..Default::default()
        },
        wake: Arc::new(Notify::new()),
    };
    let mut fake_summary = mem_job.unwrap();
    fake_summary.job.kind = "summary".into();
    let update = worker.process(&fake_summary).await.unwrap();
    assert!(update.summary.is_none());
    assert!(model.recorded_tasks().is_empty());
}

#[tokio::test]
async fn dynamic_summary_max_bytes_triggers_compression_at_configured_threshold() {
    let custom_cap = 1200usize;
    let store = Store::open(":memory:")
        .await
        .unwrap()
        .with_summary_enabled(true)
        .with_summary_max_bytes(custom_cap);
    let model = ScriptedModel::new(vec![
        ("note_compress", Ok(json!("用户计划周六上午前往西湖散步并预订茶馆。"))),
        (
            "note_refine",
            Ok(json!({"has_value": true, "refined_dialogue": "用户补充周日改去植物园。"})),
        ),
    ]);
    let worker = Maintenance {
        store: store.clone(),
        model: model.clone(),
        policy: Arc::new(Policy::defaults().unwrap()),
        config: MaintenanceConfig {
            summary_enabled: true,
            summary_max_bytes: custom_cap,
            ..Default::default()
        },
        wake: Arc::new(Notify::new()),
    };
    let recall = Recall::new(store.clone(), model.clone(), RecallConfig::default()).unwrap();
    let s = scope("u1", "h1", "t-cap", DEFAULT_PUBLIC_AGENT);
    let ctx_before = recall.public_context(s.clone()).await.unwrap();
    assert_eq!(ctx_before["summary_compression_threshold_bytes"], custom_cap);
    assert_eq!(
        ctx_before["summary_max_bytes"],
        custom_cap + NOTE_REFINED_BYTES + 1
    );

    store
        .append(s.clone(), msg("t1", "m1", 0, Role::User, "周日改去植物园"))
        .await
        .unwrap();
    store
        .append(s.clone(), msg("t1", "m2", 1, Role::Assistant, "记下了"))
        .await
        .unwrap();
    let mut job = store.claim_job_kind("summary").await.unwrap().unwrap();
    job.summary = Summary {
        text: "用户周六去西湖散步并预订茶馆。".repeat(30),
        document: Default::default(),
        through_seq: 0,
        revision: 0,
        updated_at_ms: 1,
    };
    assert!(job.summary.text.len() > custom_cap);
    assert!(job.summary.text.len() < WINDOW_BYTES);

    let update = worker.process(&job).await.unwrap();
    let committed = update.summary.clone().unwrap();
    assert_eq!(committed.document.compression_count, 1);
    assert!(committed.text.len() <= custom_cap + NOTE_REFINED_BYTES + 1);
    assert_eq!(model.recorded_tasks(), vec!["note_compress", "note_refine"]);
    let compress_max = model.calls.lock().unwrap()[0].1["max_bytes"]
        .as_u64()
        .unwrap();
    assert!(compress_max < 1000);
    store.finish_job(job, update).await.unwrap();
    let saved = store.summary(s).await.unwrap();
    assert_eq!(saved.document.compression_count, 1);
}

#[tokio::test]
async fn unified_public_first_private_fallback_works_for_all_agents_and_master_dream() {
    let store = Store::open(":memory:")
        .await
        .unwrap()
        .with_dream_min_interval_ms(0);
    let model = ScriptedModel::new(vec![
        (
            "extract_public_memory",
            Ok(json!({
                "shared": [{
                    "operation": "insert",
                    "category": "device_aliases",
                    "id": "",
                    "value": {"alias": "宝宝房", "map": "次卧"},
                    "evidence": "把次卧叫做宝宝房"
                }]
            })),
        ),
        (
            "extract_private_memory",
            Ok(json!({
                "private": [{
                    "operation": "insert",
                    "target_ids": [],
                    "text": "用户每周二晚上参加木工课",
                    "recall_triggers": ["兴趣", "手工", "周二日程"],
                    "validity_date": "",
                    "evidence": "我每周二晚上去上木工课"
                }]
            })),
        ),
        ("extract_public_memory", Ok(json!({"shared": []}))),
        (
            "extract_private_memory",
            Ok(json!({
                "private": [{
                    "operation": "insert",
                    "target_ids": [],
                    "text": "用户个人对乡村音乐不太感兴趣",
                    "recall_triggers": ["口味", "品味"],
                    "validity_date": "",
                    "evidence": "以后音箱别只放摇滚，其实我最喜欢收集老式黑胶唱片"
                }]
            })),
        ),
    ]);
    let worker = Maintenance {
        store: store.clone(),
        model: model.clone(),
        policy: Arc::new(Policy::defaults().unwrap()),
        config: MaintenanceConfig::default(),
        wake: Arc::new(Notify::new()),
    };

    let uclaw = scope("u1", "h1", "t-uclaw", "uclaw");
    store
        .append(
            uclaw.clone(),
            msg("u1", "m-u1", 0, Role::User, "把次卧叫做宝宝房"),
        )
        .await
        .unwrap();
    let job1 = store.claim_job_kind("memory").await.unwrap().unwrap();
    let upd1 = worker.process(&job1).await.unwrap();
    assert_eq!(upd1.shared.len(), 1);
    assert!(upd1.private.is_none());
    store.finish_job(job1, upd1).await.unwrap();
    let shared_after = store.shared(uclaw.clone()).await.unwrap();
    assert_eq!(shared_after.len(), 1);
    assert_eq!(shared_after[0].category, "device_aliases");
    assert!(store.private(uclaw.clone()).await.unwrap().entries.is_empty());

    let master = scope("u1", "h1", "t-master", DEFAULT_PUBLIC_AGENT);
    store
        .append(
            master.clone(),
            msg("m1", "m-m1", 0, Role::User, "我每周二晚上去上木工课"),
        )
        .await
        .unwrap();
    let job2 = store.claim_job_kind("memory").await.unwrap().unwrap();
    let upd2 = worker.process(&job2).await.unwrap();
    assert!(upd2.shared.is_empty());
    assert!(upd2.private.is_some());
    store.finish_job(job2, upd2).await.unwrap();
    assert_eq!(
        store.private(master.clone()).await.unwrap().entries.len(),
        1
    );
    assert!(store.private(uclaw.clone()).await.unwrap().entries.is_empty());

    store
        .append(
            master.clone(),
            msg(
                "m2",
                "m-m2",
                0,
                Role::User,
                "以后音箱别只放摇滚，其实我最喜欢收集老式黑胶唱片",
            ),
        )
        .await
        .unwrap();
    let job3 = store.claim_job_kind("memory").await.unwrap().unwrap();
    let upd3 = worker.process(&job3).await.unwrap();
    assert!(upd3.shared.is_empty());
    assert!(upd3.private.is_some());
    store.finish_job(job3, upd3).await.unwrap();
    assert_eq!(
        store.private(master.clone()).await.unwrap().entries.len(),
        2
    );
    assert_eq!(
        model.recorded_tasks(),
        vec![
            "extract_public_memory",
            "extract_private_memory",
            "extract_public_memory",
            "extract_private_memory",
        ]
    );

    let dream_model = ScriptedModel::new(vec![
        (
            "extract_private_memory",
            Ok(json!({"private":[{"operation":"insert","target_ids":[],"text":"事实三","recall_triggers":["条目三"],"validity_date":"","evidence":"记一下事实三"}]})),
        ),
        (
            "extract_private_memory",
            Ok(json!({"private":[{"operation":"insert","target_ids":[],"text":"事实四","recall_triggers":["条目四"],"validity_date":"","evidence":"记一下事实四"}]})),
        ),
        (
            "extract_private_memory",
            Ok(json!({"private":[{"operation":"insert","target_ids":[],"text":"事实五","recall_triggers":["条目五"],"validity_date":"","evidence":"记一下事实五"}]})),
        ),
        (
            "dream_consolidate",
            Ok(json!({"triggers":[],"merges":[],"deletes":[]})),
        ),
    ]);
    let dream_worker = Maintenance {
        store: store.clone(),
        model: dream_model.clone(),
        policy: Arc::new(Policy::defaults().unwrap()),
        config: MaintenanceConfig::default(),
        wake: Arc::new(Notify::new()),
    };
    for (idx, text) in ["记一下事实三", "记一下事实四", "记一下事实五"]
        .into_iter()
        .enumerate()
    {
        store
            .append(
                master.clone(),
                msg(&format!("md{idx}"), &format!("m-md{idx}"), 0, Role::User, text),
            )
            .await
            .unwrap();
        let j = store.claim_job_kind("memory").await.unwrap().unwrap();
        let u = dream_worker.process(&j).await.unwrap();
        store.finish_job(j, u).await.unwrap();
    }
    let dream_job = store.claim_job_kind("dream").await.unwrap();
    assert!(
        dream_job.is_some(),
        "master-agent should automatically enqueue dream after 5 private changes"
    );
    let dream_job = dream_job.unwrap();
    assert_eq!(dream_job.job.scope.agent_id, DEFAULT_PUBLIC_AGENT);
    assert_eq!(dream_job.private.entries.len(), 5);
    let dream_upd = dream_worker.process(&dream_job).await.unwrap();
    assert!(dream_upd.dream_cursor.is_some());
    store.finish_job(dream_job, dream_upd).await.unwrap();
    assert_eq!(
        store.private(master).await.unwrap().changes_since_review,
        0
    );
}

#[tokio::test]
async fn public_memory_recall_allows_unverified_and_device_public_home_only() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("recall_tiers.sqlite"))
        .await
        .unwrap();
    let master = Running::start(dir.path(), store.clone(), DEFAULT_PUBLIC_AGENT, true).await;
    let ha = Running::start(dir.path(), store.clone(), "ha_agent", false).await;

    let verified_h1 = [
        ("x-subject-kind", "user"),
        ("x-speaker-verification", "verified"),
        ("x-openid", "alice"),
        ("x-home-id", "home-1"),
    ];
    let verified_h2 = [
        ("x-subject-kind", "user"),
        ("x-speaker-verification", "verified"),
        ("x-openid", "bob"),
        ("x-home-id", "home-2"),
    ];
    let unverified_h1 = [
        ("x-subject-kind", "user"),
        ("x-speaker-verification", "device_bound_unverified"),
        ("x-openid", "alice"),
        ("x-home-id", "home-1"),
    ];
    let device_pub_h1 = [
        ("x-subject-kind", "device_public"),
        ("x-speaker-verification", "public_unverified"),
        ("x-device-principal", "dev:home-1:sn-speaker-01"),
    ];

    for (category, value) in [
        ("device_aliases", json!({"alias": "宝宝房", "map": "次卧"})),
        (
            "clarification_defaults",
            json!({"command": "开灯", "clarify": "打开客厅主灯"}),
        ),
        (
            "media_preferences",
            json!({"music_like": ["爵士乐"], "music_dislike": ["重金属"], "video_like": [], "video_dislike": []}),
        ),
        ("volume_preference", json!({"defaultVolumeCap": "45"})),
        ("locale_preference", json!({"locale": "en"})),
        ("reply_preferences", json!({"text": "回复简洁一些"})),
    ] {
        let (st, body) = send_json(
            &master.path,
            "PUT",
            "/v1/memory/public",
            &verified_h1,
            Some(json!({"category": category, "value": value})),
        )
        .await;
        assert_eq!(st, 200, "seed {category} failed: {body}");
    }
    let (st, _) = send_json(
        &master.path,
        "PUT",
        "/v1/memory/public",
        &verified_h2,
        Some(json!({"category": "device_aliases", "value": {"alias": "影音室", "map": "地下室"}})),
    )
    .await;
    assert_eq!(st, 200);

    let query_body = json!({
        "thread_id": "t-recall",
        "query": "打开宝宝房的灯，默认开灯，放点音乐"
    });

    let (st, v_resp) = send_json(
        &ha.path,
        "POST",
        "/v1/memory/public/recall",
        &verified_h1,
        Some(query_body.clone()),
    )
    .await;
    assert_eq!(st, 200, "verified recall failed: {v_resp}");
    assert_eq!(v_resp["media_matched"], true);
    assert_eq!(
        v_resp["memories"]["device_aliases"].as_array().unwrap().len(),
        1
    );
    assert_eq!(
        v_resp["memories"]["clarification_defaults"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        v_resp["memories"]["media_preferences"]["music_like"],
        json!(["爵士乐"])
    );
    assert_eq!(
        v_resp["memories"]["volume_preference"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        v_resp["memories"]["locale_preference"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        v_resp["memories"]["reply_preferences"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    for (label, headers) in [
        ("unverified_voice", &unverified_h1[..]),
        ("device_public", &device_pub_h1[..]),
    ] {
        for sock in [&master.path, &ha.path] {
            let (st, resp) = send_json(
                sock,
                "POST",
                "/v1/memory/public/recall",
                headers,
                Some(query_body.clone()),
            )
            .await;
            assert_eq!(st, 200, "{label} recall failed: {resp}");
            assert_eq!(resp["media_matched"], false, "{label} leaked media_matched");
            assert_eq!(
                resp["memories"]["device_aliases"][0]["alias"], "宝宝房",
                "{label} missing home alias"
            );
            assert_eq!(
                resp["memories"]["clarification_defaults"][0]["command"], "开灯",
                "{label} missing home clarification"
            );
            assert_eq!(
                resp["memories"]["media_preferences"],
                json!({"music_like":[],"music_dislike":[],"video_like":[],"video_dislike":[]}),
                "{label} leaked media_preferences"
            );
            assert_eq!(resp["memories"]["volume_preference"], json!([]));
            assert_eq!(resp["memories"]["locale_preference"], json!([]));
            assert_eq!(resp["memories"]["reply_preferences"], json!([]));
            let rev_obj = resp["revisions"].as_object().unwrap();
            assert!(!rev_obj.contains_key("media_preferences"));
            assert!(!rev_obj.contains_key("volume_preference"));
            assert!(!rev_obj.contains_key("locale_preference"));
            assert!(!rev_obj.contains_key("reply_preferences"));
        }
    }

    let (st, cross_home) = send_json(
        &ha.path,
        "POST",
        "/v1/memory/public/recall",
        &device_pub_h1,
        Some(json!({"thread_id": "t-recall", "query": "打开影音室的灯"})),
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(cross_home["memories"]["device_aliases"], json!([]));

    master.stop().await;
    ha.stop().await;
}

#[tokio::test]
async fn cross_agent_memory_jobs_in_same_home_are_serialized_but_other_homes_run_concurrently() {
    let store = Store::open(":memory:").await.unwrap();
    let s_master = scope("u1", "h1", "t1", DEFAULT_PUBLIC_AGENT);
    let s_uclaw = scope("u2", "h1", "t2", "uclaw");
    let s_other_home = scope("u3", "h2", "t3", "ha_agent");

    store
        .append(s_master, msg("m1", "id1", 0, Role::User, "把次卧叫做宝宝房"))
        .await
        .unwrap();
    store
        .append(s_uclaw, msg("m2", "id2", 0, Role::User, "把客厅灯叫做主灯"))
        .await
        .unwrap();
    store
        .append(s_other_home, msg("m3", "id3", 0, Role::User, "我住在杭州"))
        .await
        .unwrap();

    let job1 = store.claim_job_kind("memory").await.unwrap().unwrap();
    assert_eq!(job1.job.scope.home_id, "h1");

    let job2 = store.claim_job_kind("memory").await.unwrap().unwrap();
    assert_eq!(job2.job.scope.home_id, "h2");

    let blocked = store.claim_job_kind("memory").await.unwrap();
    assert!(
        blocked.is_none(),
        "second memory job in same home_id must wait while another agent runs in h1"
    );

    store
        .finish_job(job1, MaintenanceUpdate::default())
        .await
        .unwrap();
    let unblocked = store.claim_job_kind("memory").await.unwrap();
    assert!(unblocked.is_some());
    assert_eq!(unblocked.unwrap().job.scope.home_id, "h1");
}

#[tokio::test]
async fn public_stage_runs_before_private_noise_filter() {
    let store = Store::open(":memory:").await.unwrap();
    let s = scope("u1", "h1", "t-order", "uclaw");
    store
        .append(
            s.clone(),
            msg("o1", "om1", 0, Role::User, "打开客厅灯，以后默认最大音量别超过40"),
        )
        .await
        .unwrap();
    let job = store.claim_job_kind("memory").await.unwrap().unwrap();
    let model = ScriptedModel::new(vec![(
        "extract_public_memory",
        Ok(json!({
            "shared": [{
                "operation": "insert",
                "category": "volume_preference",
                "id": "",
                "value": {"defaultVolumeCap": "40"},
                "evidence": "以后默认最大音量别超过40"
            }]
        })),
    )]);
    let worker = Maintenance {
        store: store.clone(),
        model: model.clone(),
        policy: Arc::new(Policy::defaults().unwrap()),
        config: MaintenanceConfig::default(),
        wake: Arc::new(Notify::new()),
    };
    let upd = worker.process(&job).await.unwrap();
    assert_eq!(upd.shared.len(), 1);
    assert_eq!(model.recorded_tasks(), vec!["extract_public_memory"]);
}

#[tokio::test]
async fn summary_disabled_never_claims_preexisting_pending_summary_jobs() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("preexisting.sqlite");
    let s = scope("u1", "h1", "t-pre", DEFAULT_PUBLIC_AGENT);
    {
        let store_on = Store::open(&db).await.unwrap().with_summary_enabled(true);
        store_on
            .append(s.clone(), msg("p1", "pm1", 0, Role::User, "我住在苏州"))
            .await
            .unwrap();
        store_on
            .append(s, msg("p1", "pm2", 1, Role::Assistant, "已记录"))
            .await
            .unwrap();
    }
    let store_off = Store::open(&db).await.unwrap().with_summary_enabled(false);
    assert!(store_off.claim_job_kind("summary").await.unwrap().is_none());
    let mem_job = store_off.claim_job().await.unwrap().unwrap();
    assert_eq!(mem_job.job.kind, "memory");
    store_off
        .finish_job(mem_job, MaintenanceUpdate::default())
        .await
        .unwrap();
    assert!(store_off.claim_job().await.unwrap().is_none());
}
