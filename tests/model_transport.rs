use agent_session_service::{
    error::Error,
    model::{Model, ModelConfig, QwenModel, TokenLimits},
};
use serde_json::{json, Value};
use std::{path::PathBuf, time::Duration};
use tempfile::TempDir;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixListener,
    task::JoinHandle,
};

fn config(path: PathBuf, limit: usize) -> ModelConfig {
    ModelConfig {
        socket_path: path,
        endpoint: "/chat".into(),
        model: "Qwen3.5-4B-llm".into(),
        app_id: Some("synthetic-test".into()),
        openid_env: None,
        max_response_bytes: limit,
        json_repair_retries: 0,
        token_limits: TokenLimits::default(),
        slots: Default::default(),
        background_concurrency: None,
        prompt_language: Default::default(),
        prompt_version: Default::default(),
        max_context_tokens: 4096,
    }
}

async fn fixture(
    body: String,
    status: u16,
    delay: Duration,
) -> (TempDir, QwenModel, JoinHandle<Value>) {
    let temp = TempDir::new().unwrap();
    let socket = temp.path().join("model.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut bytes = Vec::new();
        let (header_len, length) = loop {
            let mut buffer = [0_u8; 1024];
            let count = stream.read(&mut buffer).await.unwrap();
            if count == 0 {
                return Value::Null;
            }
            bytes.extend_from_slice(&buffer[..count]);
            if let Some(end) = bytes.windows(4).position(|v| v == b"\r\n\r\n") {
                let header = String::from_utf8_lossy(&bytes[..end]);
                let length = header
                    .lines()
                    .find_map(|line| {
                        line.to_lowercase()
                            .strip_prefix("content-length: ")
                            .map(str::to_string)
                    })
                    .unwrap()
                    .parse::<usize>()
                    .unwrap();
                assert!(header.contains("x-ugreen-app-id: synthetic-test"));
                break (end + 4, length);
            }
        };
        while bytes.len() < header_len + length {
            let mut buffer = [0_u8; 1024];
            let count = stream.read(&mut buffer).await.unwrap();
            if count == 0 {
                return Value::Null;
            }
            bytes.extend_from_slice(&buffer[..count]);
        }
        let request: Value =
            serde_json::from_slice(&bytes[header_len..header_len + length]).unwrap();
        tokio::time::sleep(delay).await;
        let response=format!("HTTP/1.1 {status} OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",body.len());
        let _ = stream.write_all(response.as_bytes()).await;
        request
    });
    (temp, QwenModel::new(config(socket, 4096)).unwrap(), server)
}
fn response(content: &str, finish: &str) -> String {
    json!({"choices":[{"finish_reason":finish,"message": {"role":"assistant","content":content}}]})
        .to_string()
}

#[tokio::test]
async fn sends_bounded_json_protocol_and_accepts_whole_fenced_json() {
    let (_temp, model, server) = fixture(
        response("```json\n{\"ids\":[\"m1\"]}\n```", "stop"),
        200,
        Duration::ZERO,
    )
    .await;
    let output = model
        .complete(
            "select_memory",
            json!({"query":"music","candidates":[]}),
            Duration::from_secs(1),
        )
        .await
        .unwrap();
    assert_eq!(output, json!({"ids":["m1"]}));
    let request = server.await.unwrap();
    assert_eq!(request["reasoning_effort"], "none");
    assert_eq!(request["chat_template_kwargs"]["enable_thinking"], false);
    assert_eq!(request["temperature"], 0);
    assert_eq!(request["max_tokens"], 64);
    assert_eq!(request["n_predict"], 64);
    assert_eq!(request["stream"], true);
    assert!(request.get("id_slot").is_none());
    assert!(request.get("tools").is_none());
}

#[tokio::test]
async fn dream_uses_bounded_configured_output_budget() {
    let (_temp, model, server) = fixture(
        response("{\"accepted_ids\":[\"p0\"]}", "stop"),
        200,
        Duration::ZERO,
    )
    .await;
    let output = model
        .complete(
            "dream_consolidate",
            json!({"changes":[]}),
            Duration::from_secs(1),
        )
        .await
        .unwrap();
    assert_eq!(output, json!({"accepted_ids":["p0"]}));
    let request = server.await.unwrap();
    assert_eq!(request["id_slot"], 3);
    assert_eq!(request["stream"], true);
    assert_eq!(request["max_tokens"], 1024);
    assert_eq!(request["n_predict"], 1024);
    assert!(request["messages"][0]["content"]
        .as_str()
        .unwrap()
        .contains("## Responsibilities"));
}

#[tokio::test]
async fn system_prompt_carries_the_message_language() {
    let (_temp, model, server) =
        fixture(response("{\"ids\":[]}", "stop"), 200, Duration::ZERO).await;
    model
        .complete(
            "select_memory",
            json!({"lang":"de","query":"Musik","candidates":{}}),
            Duration::from_secs(1),
        )
        .await
        .unwrap();
    let request = server.await.unwrap();
    assert!(request["messages"][0]["content"]
        .as_str()
        .unwrap()
        .contains("lang=de"));
    assert!(request["messages"][0]["content"]
        .as_str()
        .unwrap()
        .contains("# Private Memory Recall"));
}

