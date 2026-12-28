use agent_session_service::{
    api::{self, ApiState},
    config::{AgentSocket, Config},
    contract::*,
    error::Result,
    lang::Lang,
    model::Model,
    private_policy::PrivatePolicy,
    recall::{Recall, RecallConfig},
    retrieval,
    rsi::{self, HarnessProfile, RsiConfig},
    store::Store,
    text_norm,
};
use async_trait::async_trait;
use axum::Router;
use serde_json::{json, Value};
use std::{
    net::SocketAddr,
    path::PathBuf,
    sync::{Arc, OnceLock},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::Mutex,
    task::JoinHandle,
};

fn test_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

struct NoopModel;

#[async_trait]
impl Model for NoopModel {
    async fn complete(&self, _task: &str, _input: Value, _budget: Duration) -> Result<Value> {
        Err(agent_session_service::error::Error::Model)
    }
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "agent_session_rsi_test_{name}_{}_{}",
        std::process::id(),
        now_ms()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn mem(id: &str, text: &str, triggers: &[&str]) -> MemoryEntry {
    MemoryEntry {
        usage: MemoryUsage::default(),
        id: id.into(),
        text: text.into(),
        kind: MemoryKind::Memory,
        created_at_ms: 1_765_000_000_000,
        create_time: "2026/12/20".into(),
        validity_date: String::new(),
        updated_at_ms: 1_765_000_000_000,
        last_accessed_at_ms: 1_765_000_000_000,
        source_thread_id: "thr".into(),
        source_turn_id: "turn".into(),
        user_asserted: true,
        evidence: String::new(),
        recall_triggers: triggers.iter().map(|s| (*s).to_owned()).collect(),
        namespace: String::new(),
        memory_key: String::new(),
        row_revision: 1,
    }
}

async fn spawn_router(dir: &std::path::Path, admin: bool) -> (SocketAddr, JoinHandle<()>) {
    let db = dir.join(if admin { "admin.sqlite" } else { "agent.sqlite" });
    let store = Store::open(&db).await.unwrap();
    let model: Arc<dyn Model> = Arc::new(NoopModel);
    let recall = Arc::new(Recall::new(store.clone(), model, RecallConfig::default()).unwrap());
    let state = ApiState {
        store,
        recall,
        caller: AgentSocket {
            agent_id: if admin { "admin".into() } else { "ha_agent".into() },
            socket_path: dir.join("sock"),
            allowed_uids: vec![1000],
            public_writer: !admin,
            admin,
        },
        wake: Arc::new(tokio::sync::Notify::new()),
        request_timeout: Duration::from_secs(5),
        model_socket: dir.join("model.sock"),
    };
    let app: Router = api::router(state);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (addr, handle)
}

async fn http_json(addr: SocketAddr, method: &str, path: &str, body: Option<Value>) -> (u16, Value) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let payload = body
        .map(|v| serde_json::to_vec(&v).unwrap())
        .unwrap_or_default();
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        payload.len()
    );
    stream.write_all(req.as_bytes()).await.unwrap();
    if !payload.is_empty() {
        stream.write_all(&payload).await.unwrap();
    }
    let mut resp = Vec::new();
    stream.read_to_end(&mut resp).await.unwrap();
    let text = String::from_utf8_lossy(&resp);
    let (head, body_str) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let status = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    let parsed = serde_json::from_str(body_str).unwrap_or_else(|_| json!({"raw": body_str}));
    (status, parsed)
}

