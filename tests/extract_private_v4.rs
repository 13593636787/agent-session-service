use agent_session_service::{
    api::{router, ApiState},
    config::AgentSocket,
    dates::{format_reference_date, resolve_extraction_date_hints},
    error::Result,
    lang::Lang,
    lifecycle::{Maintenance, MaintenanceConfig},
    model::Model,
    private_policy,
    recall::{Recall, RecallConfig},
    shared::Policy,
    store::Store,
};
use async_trait::async_trait;
use chrono::NaiveDate;
use serde_json::{json, Value};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::Notify;

struct CaptureModel {
    calls: Mutex<Vec<(String, Value)>>,
    reply: Value,
}

#[async_trait]
impl Model for CaptureModel {
    async fn complete(&self, task: &str, input: Value, _budget: Duration) -> Result<Value> {
        self.calls.lock().unwrap().push((task.to_owned(), input));
        Ok(self.reply.clone())
    }
}

async fn post_json(addr: std::net::SocketAddr, path: &str, body: Value) -> (u16, Value) {
    use bytes::Bytes;
    use http_body_util::{BodyExt, Full};
    use hyper::{client::conn::http1, Request};
    use hyper_util::rt::TokioIo;
    let stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    let (mut sender, conn) = http1::handshake(TokioIo::new(stream)).await.unwrap();
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let payload = serde_json::to_vec(&body).unwrap();
    let req = Request::builder()
        .method("POST")
        .uri(path)
        .header("host", addr.to_string())
        .header("x-subject-kind", "user")
        .header("x-speaker-verification", "verified")
        .header("x-openid", "v4_test_openid")
        .header("x-home-id", "home_v4")
        .header("content-type", "application/json")
        .body(Full::new(Bytes::from(payload)))
        .unwrap();
    let resp = sender.send_request(req).await.unwrap();
    let status = resp.status().as_u16();
    let raw = resp.into_body().collect().await.unwrap().to_bytes();
    let val = serde_json::from_slice::<Value>(&raw).unwrap_or(Value::Null);
    (status, val)
}