#[tokio::test]
async fn prompt_language_override_switches_between_zh_and_en_templates() {
    for (mode, lang, expected_heading) in [
        (agent_session_service::model::PromptLanguage::Zh, "fr", "# 私有记忆召回"),
        (agent_session_service::model::PromptLanguage::En, "zh-Hans", "# Private Memory Recall"),
        (agent_session_service::model::PromptLanguage::Auto, "zh-Hans", "# 私有记忆召回"),
        (agent_session_service::model::PromptLanguage::Auto, "es", "# Private Memory Recall"),
    ] {
        let temp = TempDir::new().unwrap();
        let socket = temp.path().join("model.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let body = response("{\"ids\":[]}", "stop");
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut bytes = Vec::new();
            let (header_len, length) = loop {
                let mut buffer = [0_u8; 1024];
                let count = stream.read(&mut buffer).await.unwrap();
                if count == 0 {
                    return Value::Null;
                }
                bytes.extend_from_slice(&buffer[..count]);
                if let Some(end) = bytes.windows(4).position(|v| v == b"\r\n\r\n") {
                    let header = String::from_utf8_lossy(&bytes[..end]);
                    let length = header
                        .lines()
                        .find_map(|line| {
                            line.to_lowercase()
                                .strip_prefix("content-length: ")
                                .map(str::to_string)
                        })
                        .unwrap()
                        .parse::<usize>()
                        .unwrap();
                    break (end + 4, length);
                }
            };
            while bytes.len() < header_len + length {
                let mut buffer = [0_u8; 1024];
                let count = stream.read(&mut buffer).await.unwrap();
                if count == 0 {
                    return Value::Null;
                }
                bytes.extend_from_slice(&buffer[..count]);
            }
            let request: Value =
                serde_json::from_slice(&bytes[header_len..header_len + length]).unwrap();
            let reply = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(reply.as_bytes()).await;
            request
        });
        let mut cfg = config(socket, 4096);
        cfg.prompt_language = mode;
        let model = QwenModel::new(cfg).unwrap();
        model
            .complete(
                "select_memory",
                json!({"lang": lang, "query": "test", "candidates": {}}),
                Duration::from_secs(1),
            )
            .await
            .unwrap();
        let req = server.await.unwrap();
        let sys = req["messages"][0]["content"].as_str().unwrap();
        assert!(
            sys.contains(expected_heading),
            "mode={mode:?} lang={lang} missing `{expected_heading}`"
        );
        assert!(sys.contains(&format!("lang={lang}")));
    }
}

#[tokio::test]
async fn rejects_duplicate_nested_keys_truncation_and_free_text() {
    for (content, finish) in [
        ("{\"ids\":[],\"ids\":[\"m1\"]}", "stop"),
        ("{\"nested\":{\"a\":1,\"a\":2}}", "stop"),
        ("{\"ids\":[]}", "length"),
        ("Here is {\"ids\":[]}", "stop"),
        ("{\"ids\":[]} trailing", "stop"),
        ("[]", "stop"),
    ] {
        let (_temp, model, server) = fixture(response(content, finish), 200, Duration::ZERO).await;
        assert!(matches!(
            model
                .complete("select_memory", json!({}), Duration::from_secs(1))
                .await,
            Err(Error::ModelOutput)
        ));
        server.await.unwrap();
    }
}

#[tokio::test]
async fn standard_repair_recovers_extra_array_closer_without_model_retry() {
    let content = r#"{"private":[{"operation":"upsert","target_ids":[],"text":"用户这周准备去泰山旅游，下个月3号有一个会议。","recall_triggers":["本周","下周","旅行","爬山","会议"],"validity_date":"","evidence":"我这周准备去泰山旅游，下个月3号还有一个会议"}]}]"#;
    let (_temp, model, server) = fixture(response(content, "stop"), 200, Duration::ZERO).await;
    let output = model
        .complete(
            "extract_private_memory",
            json!({"lang":"zh-Hans","messages":[]}),
            Duration::from_secs(1),
        )
        .await
        .unwrap();
    assert_eq!(
        output["private"][0]["text"],
        "用户这周准备去泰山旅游，下个月3号有一个会议。"
    );
    let request = server.await.unwrap();
    assert_eq!(request["id_slot"], 3);
    assert_eq!(request["stream"], true);
}

#[tokio::test]
async fn rejects_non_success_without_exposing_response_body() {
    let (_temp, model, server) =
        fixture("sensitive backend failure".into(), 500, Duration::ZERO).await;
    let error = model
        .complete("search_plan", json!({}), Duration::from_secs(1))
        .await
        .unwrap_err();
    assert_eq!(error.to_string(), "model_unavailable");
    server.await.unwrap();
}