#[tokio::test]
async fn switch_off_parity_and_legacy_config_compatibility() {
    let _guard = test_lock().lock().await;
    rsi::disable();

    let legacy_toml = r#"
database_path = "/tmp/legacy_no_rsi.sqlite"

[[agents]]
agent_id = "master"
socket_path = "/tmp/legacy_master.sock"
allowed_uids = [1000]
public_writer = true

[model]
socket_path = "/tmp/legacy_model.sock"
endpoint = "/v1/chat/completions"
model = "Qwen3.5-4B-llm"
max_response_bytes = 65536
"#;
    let cfg: Config = toml::from_str(legacy_toml).unwrap();
    assert!(!cfg.rsi.enabled);
    cfg.validate().unwrap();
    assert!(!rsi::is_enabled());
    assert!(rsi::active_profile().is_none());

    let entries = vec![
        mem(
            "m_allergy",
            "妈妈对虾蟹贝类海鲜严重过敏，聚餐一定不能点海鲜",
            &["海鲜过敏", "饮食忌口", "妈妈聚餐"],
        ),
        mem(
            "m_distractor",
            "家庭装修踩坑雷区备忘：阳台地漏必须做防臭弯",
            &["装修雷区", "阳台地漏", "避坑"],
        ),
    ];
    let now = 1_765_440_000_000;
    let (off_items, off_trace) = retrieval::rank_fallback_with_context_trace_for_lang(
        "妈妈海鲜过敏吗",
        None,
        &entries,
        now,
        3,
        Some(Lang::ZhHans),
    );
    let off_tokens = text_norm::bm25_tokens("family router setup guide", Some(Lang::En));

    let dir = temp_dir("parity_e0");
    let rsi_cfg = RsiConfig {
        enabled: true,
        state_dir: dir.clone(),
        ..RsiConfig::default()
    };
    rsi::init(&rsi_cfg).unwrap();
    assert!(rsi::is_enabled());

    let (e0_items, e0_trace) = retrieval::rank_fallback_with_context_trace_for_lang(
        "妈妈海鲜过敏吗",
        None,
        &entries,
        now,
        3,
        Some(Lang::ZhHans),
    );
    let e0_tokens = text_norm::bm25_tokens("family router setup guide", Some(Lang::En));
    assert_eq!(off_items, e0_items);
    assert_eq!(off_trace.branch, e0_trace.branch);
    assert_eq!(off_tokens, e0_tokens);

    rsi::disable();
    assert!(!rsi::is_enabled());
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn bounds_and_safety_kernel_reject_invalid_profiles() {
    let _guard = test_lock().lock().await;
    rsi::disable();

    assert!(HarnessProfile::parse_json(r#"{"version":"E1","retrieval":{"k1":1.5}}"#).is_err());
    assert!(HarnessProfile::parse_json(r#"{"version":"E1","dream":{"max_candidates":20}}"#).is_err());
    assert!(
        HarnessProfile::parse_json(r#"{"version":"E1","prompt_overlay":{"task_prompt_files":{}}}"#)
            .is_err()
    );

    let mut bad_ver = HarnessProfile::baseline();
    bad_ver.version = "..".into();
    assert!(bad_ver.normalize_and_validate().is_err());

    let mut bad_cred = HarnessProfile::baseline();
    bad_cred
        .prefilter_overlay
        .extra_private_no_info_phrases
        .push("路由器密码".into());
    assert!(bad_cred.normalize_and_validate().is_err());

    let mut bad_bare_secret = HarnessProfile::baseline();
    bad_bare_secret
        .prefilter_overlay
        .extra_private_no_info_phrases
        .push("sk-live12345".into());
    assert!(bad_bare_secret.normalize_and_validate().is_err());

    let mut bad_dos_text = HarnessProfile::baseline();
    bad_dos_text.text_overlay.extra_zh_recall_fillers.push("我的".into());
    assert!(bad_dos_text.normalize_and_validate().is_err());

    let mut bad_dos_pub = HarnessProfile::baseline();
    bad_dos_pub
        .prefilter_overlay
        .extra_public_eligible_phrases
        .insert("device_aliases".into(), vec!["the".into()]);
    assert!(bad_dos_pub.normalize_and_validate().is_err());

    let mut bad_dos_priv = HarnessProfile::baseline();
    bad_dos_priv
        .prefilter_overlay
        .extra_private_no_info_phrases
        .push("下雨".into());
    assert!(bad_dos_priv.normalize_and_validate().is_err());

    let mut bad_cat = HarnessProfile::baseline();
    bad_cat
        .prefilter_overlay
        .extra_public_eligible_phrases
        .insert("unknown_category".into(), vec!["test phrase".into()]);
    assert!(bad_cat.normalize_and_validate().is_err());

    let mut bad_schema = HarnessProfile::baseline();
    bad_schema.schema_version = 999;
    assert!(bad_schema.normalize_and_validate().is_err());

    let mut too_many = HarnessProfile::baseline();
    for i in 0..65 {
        too_many
            .prefilter_overlay
            .extra_private_no_info_phrases
            .push(format!("slang phrase number {i}"));
    }
    assert!(too_many.normalize_and_validate().is_err());
}

#[tokio::test]
async fn fts5_write_index_is_immune_to_rsi_extra_latin_stops() {
    let _guard = test_lock().lock().await;
    let dir = temp_dir("fts5_immune");
    let rsi_cfg = RsiConfig {
        enabled: true,
        state_dir: dir.clone(),
        ..RsiConfig::default()
    };
    rsi::init(&rsi_cfg).unwrap();

    let mut prof = HarnessProfile::baseline();
    prof.version = "E1_stop_test".into();
    prof.text_overlay.extra_latin_stops.push("router".into());
    rsi::swap_active_profile(prof).unwrap();

    let bm25 = text_norm::bm25_tokens("router passwordless config", Some(Lang::En));
    assert!(!bm25.iter().any(|t| t == "router"));

    let fts = text_norm::fts_tokens("router passwordless config", Some(Lang::En), 64);
    assert!(
        fts.iter().any(|t| t == "router"),
        "fts_tokens must ignore RSI extra_latin_stops to prevent permanent FTS5 index poisoning"
    );

    rsi::disable();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn shadow_hotswap_multistep_rollback_and_metrics_work_end_to_end() {
    let _guard = test_lock().lock().await;
    let dir = temp_dir("e2e_l2_flywheel");
    let rsi_cfg = RsiConfig {
        enabled: true,
        state_dir: dir.clone(),
        shadow_sample_rate: 1.0,
        allow_admin_hot_swap: true,
        ..RsiConfig::default()
    };
    rsi::init(&rsi_cfg).unwrap();

    let (agent_addr, agent_task) = spawn_router(&dir, false).await;
    let (st, _) = http_json(agent_addr, "GET", "/v1/admin/rsi/status", None).await;
    assert_eq!(st, 404);
    agent_task.abort();

    let (admin_addr, admin_task) = spawn_router(&dir, true).await;
    let (st_removed, _) = http_json(
        admin_addr,
        "POST",
        "/v1/admin/rsi/prompt",
        Some(json!({"filename": "x.md", "content": "removed"})),
    )
    .await;
    assert!(matches!(st_removed, 403 | 404));

    let mut e1 = HarnessProfile::baseline();
    e1.version = "E1_filler_fix".into();
    e1.parent_version = Some("E0".into());
    e1.text_overlay
        .extra_zh_recall_fillers
        .push("有啥雷区得避开".into());
    e1.prefilter_overlay
        .extra_private_noise_phrases
        .push("懂了懂了辛苦".into());

    let (st, shadow_body) = http_json(
        admin_addr,
        "POST",
        "/v1/admin/rsi/shadow",
        Some(json!({"profile": e1})),
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(shadow_body["shadow_version"], "E1_filler_fix");

    let entries = vec![
        mem(
            "m_allergy",
            "妈妈对虾蟹贝类海鲜严重过敏，聚餐一定不能点海鲜",
            &["海鲜过敏", "饮食忌口", "妈妈聚餐"],
        ),
        mem(
            "m_distractor",
            "家庭装修踩坑雷区备忘：阳台地漏必须做防臭弯",
            &["装修雷区", "阳台地漏", "避坑"],
        ),
        mem("m_other_1", "客厅净水器滤芯型号是MRO-800G", &["净水器", "滤芯"]),
        mem("m_other_2", "汽车保养周期每10000公里更换机油", &["汽车保养", "机油"]),
    ];
    let now = 1_765_440_000_000;
    let query = "有啥雷区得避开吗？";
    let context = "这周末带妈妈出去聚餐吃海鲜火锅";

    let (live_e0, trace_e0) = retrieval::rank_fallback_with_context_trace_for_lang(
        query,
        Some(context),
        &entries,
        now,
        3,
        Some(Lang::ZhHans),
    );
    assert_eq!(trace_e0.branch, "current_primary");
    assert_eq!(live_e0[0].id, "m_distractor");
    rsi::flush_io();

    let shadow_log = std::fs::read_to_string(dir.join("shadow_diff.jsonl")).unwrap();
    assert!(shadow_log.contains("\"branch_flip\":true"));
    assert!(shadow_log.contains("\"shadow_top1\":\"m_allergy\""));

    let (st, swap_body) = http_json(
        admin_addr,
        "POST",
        "/v1/admin/rsi/profile",
        Some(serde_json::to_value(&e1).unwrap()),
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(swap_body["active_version"], "E1_filler_fix");

    let (live_e1, trace_e1) = retrieval::rank_fallback_with_context_trace_for_lang(
        query,
        Some(context),
        &entries,
        now,
        3,
        Some(Lang::ZhHans),
    );
    assert_eq!(trace_e1.branch, "context_fallback");
    assert_eq!(live_e1[0].id, "m_allergy");

    let mut e2 = e1.clone();
    e2.version = "E2_step2".into();
    e2.parent_version = Some("E1_filler_fix".into());
    let (st, swap2) = http_json(
        admin_addr,
        "POST",
        "/v1/admin/rsi/profile",
        Some(serde_json::to_value(&e2).unwrap()),
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(swap2["active_version"], "E2_step2");

    let (st, rb1) = http_json(admin_addr, "POST", "/v1/admin/rsi/rollback", None).await;
    assert_eq!(st, 200);
    assert_eq!(rb1["previous_version"], "E2_step2");
    assert_eq!(rb1["active_version"], "E1_filler_fix");

    let (st, rb2) = http_json(admin_addr, "POST", "/v1/admin/rsi/rollback", None).await;
    assert_eq!(st, 200);
    assert_eq!(rb2["previous_version"], "E1_filler_fix");
    assert_eq!(rb2["active_version"], "E0");

    let priv_policy = PrivatePolicy::defaults().unwrap();
    assert!(!priv_policy.no_information("懂了懂了辛苦啦！"));

    rsi::signals::record_manual_memory_mutation("private", "upsert", None, true, "verified_user");
    let (st, status_json) = http_json(admin_addr, "GET", "/v1/admin/rsi/status", None).await;
    assert_eq!(st, 200);
    assert_eq!(status_json["mode"], "offline_cloud_l2_flywheel");
    assert_eq!(status_json["stats"]["manual_deletes"], 0);
    assert_eq!(status_json["stats"]["derived"]["manual_delete_rate"], 0.0);
    assert!(status_json["stats"]["derived"]["p95_latency_ms"].is_number());

    admin_task.abort();
    rsi::disable();
    let _ = std::fs::remove_dir_all(&dir);
}