#[test]
fn resolve_extraction_date_hints_covers_six_langs_and_protects_recurring_habits() {
    let today = NaiveDate::from_ymd_opt(2023, 5, 25).unwrap();
    assert_eq!(format_reference_date(today), "2023-05-25 (Thursday)");

    let en = resolve_extraction_date_hints(
        &[
            "[Session 1 | Date: 2023/05/20 (Sat) 14:30]\nYesterday I bought boots, last Friday I met Alex, and next month we plan to go camping.",
        ],
        today,
        Some(Lang::En),
    );
    assert_eq!(en.get("Yesterday").map(String::as_str), Some("2023-05-24"));
    assert_eq!(en.get("last Friday").map(String::as_str), Some("2023-05-19"));
    assert_eq!(en.get("next month").map(String::as_str), Some("2023-06"));
    assert!(!en.keys().any(|k| k.eq_ignore_ascii_case("sat")));

    let zh = resolve_extraction_date_hints(
        &["我下周四去体检，下个月去青岛，前天买了一台咖啡机。"],
        today,
        Some(Lang::ZhHans),
    );
    assert_eq!(zh.get("下周四").map(String::as_str), Some("2023-06-01"));
    assert_eq!(zh.get("下个月").map(String::as_str), Some("2023-06"));
    assert_eq!(zh.get("前天").map(String::as_str), Some("2023-05-23"));

    let zh_week = resolve_extraction_date_hints(&["下周准备搬家，这周末去爬山"], today, Some(Lang::ZhHans));
    assert_eq!(
        zh_week.get("下周").map(String::as_str),
        Some("2023-05-29..2023-06-04")
    );
    assert_eq!(
        zh_week.get("这周末").map(String::as_str),
        Some("2023-05-27..2023-05-28")
    );

    let de = resolve_extraction_date_hints(
        &["Morgen fahre ich nach Berlin und gestern war ich beim Arzt."],
        today,
        Some(Lang::De),
    );
    assert_eq!(de.get("Morgen").map(String::as_str), Some("2023-05-26"));
    assert_eq!(de.get("gestern").map(String::as_str), Some("2023-05-24"));

    let it = resolve_extraction_date_hints(
        &["Domani vado dal dentista e ieri ho corso."],
        today,
        Some(Lang::It),
    );
    assert_eq!(it.get("Domani").map(String::as_str), Some("2023-05-26"));
    assert_eq!(it.get("ieri").map(String::as_str), Some("2023-05-24"));

    let fr = resolve_extraction_date_hints(
        &["Demain j'ai un examen et hier j'ai vu Paul."],
        today,
        Some(Lang::Fr),
    );
    assert_eq!(fr.get("Demain").map(String::as_str), Some("2023-05-26"));
    assert_eq!(fr.get("hier").map(String::as_str), Some("2023-05-24"));

    let es = resolve_extraction_date_hints(
        &["Mañana tengo reunión y ayer compré fruta."],
        today,
        Some(Lang::Es),
    );
    assert_eq!(es.get("Mañana").map(String::as_str), Some("2023-05-26"));
    assert_eq!(es.get("ayer").map(String::as_str), Some("2023-05-24"));

    for (habit, lang) in [
        ("I take a carpentry class every Tuesday evening.", Some(Lang::En)),
        ("我每周二晚上都去上木工课。", Some(Lang::ZhHans)),
        ("Jeden Dienstag mache ich Sport.", Some(Lang::De)),
        ("Ogni venerdì vado in piscina.", Some(Lang::It)),
        ("Chaque mardi je fais du yoga.", Some(Lang::Fr)),
        ("Todos los viernes juego al tenis.", Some(Lang::Es)),
        ("Dinner moved to Sunday.", Some(Lang::En)),
    ] {
        let hints = resolve_extraction_date_hints(&[habit], today, lang);
        assert!(
            hints.is_empty(),
            "recurring/bare weekday should not resolve: {habit} -> {hints:?}"
        );
    }
}

#[test]
fn private_policy_never_blocks_recall_and_only_filters_write_side_greetings_and_commands() {
    let rules = private_policy::rules().unwrap();
    for query in [
        "What is Caroline's identity?",
        "How many times has Melanie gone to the beach in 2023?",
        "How long has Melanie been practicing art?",
        "What are some highly-rated movies I can watch this weekend?",
        "你能推荐一款适合周末看的纪录片吗？",
        "Kannst du mir einen guten Kaffee empfehlen?",
    ] {
        assert!(!rules.noise_only(query), "personal query must never match noise_only: {query}");
        assert!(!rules.no_information(query), "personal query must never match no_information: {query}");
    }
    for write_skip in [
        "Good evening!",
        "你好",
        "谢谢，晚安！",
    ] {
        assert!(
            rules.no_information(write_skip),
            "pure greeting noise should match write-side no_information: {write_skip}"
        );
    }
}