#[tokio::test]
async fn deadline_cancels_inflight_read_and_oversized_response_is_rejected() {
    let (_temp, model, server) =
        fixture(response("{}", "stop"), 200, Duration::from_millis(150)).await;
    assert!(matches!(
        model
            .complete("search_plan", json!({}), Duration::from_millis(20))
            .await,
        Err(Error::Deadline)
    ));
    server.await.unwrap();
    let (_temp, model, server) = fixture("a".repeat(4097), 200, Duration::ZERO).await;
    assert!(matches!(
        model
            .complete("search_plan", json!({}), Duration::from_secs(1))
            .await,
        Err(Error::Capacity)
    ));
    server.await.unwrap();
}

#[tokio::test]
async fn input_capacity_and_unknown_task_fail_before_connecting() {
    let model = QwenModel::new(config(PathBuf::from("/missing/socket"), 4096)).unwrap();
    assert!(matches!(
        model
            .complete("unknown", json!({}), Duration::from_secs(1))
            .await,
        Err(Error::Invalid("unknown_model_task"))
    ));
    assert!(matches!(
        model
            .complete(
                "search_plan",
                json!({"input":"a".repeat(1024*1024)}),
                Duration::from_secs(1)
            )
            .await,
        Err(Error::Capacity)
    ));
    assert!(matches!(
        model
            .complete("search_plan", json!({}), Duration::from_secs(1))
            .await,
        Err(Error::Model)
    ));
}

#[test]
fn startup_validates_config_without_echoing_secret_values() {
    let mut value = config(PathBuf::from("relative.sock"), 4096);
    assert!(matches!(
        QwenModel::new(value.clone()),
        Err(Error::Invalid("invalid_model_config"))
    ));
    value.socket_path = PathBuf::from("/tmp/test.sock");
    value.openid_env = Some("MISSING_SESSION_MODEL_TEST_IDENTITY_3E9F1".into());
    assert!(matches!(
        QwenModel::new(value.clone()),
        Err(Error::Invalid("missing_model_identity"))
    ));
    value.openid_env = None;
    value.app_id = Some("bad\r\nheader".into());
    assert!(matches!(
        QwenModel::new(value.clone()),
        Err(Error::Invalid("invalid_model_app_id"))
    ));
    value.app_id = None;
    value.json_repair_retries = 3;
    assert!(matches!(
        QwenModel::new(value),
        Err(Error::Invalid("invalid_model_config"))
    ));
}

#[tokio::test]
async fn foreground_capacity_survives_background_and_queue_wait_counts_toward_deadline() {
    use std::sync::Arc;
    let temp = TempDir::new().unwrap();
    let path = temp.path().join("priority.sock");
    let listener = UnixListener::bind(&path).unwrap();
    let model = Arc::new(QwenModel::new(config(path, 4096)).unwrap());
    let (accepted_tx, accepted_rx) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        let (mut first, _) = listener.accept().await.unwrap();
        let mut scratch = [0_u8; 4096];
        assert!(first.read(&mut scratch).await.unwrap() > 0);
        let _ = accepted_tx.send(());
        let (mut foreground, _) = listener.accept().await.unwrap();
        assert!(foreground.read(&mut scratch).await.unwrap() > 0);
        let body = response("{\"ids\":[]}", "stop");
        let http = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        foreground.write_all(http.as_bytes()).await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
    });
    let background_model = model.clone();
    let background = tokio::spawn(async move {
        background_model
            .complete("note_refine", json!({}), Duration::from_millis(100))
            .await
    });
    accepted_rx.await.unwrap();
    let queue_model = model.clone();
    let queued = tokio::spawn(async move {
        queue_model
            .complete("note_refine", json!({}), Duration::from_millis(20))
            .await
    });
    assert_eq!(
        model
            .complete("select_memory", json!({}), Duration::from_millis(80))
            .await
            .unwrap(),
        json!({"ids":[]})
    );
    assert!(matches!(queued.await.unwrap(), Err(Error::Deadline)));
    assert!(background.await.unwrap().is_err());
    server.await.unwrap();
}

#[tokio::test]
async fn accepts_only_redundant_final_object_closers_without_repairing_semantics() {
    for content in ["{\"ids\":[]}}", "{\"ids\":[]}}}", "{\"ids\":[]}}}}"] {
        let (_temp, model, server) = fixture(response(content, "stop"), 200, Duration::ZERO).await;
        assert_eq!(
            model
                .complete("select_memory", json!({}), Duration::from_secs(1))
                .await
                .unwrap(),
            json!({"ids":[]})
        );
        server.await.unwrap();
    }
    for content in [
        "{\"ids\":[],\"ids\":[\"bad\"]}}",
        "{\"ids\":[]}{}",
        "{\"ids\":[]}注释",
    ] {
        let (_temp, model, server) = fixture(response(content, "stop"), 200, Duration::ZERO).await;
        assert!(model
            .complete("select_memory", json!({}), Duration::from_secs(1))
            .await
            .is_err());
        server.await.unwrap();
    }
}

#[tokio::test]
async fn notes_compression_accepts_plain_text_but_other_tasks_require_json() {
    let text = "用户计划周六到苏州北站接小姨，具体出口尚未确定。";
    let (_temp, model, server) = fixture(response(text, "stop"), 200, Duration::ZERO).await;
    let output = model
        .complete(
            "note_compress",
            json!({"notes":"原始精炼笔记"}),
            Duration::from_secs(1),
        )
        .await
        .unwrap();
    assert_eq!(output, json!(text));
    server.await.unwrap();
    let (_temp, model, server) = fixture(response(text, "stop"), 200, Duration::ZERO).await;
    assert!(model
        .complete(
            "note_refine",
            json!({"messages":[]}),
            Duration::from_secs(1)
        )
        .await
        .is_err());
    server.await.unwrap();
}

