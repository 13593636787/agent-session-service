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
    json!({"choices":[{"finish_reason":finish,"message":{"role":"assistant","content":content}}]})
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
    assert_eq!(request["max_tokens"], 128);
    assert_eq!(request["n_predict"], 128);
    assert_eq!(request["stream"], false);
    assert_eq!(request["id_slot"], 0);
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
    assert_eq!(request["max_tokens"], 4096);
    assert_eq!(request["n_predict"], 4096);
    assert!(request["messages"][0]["content"]
        .as_str()
        .unwrap()
        .contains("## Responsibilities"));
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
        QwenModel::new(value),
        Err(Error::Invalid("invalid_model_app_id"))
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
        // Keep the background connection occupied beyond the second request's
        // budget, then exit. All test tasks are explicitly awaited below.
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
    for content in ["{\"ids\":[]}}", "{\"ids\":[]}}}"] {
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
        "{\"ids\":[]}}}}",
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
    cfg.json_repair_retries = 1;
    (temp, QwenModel::new(cfg).unwrap(), server)
}

#[tokio::test]
async fn retries_once_with_first_parse_error_and_exact_original_output() {
    let original = "{\"ids\":[broken";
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
    let retry: Value =
        serde_json::from_str(requests[1]["messages"][1]["content"].as_str().unwrap()).unwrap();
    assert_eq!(retry["json_repair"]["original_output"], original);
    assert_eq!(
        retry["json_repair"]["original_error"],
        serde_json::from_str::<Value>(original)
            .unwrap_err()
            .to_string()
    );
    assert_eq!(retry["original_input"]["query"], "原任务");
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
    let (_temp, model, server) =
        correction_fixture(vec!["broken", "still broken"], Duration::ZERO).await;
    assert!(matches!(
        model
            .complete("select_memory", json!({}), Duration::from_secs(1))
            .await,
        Err(Error::ModelOutput)
    ));
    assert_eq!(server.await.unwrap().len(), 2);
    let (_temp, model, server) =
        correction_fixture(vec!["broken", r#"{"ids":[]}"#], Duration::from_millis(150)).await;
    let started = tokio::time::Instant::now();
    assert!(matches!(
        model
            .complete("select_memory", json!({}), Duration::from_millis(50))
            .await,
        Err(Error::Deadline)
    ));
    assert!(started.elapsed() < Duration::from_millis(120));
    server.await.unwrap();
}

#[tokio::test]
async fn extract_public_and_private_use_maintenance_slot() {
    for task in ["extract_public_memory", "extract_private_memory"] {
        let (_temp, model, server) = fixture(response("{}", "stop"), 200, Duration::ZERO).await;
        model
            .complete(task, json!({}), Duration::from_secs(1))
            .await
            .unwrap();
        assert_eq!(server.await.unwrap()["id_slot"], 3);
    }
}