#[tokio::test]
async fn batch_messages_api_and_extract_private_see_full_turn_and_recent_context_without_tool_or_validity() {
    let store = Store::open(":memory:").await.unwrap();
    let capture = Arc::new(CaptureModel {
        calls: Mutex::new(Vec::new()),
        reply: json!({
            "private": [{
                "evidence": "Let's go with Option B tomorrow.",
                "operation": "insert",
                "target_ids": [],
                "text": "User chose Option B (cabin stay in Bolzano) for tomorrow",
                "recall_triggers": ["weekend", "lodging", "getaway", "trip", "vacation", "plan"],
                "validity_date": "tomorrow"
            }]
        }),
    });
    let recall =
        Arc::new(Recall::new(store.clone(), capture.clone(), RecallConfig::default()).unwrap());
    let wake = Arc::new(Notify::new());
    let app = router(ApiState {
        store: store.clone(),
        recall,
        caller: AgentSocket {
            agent_id: "uclaw".into(),
            socket_path: PathBuf::from("/tmp/uclaw.sock"),
            allowed_uids: vec![],
            public_writer: false,
            admin: false,
        },
        wake: wake.clone(),
        request_timeout: Duration::from_secs(10),
        model_socket: PathBuf::from("/tmp/model.sock"),
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let (st_invalid, _) = post_json(
        addr,
        "/v1/messages",
        json!({"thread_id": "thr_v4", "messages": []}),
    )
    .await;
    assert_eq!(st_invalid, 400);

    let (st1, r1) = post_json(
        addr,
        "/v1/messages",
        json!({
            "thread_id": "thr_v4",
            "lang": "en",
            "manage_memory": false,
            "messages": [
                {
                    "message_id": "m1_u",
                    "turn_id": "t1",
                    "role": "user",
                    "content": "Give me two weekend trip options."
                },
                {
                    "message_id": "m1_a",
                    "turn_id": "t1",
                    "role": "assistant",
                    "content": "Option A is Lake Como; Option B is a Sunday cabin stay in Bolzano."
                }
            ]
        }),
    )
    .await;
    assert_eq!(st1, 200, "r1={r1}");
    assert_eq!(r1["count"], 2);
    assert_eq!(r1["completed"], true);

    let batch_t2 = json!({
        "thread_id": "thr_v4",
        "lang": "en",
        "manage_memory": true,
        "messages": [
            {
                "message_id": "m2_u",
                "turn_id": "t2",
                "role": "user",
                "content": "Let's go with Option B tomorrow."
            },
            {
                "message_id": "m2_tool",
                "turn_id": "t2",
                "role": "tool",
                "content": "SECRET_TOOL_OUTPUT_MUST_NOT_LEAK"
            },
            {
                "message_id": "m2_a",
                "turn_id": "t2",
                "role": "assistant",
                "content": "Booked Option B: Sunday cabin stay in Bolzano at Chalet Nord."
            }
        ]
    });
    let (st2, r2) = post_json(addr, "/v1/messages", batch_t2.clone()).await;
    assert_eq!(st2, 200, "r2={r2}");
    assert_eq!(r2["count"], 3);
    assert_eq!(r2["results"].as_array().unwrap().len(), 3);

    let (st2_dup, r2_dup) = post_json(addr, "/v1/messages", batch_t2).await;
    assert_eq!(st2_dup, 200);
    assert_eq!(r2_dup["duplicate"], true);

    let snap = store
        .claim_job_kind("memory")
        .await
        .unwrap()
        .expect("expected 1 memory job");
    assert_eq!(snap.turn.turn_id, "t2");
    assert_eq!(snap.turn.messages.len(), 3);
    assert_eq!(snap.recent_turns.len(), 1);

    let worker = Maintenance {
        store: store.clone(),
        model: capture.clone(),
        policy: Arc::new(Policy::defaults().unwrap()),
        config: MaintenanceConfig::default(),
        wake,
    };
    let upd = worker.process(&snap).await.unwrap();
    store.finish_job(snap.clone(), upd).await.unwrap();
    assert!(store.claim_job_kind("memory").await.unwrap().is_none());

    {
        let calls = capture.calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "extract_private_memory");
        let payload = &calls[0].1;
        assert!(payload.get("reference_date").and_then(Value::as_str).is_some());
        assert!(payload
            .get("resolved_dates")
            .and_then(|v| v.get("tomorrow"))
            .is_some());
        let msgs = payload["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0]["role"], "user");
        assert_eq!(msgs[1]["role"], "assistant");
        assert!(!payload.to_string().contains("SECRET_TOOL_OUTPUT_MUST_NOT_LEAK"));
        let rc = payload["recent_context"].as_array().unwrap();
        assert_eq!(rc.len(), 2);
        assert!(rc[1]["content"].as_str().unwrap().contains("Bolzano"));
    }

    let saved = store.private(snap.job.scope.clone()).await.unwrap();
    assert_eq!(saved.entries.len(), 1);
    assert!(saved.entries[0].validity_date.is_empty());
    server.abort();
}