async fn correction_fixture(
    contents: Vec<&str>,
    second_delay: Duration,
) -> (TempDir, QwenModel, JoinHandle<Vec<Value>>) {
    correction_fixture_with_retries(contents, second_delay, 1).await
}

async fn correction_fixture_with_retries(
    contents: Vec<&str>,
    second_delay: Duration,
    retries: u8,
) -> (TempDir, QwenModel, JoinHandle<Vec<Value>>) {
    let temp = TempDir::new().unwrap();
    let socket = temp.path().join("repair.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let replies = contents
        .into_iter()
        .map(|s| response(s, "stop"))
        .collect::<Vec<_>>();
    let server = tokio::spawn(async move {
        let mut requests = Vec::new();
        for (index, body) in replies.iter().enumerate() {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut bytes = Vec::new();
            let (offset, length) = loop {
                let mut buf = [0u8; 4096];
                let count = stream.read(&mut buf).await.unwrap();
                assert!(count > 0);
                bytes.extend_from_slice(&buf[..count]);
                if let Some(end) = bytes.windows(4).position(|b| b == b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&bytes[..end]).to_lowercase();
                    let len = headers
                        .lines()
                        .find_map(|line| line.strip_prefix("content-length: "))
                        .unwrap()
                        .parse::<usize>()
                        .unwrap();
                    break (end + 4, len);
                }
            };
            while bytes.len() < offset + length {
                let mut buf = [0u8; 4096];
                let count = stream.read(&mut buf).await.unwrap();
                assert!(count > 0);
                bytes.extend_from_slice(&buf[..count]);
            }
            requests.push(serde_json::from_slice(&bytes[offset..offset + length]).unwrap());
            if index == 1 {
                tokio::time::sleep(second_delay).await;
            }
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(reply.as_bytes()).await;
        }
        requests
    });
    let mut cfg = config(socket, 4096);
    cfg.json_repair_retries = retries;
    (temp, QwenModel::new(cfg).unwrap(), server)
}

#[tokio::test]
async fn retries_once_with_first_parse_error_and_exact_original_output() {
    let original = r#"{"ids":[]} {"ids":["c0"]}"#;
    let (_temp, model, server) =
        correction_fixture(vec![original, r#"{"ids":["c0"]}"#], Duration::ZERO).await;
    let result = model
        .complete(
            "select_memory",
            json!({"query":"原任务","candidates":[]}),
            Duration::from_secs(1),
        )
        .await
        .unwrap();
    assert_eq!(result, json!({"ids":["c0"]}));
    let requests = server.await.unwrap();
    assert_eq!(requests.len(), 2);
    let messages = requests[1]["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 4);
    assert_eq!(messages[1]["role"], "user");
    assert_eq!(messages[2]["role"], "assistant");
    assert_eq!(messages[2]["content"], original);
    assert_eq!(messages[3]["role"], "user");
    let correction: Value = serde_json::from_str(messages[3]["content"].as_str().unwrap()).unwrap();
    assert_eq!(
        correction["diagnostic"]["original_error"],
        serde_json::from_str::<Value>(original)
            .unwrap_err()
            .to_string()
    );
    let original_input: Value =
        serde_json::from_str(messages[1]["content"].as_str().unwrap()).unwrap();
    assert_eq!(original_input["query"], "原任务");
}

#[tokio::test]
async fn local_json_repair_does_not_issue_another_model_call() {
    for raw in [r#"{"ids":["c0",],}"#, r#"ids:["c0"]"#] {
        let (_temp, model, server) = correction_fixture(vec![raw], Duration::ZERO).await;
        assert_eq!(
            model
                .complete("select_memory", json!({}), Duration::from_secs(1))
                .await
                .unwrap(),
            json!({"ids":["c0"]})
        );
        assert_eq!(server.await.unwrap().len(), 1);
    }
}

#[tokio::test]
async fn repair_retry_has_shared_deadline_and_never_loops() {
    let (_temp, model, server) = correction_fixture_with_retries(
        vec!["broken", "still broken", "broken again"],
        Duration::ZERO,
        2,
    )
    .await;
    assert!(matches!(
        model
            .complete("select_memory", json!({}), Duration::from_secs(1))
            .await,
        Err(Error::ModelOutput)
    ));
    let requests = tokio::time::timeout(Duration::from_secs(2), server)
        .await
        .expect("server must receive the bounded retry chain")
        .unwrap();
    assert_eq!(requests.len(), 3);
    let (_temp, model, server) = correction_fixture_with_retries(
        vec!["broken", "still broken", r#"{"ids":[]}"#],
        Duration::from_millis(150),
        2,
    )
    .await;
    let started = tokio::time::Instant::now();
    assert!(matches!(
        model
            .complete("select_memory", json!({}), Duration::from_millis(50))
            .await,
        Err(Error::Deadline)
    ));
    assert!(started.elapsed() < Duration::from_millis(120));
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn slot_routing_defaults_to_slot3_for_maintenance_and_omits_for_recall_and_notes() {
    for task in [
        "extract_public_memory",
        "extract_private_memory",
        "dream_consolidate",
    ] {
        let (_temp, model, server) = fixture(response("{}", "stop"), 200, Duration::ZERO).await;
        model
            .complete(task, json!({}), Duration::from_secs(1))
            .await
            .unwrap();
        let req = server.await.unwrap();
        assert_eq!(req["id_slot"], 3);
        assert_eq!(req["stream"], true);
    }
    for task in ["select_memory", "search_plan", "note_refine"] {
        let (_temp, model, server) = fixture(response("{}", "stop"), 200, Duration::ZERO).await;
        model
            .complete(task, json!({}), Duration::from_secs(1))
            .await
            .unwrap();
        let req = server.await.unwrap();
        assert!(req.get("id_slot").is_none());
        assert_eq!(req["stream"], true);
    }
    let temp = TempDir::new().unwrap();
    let socket = temp.path().join("no-slot.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut bytes = Vec::new();
        let (header_len, length) = loop {
            let mut buffer = [0_u8; 1024];
            let count = stream.read(&mut buffer).await.unwrap();
            bytes.extend_from_slice(&buffer[..count]);
            if let Some(end) = bytes.windows(4).position(|v| v == b"\r\n\r\n") {
                let header = String::from_utf8_lossy(&bytes[..end]);
                let length = header
                    .lines()
                    .find_map(|line| {
                        line.to_lowercase()
                            .strip_prefix("content-length: ")
                            .map(str::to_string)
                    })
                    .unwrap()
                    .parse::<usize>()
                    .unwrap();
                break (end + 4, length);
            }
        };
        while bytes.len() < header_len + length {
            let mut buffer = [0_u8; 1024];
            let count = stream.read(&mut buffer).await.unwrap();
            bytes.extend_from_slice(&buffer[..count]);
        }
        let req: Value = serde_json::from_slice(&bytes[header_len..header_len + length]).unwrap();
        let body = response("{}", "stop");
        let http = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(http.as_bytes()).await.unwrap();
        req
    });
    let mut cfg = config(socket, 4096);
    cfg.slots.maintenance = None;
    let model = QwenModel::new(cfg).unwrap();
    model
        .complete("extract_private_memory", json!({}), Duration::from_secs(1))
        .await
        .unwrap();
    let req = server.await.unwrap();
    assert!(req.get("id_slot").is_none());
}

#[tokio::test]
async fn streaming_sse_assembles_chunks_and_rejects_length_truncation() {
    let temp = TempDir::new().unwrap();
    let socket = temp.path().join("sse.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut scratch = [0_u8; 4096];
        let _ = stream.read(&mut scratch).await.unwrap();
        let sse_body = concat!(
            ": keep-alive\n\n",
            "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\",\"content\":\"{\\\"ids\\\":[\"},\"finish_reason\":null}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"\\\"c0\\\"]}\"},\"finish_reason\":\"stop\"}]}\n\n",
            "data: {\"choices\":[],\"usage\":{\"total_tokens\":12}}\n\n",
            "data: [DONE]\n\n"
        );
        let http = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n{sse_body}"
        );
        stream.write_all(http.as_bytes()).await.unwrap();
        drop(stream);

        let (mut stream, _) = listener.accept().await.unwrap();
        let _ = stream.read(&mut scratch).await.unwrap();
        let truncated = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"{\\\"ids\\\":[]}\"},\"finish_reason\":\"length\"}]}\n\n",
            "data: [DONE]\n\n"
        );
        let http = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n{truncated}"
        );
        stream.write_all(http.as_bytes()).await.unwrap();
    });

    let model = QwenModel::new(config(socket, 4096)).unwrap();
    let ok = model
        .complete("select_memory", json!({}), Duration::from_secs(1))
        .await
        .unwrap();
    assert_eq!(ok, json!({"ids": ["c0"]}));

    let err = model
        .complete("select_memory", json!({}), Duration::from_secs(1))
        .await
        .unwrap_err();
    assert!(matches!(err, Error::ModelOutput));
    server.await.unwrap();
}

#[tokio::test]
async fn streaming_timeout_closes_socket_so_server_detects_disconnect() {
    let temp = TempDir::new().unwrap();
    let socket = temp.path().join("sse_abort.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let (broken_tx, broken_rx) = tokio::sync::oneshot::channel();

    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut scratch = [0_u8; 4096];
        let _ = stream.read(&mut scratch).await.unwrap();
        let header = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n";
        stream.write_all(header.as_bytes()).await.unwrap();
        let chunk = "data: {\"choices\":[{\"delta\":{\"content\":\"a\"},\"finish_reason\":null}]}\n\n";
        let mut saw_disconnect = false;
        for _ in 0..40 {
            if stream.write_all(chunk.as_bytes()).await.is_err() {
                saw_disconnect = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let _ = broken_tx.send(saw_disconnect);
    });

    let model = QwenModel::new(config(socket, 4096)).unwrap();
    let err = model
        .complete("select_memory", json!({}), Duration::from_millis(35))
        .await
        .unwrap_err();
    assert!(matches!(err, Error::Deadline));
    assert!(
        broken_rx.await.unwrap(),
        "server must observe broken pipe shortly after streaming client deadline expires"
    );
    server.await.unwrap();
}

#[tokio::test]
async fn queued_background_yields_to_foreground_and_background_tasks_serialize() {
    use std::sync::{Arc, Mutex};
    let temp = TempDir::new().unwrap();
    let socket = temp.path().join("fg_priority.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let order: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let order_srv = order.clone();
    let (bg1_started_tx, bg1_started_rx) = tokio::sync::oneshot::channel();
    let (release_bg1_tx, release_bg1_rx) = tokio::sync::oneshot::channel();

    let server = tokio::spawn(async move {
        async fn read_req(stream: &mut tokio::net::UnixStream) -> Value {
            let mut bytes = Vec::new();
            let (offset, len) = loop {
                let mut buf = [0_u8; 2048];
                let n = stream.read(&mut buf).await.unwrap();
                assert!(n > 0);
                bytes.extend_from_slice(&buf[..n]);
                if let Some(end) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                    let hdr = String::from_utf8_lossy(&bytes[..end]).to_lowercase();
                    let len = hdr
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length: "))
                        .unwrap()
                        .parse::<usize>()
                        .unwrap();
                    break (end + 4, len);
                }
            };
            while bytes.len() < offset + len {
                let mut buf = [0_u8; 2048];
                let n = stream.read(&mut buf).await.unwrap();
                assert!(n > 0);
                bytes.extend_from_slice(&buf[..n]);
            }
            serde_json::from_slice::<Value>(&bytes[offset..offset + len]).unwrap()
        }

        let (mut bg1, _) = listener.accept().await.unwrap();
        let req1 = read_req(&mut bg1).await;
        order_srv
            .lock()
            .unwrap()
            .push(req1["messages"][1]["content"].as_str().unwrap().to_owned());
        let _ = bg1_started_tx.send(());

        let (mut fg, _) = listener.accept().await.unwrap();
        let req_fg = read_req(&mut fg).await;
        order_srv
            .lock()
            .unwrap()
            .push(req_fg["messages"][1]["content"].as_str().unwrap().to_owned());

        let _ = release_bg1_rx.await;
        let bg_reply = response("{\"has_value\":false,\"refined_dialogue\":\"\"}", "stop");
        let bg_http = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{bg_reply}",
            bg_reply.len()
        );
        bg1.write_all(bg_http.as_bytes()).await.unwrap();
        drop(bg1);

        assert!(
            tokio::time::timeout(Duration::from_millis(40), listener.accept())
                .await
                .is_err(),
            "background task must not start while foreground is still active"
        );

        let fg_reply = response("{\"ids\":[]}", "stop");
        let fg_http = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{fg_reply}",
            fg_reply.len()
        );
        fg.write_all(fg_http.as_bytes()).await.unwrap();
        drop(fg);

        let (mut bg2, _) = listener.accept().await.unwrap();
        let req2 = read_req(&mut bg2).await;
        order_srv
            .lock()
            .unwrap()
            .push(req2["messages"][1]["content"].as_str().unwrap().to_owned());
        let bg2_reply = response("{\"private\":[]}", "stop");
        let bg2_http = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{bg2_reply}",
            bg2_reply.len()
        );
        bg2.write_all(bg2_http.as_bytes()).await.unwrap();
    });

    let mut cfg = config(socket, 4096);
    cfg.background_concurrency = Some(1);
    let model = Arc::new(QwenModel::with_maintenance_workers(cfg, 4).unwrap());
    let m1 = model.clone();
    let h_bg1 = tokio::spawn(async move {
        m1.complete("note_refine", json!({"tag":"bg1"}), Duration::from_secs(2))
            .await
    });
    bg1_started_rx.await.unwrap();

    let m2 = model.clone();
    let h_bg2 = tokio::spawn(async move {
        m2.complete(
            "extract_private_memory",
            json!({"tag":"bg2"}),
            Duration::from_secs(2),
        )
        .await
    });
    tokio::time::sleep(Duration::from_millis(15)).await;

    let m_fg = model.clone();
    let h_fg = tokio::spawn(async move {
        m_fg.complete("select_memory", json!({"tag":"fg"}), Duration::from_secs(2))
            .await
    });
    tokio::time::sleep(Duration::from_millis(15)).await;
    let _ = release_bg1_tx.send(());

    h_bg1.await.unwrap().unwrap();
    h_fg.await.unwrap().unwrap();
    h_bg2.await.unwrap().unwrap();
    server.await.unwrap();

    let recorded = order.lock().unwrap();
    assert_eq!(recorded.len(), 3);
    assert!(recorded[0].contains("bg1"));
    assert!(recorded[1].contains("fg"));
    assert!(recorded[2].contains("bg2"));
}

#[tokio::test]
async fn background_concurrency_defaults_to_two_and_is_configurable() {
    use std::sync::Arc;
    let temp = TempDir::new().unwrap();
    let socket = temp.path().join("bg2.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let (both_connected_tx, both_connected_rx) = tokio::sync::oneshot::channel();

    let server = tokio::spawn(async move {
        let (mut c1, _) = listener.accept().await.unwrap();
        let mut scratch = [0_u8; 4096];
        let _ = c1.read(&mut scratch).await.unwrap();
        let (mut c2, _) = tokio::time::timeout(Duration::from_millis(500), listener.accept())
            .await
            .expect("second background request must run concurrently with default concurrency 2")
            .unwrap();
        let _ = c2.read(&mut scratch).await.unwrap();
        let _ = both_connected_tx.send(());

        assert!(
            tokio::time::timeout(Duration::from_millis(40), listener.accept())
                .await
                .is_err(),
            "third background request must queue when concurrency is 2"
        );

        let body = response("{\"private\":[]}", "stop");
        let http = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
        c1.write_all(http.as_bytes()).await.unwrap();
        drop(c1);

        let (mut c3, _) = listener.accept().await.unwrap();
        let _ = c3.read(&mut scratch).await.unwrap();
        c2.write_all(http.as_bytes()).await.unwrap();
        c3.write_all(http.as_bytes()).await.unwrap();
    });

    let model = Arc::new(QwenModel::new(config(socket, 4096)).unwrap());
    let m1 = model.clone();
    let m2 = model.clone();
    let m3 = model.clone();
    let h1 = tokio::spawn(async move {
        m1.complete("extract_private_memory", json!({"n":1}), Duration::from_secs(2))
            .await
    });
    let h2 = tokio::spawn(async move {
        m2.complete("extract_private_memory", json!({"n":2}), Duration::from_secs(2))
            .await
    });
    both_connected_rx.await.unwrap();
    let h3 = tokio::spawn(async move {
        m3.complete("extract_private_memory", json!({"n":3}), Duration::from_secs(2))
            .await
    });
    h1.await.unwrap().unwrap();
    h2.await.unwrap().unwrap();
    h3.await.unwrap().unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn streaming_sse_bounds_content_bytes_not_sse_envelope_bytes() {
    let temp = TempDir::new().unwrap();
    let socket = temp.path().join("sse-cap.sock");
    let listener = UnixListener::bind(&socket).unwrap();

    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut scratch = [0_u8; 4096];
        let _ = stream.read(&mut scratch).await.unwrap();
        let mut sse_body = String::new();
        let payload = "A".repeat(120);
        for ch in payload.chars() {
            sse_body.push_str(&format!(
                "data: {{\"id\":\"chatcmpl-test\",\"object\":\"chat.completion.chunk\",\"created\":1700000000,\"model\":\"Qwen3.5-4B-llm\",\"system_fingerprint\":\"b5166\",\"choices\":[{{\"index\":0,\"delta\":{{\"content\":\"{ch}\"}},\"finish_reason\":null}}]}}\n\n"
            ));
        }
        sse_body.push_str("data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n");
        assert!(sse_body.len() > 15_000);
        let http = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n{sse_body}"
        );
        stream.write_all(http.as_bytes()).await.unwrap();
        drop(stream);

        let (mut stream, _) = listener.accept().await.unwrap();
        let _ = stream.read(&mut scratch).await.unwrap();
        let big_piece = "B".repeat(600);
        let sse_over = format!(
            "data: {{\"choices\":[{{\"index\":0,\"delta\":{{\"content\":\"{big_piece}\"}},\"finish_reason\":\"stop\"}}]}}\n\ndata: [DONE]\n\n"
        );
        let http = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n{sse_over}"
        );
        let _ = stream.write_all(http.as_bytes()).await;
    });

    let model = QwenModel::new(config(socket, 512)).unwrap();
    let ok = model
        .complete("note_compress", json!({}), Duration::from_secs(2))
        .await
        .unwrap();
    assert_eq!(ok, json!("A".repeat(120)));

    let err = model
        .complete("note_compress", json!({}), Duration::from_secs(2))
        .await
        .unwrap_err();
    assert!(matches!(err, Error::Capacity));
    server.await.unwrap();
}

#[tokio::test]
async fn max_context_tokens_defaults_to_4096_and_validates_bounds() {
    let mut cfg = config(PathBuf::from("/tmp/dummy.sock"), 4096);
    assert_eq!(cfg.max_context_tokens, 4096);
    assert!(QwenModel::new(cfg.clone()).is_ok());
    cfg.max_context_tokens = 512;
    assert!(QwenModel::new(cfg.clone()).is_err());
    cfg.max_context_tokens = 8192;
    assert!(QwenModel::new(cfg).is_ok());
}

#[tokio::test]
async fn proactive_budget_trims_tail_memories_preserving_labels_and_output_reserve() {
    let (_temp, model, server) = fixture(
        response("{\"triggers\":[],\"merges\":[],\"deletes\":[]}", "stop"),
        200,
        Duration::ZERO,
    )
    .await;
    let long_memories: Vec<Value> = (0..30)
        .map(|i| {
            json!({
                "id": format!("c{i}"),
                "text": format!("记忆条目{i}：{}", "这是一段很长的家庭生活记录和习惯说明内容".repeat(6)),
                "recall_triggers": ["关键词甲", "关键词乙", "关键词丙", "关键词丁"],
                "validity_date": "",
                "create_time": "2026/12/01",
                "updated_at_ms": 1797400000000i64 + i as i64,
            })
        })
        .collect();
    let payload = json!({
        "lang": "zh-Hans",
        "dialogue": [{"seq": 1, "role": "user", "content": "补充一下今晚聚餐安排"}],
        "memory": long_memories,
        "limits": {"memory_text_bytes": 200}
    });
    let out = model
        .complete("dream_consolidate", payload, Duration::from_secs(2))
        .await
        .unwrap();
    assert_eq!(out["merges"], json!([]));
    let req = server.await.unwrap();
    let user_content = req["messages"][1]["content"].as_str().unwrap();
    let parsed: Value = serde_json::from_str(user_content).unwrap();
    let sent_mem = parsed["memory"].as_array().unwrap();
    assert!(sent_mem.len() < 30, "expected proactive trim below 30, got {}", sent_mem.len());
    assert!(!sent_mem.is_empty());
    assert_eq!(sent_mem[0]["id"], "c0");
    let max_tok = req["max_tokens"].as_u64().unwrap() as u32;
    assert!(max_tok >= 640, "expected output reserve >= 640, got {max_tok}");
    let sys_tok = agent_session_service::model::estimate_tokens(
        req["messages"][0]["content"].as_str().unwrap(),
    );
    let usr_tok = agent_session_service::model::estimate_tokens(user_content);
    assert!(sys_tok + usr_tok + max_tok <= 4096, "sys={sys_tok} usr={usr_tok} out={max_tok}");
}

#[tokio::test]
async fn http_500_token_overflow_trims_input_and_retries_to_success() {
    let temp = tempfile::tempdir().unwrap();
    let socket = temp.path().join("overflow.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let server = tokio::spawn(async move {
        let mut captured = Vec::new();
        for attempt in 0..2 {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            let header_end = loop {
                let n = stream.read(&mut chunk).await.unwrap();
                assert!(n > 0);
                buf.extend_from_slice(&chunk[..n]);
                if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    break pos + 4;
                }
            };
            let header_str = String::from_utf8_lossy(&buf[..header_end]);
            let content_len = header_str
                .lines()
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.eq_ignore_ascii_case("content-length")
                        .then(|| v.trim().parse::<usize>().ok())
                        .flatten()
                })
                .unwrap_or(0);
            while buf.len() < header_end + content_len {
                let n = stream.read(&mut chunk).await.unwrap();
                assert!(n > 0);
                buf.extend_from_slice(&chunk[..n]);
            }
            let req: Value = serde_json::from_slice(&buf[header_end..header_end + content_len]).unwrap();
            captured.push(req);
            if attempt == 0 {
                let err_body = r#"{"error":{"message":"exceed_context_size_error: request exceeds n_ctx 4096 tokens"}}"#;
                let resp = format!(
                    "HTTP/1.1 500 Internal Server Error\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    err_body.len(),
                    err_body
                );
                stream.write_all(resp.as_bytes()).await.unwrap();
            } else {
                let ok_body = response("{\"private\":[]}", "stop");
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    ok_body.len(),
                    ok_body
                );
                stream.write_all(resp.as_bytes()).await.unwrap();
            }
        }
        captured
    });
    let mut cfg = config(socket, 65536);
    cfg.max_context_tokens = 8192;
    let model = QwenModel::new(cfg).unwrap();
    let memories: Vec<Value> = (0..20)
        .map(|i| {
            json!({
                "id": format!("c{i}"),
                "text": format!("私有记忆条目编号{i}，记录用户生活偏好和日程安排信息。"),
                "recall_triggers": ["偏好", "日程"],
                "validity_date": "",
                "create_time": "2026/12/01",
                "updated_at_ms": 1797400000000i64 + i as i64,
            })
        })
        .collect();
    let payload = json!({
        "lang": "zh-Hans",
        "messages": [{"role": "user", "content": "以后周五晚上都要去打羽毛球"}],
        "memory": memories,
        "limits": {"memory_text_bytes": 200}
    });
    let out = model
        .complete("extract_private_memory", payload, Duration::from_secs(2))
        .await
        .unwrap();
    assert_eq!(out, json!({"private": []}));
    let captured = server.await.unwrap();
    assert_eq!(captured.len(), 2);
    let m1: Value = serde_json::from_str(captured[0]["messages"][1]["content"].as_str().unwrap()).unwrap();
    let m2: Value = serde_json::from_str(captured[1]["messages"][1]["content"].as_str().unwrap()).unwrap();
    let len1 = m1["memory"].as_array().unwrap().len();
    let len2 = m2["memory"].as_array().unwrap().len();
    assert!(len2 < len1, "expected trimmed memory list on 500 retry: {len1} -> {len2}");
    if len2 > 0 {
        assert_eq!(m2["memory"][0]["id"], "c0");
    }
}
