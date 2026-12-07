//! Bounded local model I/O. Prompts describe data transforms; callers own policy.
use crate::error::{Error, Result};
use async_trait::async_trait;
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::{client::conn::http1, Request};
use hyper_util::rt::TokioIo;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};

mod json_recovery;
mod output_normalize;
use tokio::{
    net::UnixStream,
    sync::{Notify, Semaphore},
    time::{timeout_at, Instant},
};

#[async_trait]
pub trait Model: Send + Sync {
    async fn complete(&self, task: &str, input: Value, budget: Duration) -> Result<Value>;
}

pub(crate) const RETRY_MESSAGES_KEY: &str = "_retry_messages";

/// Start the model conversation with the exact task request as the first user
/// turn. Semantic retry callers append the invalid assistant output and a user
/// correction turn, preserving the complete round across every retry.
pub(crate) fn start_conversation(input: &Value) -> Value {
    Value::Array(vec![json!({
        "role": "user",
        "content": serde_json::to_string(input).unwrap_or_else(|_| "{}".into()),
    })])
}

pub(crate) fn append_correction(
    conversation: &mut Value,
    output: &Value,
    error: &Value,
) -> Result<()> {
    let turns = conversation.as_array_mut().ok_or(Error::ModelOutput)?;
    turns.push(json!({
        "role": "assistant",
        "content": serde_json::to_string(output)?,
    }));
    turns.push(json!({
        "role": "user",
        "content": serde_json::to_string(&json!({
            "type": "model_output_correction",
            "diagnostic": error,
            "requirements": "Use the original task request and the rejected assistant output. Return one complete corrected JSON object only. Preserve evidence, identifiers, negation, numbers and facts; do not invent data.",
        }))?,
    }));
    Ok(())
}

pub(crate) fn with_conversation(mut input: Value, conversation: &Value) -> Value {
    if let Some(object) = input.as_object_mut() {
        object.insert(RETRY_MESSAGES_KEY.into(), conversation.clone());
    }
    input
}

pub(crate) fn normalize_output(task: &str, value: Value) -> Value {
    output_normalize::task_output(task, value)
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ModelConfig {
    pub socket_path: PathBuf,
    pub endpoint: String,
    pub model: String,
    pub app_id: Option<String>,
    pub openid_env: Option<String>,
    pub max_response_bytes: usize,
    #[serde(default = "default_json_repair_retries")]
    pub json_repair_retries: u8,
    #[serde(default)]
    pub token_limits: TokenLimits,
    #[serde(default)]
    pub slots: SlotRouting,
    #[serde(default)]
    pub background_concurrency: Option<usize>,
}

/// Deployment-owned optional slot routing; omitted slots (`None`) let the model server
/// assign a slot automatically. All JSON repair requests retain their task slot.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct SlotRouting {
    pub maintenance: Option<u8>,
    pub recall: Option<u8>,
    pub notes: Option<u8>,
}
impl Default for SlotRouting {
    fn default() -> Self {
        Self {
            maintenance: Some(3),
            recall: None,
            notes: None,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct TokenLimits {
    pub extract_public_memory: u32,
    pub extract_private_memory: u32,
    pub note_refine: u32,
    pub note_compress: u32,
    pub dream_consolidate: u32,
    pub search_plan: u32,
    pub select_memory: u32,
}
impl Default for TokenLimits {
    fn default() -> Self {
        Self {
            extract_public_memory: 3072,
            extract_private_memory: 3072,
            note_refine: 2048,
            note_compress: 2048,
            dream_consolidate: 4096,
            search_plan: 128,
            select_memory: 128,
        }
    }
}

fn default_json_repair_retries() -> u8 {
    2
}

pub struct QwenModel {
    config: ModelConfig,
    openid: Option<hyper::header::HeaderValue>,
    foreground: Semaphore,
    background: Semaphore,
    notes: Semaphore,
    fg_pending: AtomicUsize,
    fg_idle: Notify,
}

struct FgGuard<'a> {
    pending: &'a AtomicUsize,
    idle: &'a Notify,
}

impl<'a> FgGuard<'a> {
    fn enter(pending: &'a AtomicUsize, idle: &'a Notify) -> Self {
        pending.fetch_add(1, Ordering::AcqRel);
        Self { pending, idle }
    }
}

impl Drop for FgGuard<'_> {
    fn drop(&mut self) {
        if self.pending.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.idle.notify_waiters();
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RequestMode {
    Initial,
    SemanticCorrection,
    JsonRepair,
}

fn attach_semantic_feedback(
    turns: &mut Vec<Value>,
    correction: Option<Value>,
    latest_rejection: Option<Value>,
) {
    if correction.is_none() && latest_rejection.is_none() {
        return;
    }
    if let Some(last) = turns
        .last_mut()
        .filter(|turn| turn.get("role").and_then(Value::as_str) == Some("user"))
    {
        if let Some(content) = last.get("content").and_then(Value::as_str) {
            if let Ok(mut parsed) = serde_json::from_str::<Value>(content) {
                if let Some(obj) = parsed.as_object_mut() {
                    if let Some(ref c) = correction {
                        obj.insert("correction".into(), c.clone());
                    }
                    if let Some(ref r) = latest_rejection {
                        obj.insert("latest_rejection".into(), r.clone());
                    }
                    if let Ok(serialized) = serde_json::to_string(&parsed) {
                        last["content"] = Value::String(serialized);
                        return;
                    }
                }
            }
        }
    }
    let mut payload = serde_json::Map::new();
    payload.insert("type".into(), json!("model_output_correction"));
    if let Some(c) = correction {
        payload.insert("correction".into(), c);
    }
    if let Some(r) = latest_rejection {
        payload.insert("latest_rejection".into(), r);
    }
    turns.push(json!({
        "role": "user",
        "content": serde_json::to_string(&Value::Object(payload)).unwrap_or_else(|_| "{}".into()),
    }));
}

impl QwenModel {
    pub fn new(config: ModelConfig) -> Result<Self> {
        Self::with_maintenance_workers(config, 2)
    }
    pub fn with_maintenance_workers(config: ModelConfig, workers: usize) -> Result<Self> {
        if !(1..=4).contains(&workers) {
            return Err(Error::Invalid("maintenance_workers"));
        }
        let background_concurrency = config.background_concurrency.unwrap_or(workers);
        if !(1..=16).contains(&background_concurrency) {
            return Err(Error::Invalid("invalid_model_config"));
        }
        if [
            config.slots.maintenance,
            config.slots.recall,
            config.slots.notes,
        ]
        .into_iter()
        .flatten()
        .any(|slot| slot > 63)
            || config.json_repair_retries > 2
            || !config.socket_path.is_absolute()
            || config.socket_path.as_os_str().is_empty()
            || !config.endpoint.starts_with('/')
            || config.endpoint.starts_with("//")
            || config.endpoint.parse::<hyper::Uri>().is_err()
            || config.model.trim().is_empty()
            || config.model.len() > 128
            || !(256..=4 * 1024 * 1024).contains(&config.max_response_bytes)
            || [
                config.token_limits.extract_public_memory,
                config.token_limits.extract_private_memory,
                config.token_limits.note_refine,
                config.token_limits.note_compress,
                config.token_limits.dream_consolidate,
                config.token_limits.search_plan,
                config.token_limits.select_memory,
            ]
            .into_iter()
            .any(|limit| !(16..=8192).contains(&limit))
        {
            return Err(Error::Invalid("invalid_model_config"));
        }
        if let Some(app) = config.app_id.as_deref() {
            hyper::header::HeaderValue::from_str(app)
                .map_err(|_| Error::Invalid("invalid_model_app_id"))?;
        }
        let openid = config
            .openid_env
            .as_deref()
            .map(|name| {
                if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                {
                    return Err(Error::Invalid("invalid_model_identity_env"));
                }
                let value =
                    std::env::var(name).map_err(|_| Error::Invalid("missing_model_identity"))?;
                if value.trim().is_empty() {
                    return Err(Error::Invalid("missing_model_identity"));
                }
                hyper::header::HeaderValue::from_str(&value)
                    .map_err(|_| Error::Invalid("invalid_model_identity"))
            })
            .transpose()?;
        Ok(Self {
            config,
            openid,
            foreground: Semaphore::new(2),
            background: Semaphore::new(background_concurrency),
            notes: Semaphore::new(1),
            fg_pending: AtomicUsize::new(0),
            fg_idle: Notify::new(),
        })
    }

    async fn request(
        &self,
        task: &str,
        input: Value,
        conversation: &[Value],
        mode: RequestMode,
    ) -> Result<String> {
        let (prompt, foreground) = prompt(task)?;
        let lang = input
            .get("lang")
            .and_then(Value::as_str)
            .filter(|v| matches!(*v, "zh-Hans" | "en" | "de"))
            .unwrap_or("zh-Hans");
        let language_instruction = format!(
            "\n\n## Language\nUse lang={lang}. All natural-language fields must use that language and preserve names, numbers, negation, and quoted evidence. JSON keys and enum values remain exactly as specified."
        );
        let prompt = match mode {
            RequestMode::Initial => format!("{prompt}{language_instruction}"),
            RequestMode::SemanticCorrection => format!(
                "{prompt}{language_instruction}\n本次为业务校验纠错。请结合此前对话中的原始输入、被拒输出、latest_rejection 诊断信息与 correction 要求修正语义、字段、ID或证据；仅输出符合本任务契约的单个完整 JSON 对象，不可编造事实或复述诊断信息。"
            ),
            RequestMode::JsonRepair => format!(
                "{prompt}{language_instruction}\n本次为JSON格式纠正。请根据诊断信息（model_json_correction）严格按原输出要求重新输出一个完整合法的 JSON 对象，只含必要字段；不可复述诊断信息、添加说明或虚构事实。"
            ),
        };
        let (tokens, slot) = match task {
            "extract_public_memory" => (
                self.config.token_limits.extract_public_memory,
                self.config.slots.maintenance,
            ),
            "extract_private_memory" => (
                self.config.token_limits.extract_private_memory,
                self.config.slots.maintenance,
            ),
            "note_refine" => (
                self.config.token_limits.note_refine,
                self.config.slots.notes,
            ),
            "note_compress" => (
                self.config.token_limits.note_compress,
                self.config.slots.notes,
            ),
            "dream_consolidate" => (
                self.config.token_limits.dream_consolidate,
                self.config.slots.maintenance,
            ),
            "search_plan" => (
                self.config.token_limits.search_plan,
                self.config.slots.recall,
            ),
            "select_memory" => (
                self.config.token_limits.select_memory,
                self.config.slots.recall,
            ),
            _ => return Err(Error::Invalid("unknown_model_task")),
        };
        let queued_at = Instant::now();
        let (_fg_guard, _notes_permit, _permit) = if foreground {
            let guard = FgGuard::enter(&self.fg_pending, &self.fg_idle);
            let permit = self.foreground.acquire().await.map_err(|_| Error::Model)?;
            (Some(guard), None, permit)
        } else {
            let notes_permit = if matches!(task, "note_refine" | "note_compress") {
                Some(self.notes.acquire().await.map_err(|_| Error::Model)?)
            } else {
                None
            };
            let permit = self.background.acquire().await.map_err(|_| Error::Model)?;
            loop {
                let notified = self.fg_idle.notified();
                if self.fg_pending.load(Ordering::Acquire) == 0 {
                    break;
                }
                notified.await;
            }
            (None, notes_permit, permit)
        };
        let queue_ms = queued_at.elapsed().as_millis();
        let wire_messages = if conversation.is_empty() {
            vec![json!({
                "role": "user",
                "content": serde_json::to_string(&input)?,
            })]
        } else {
            conversation.to_vec()
        };
        let wire_input = serde_json::to_vec(&wire_messages)?;
        if wire_input.len() > 1024 * 1024 {
            return Err(Error::Capacity);
        }
        tracing::debug!(
            stage = "model.admitted",
            task,
            foreground,
            slot = ?slot,
            queue_ms,
            input_bytes = wire_input.len(),
            prompt_bytes = prompt.len(),
            max_tokens = tokens
        );
        let mut request_messages = vec![json!({"role":"system", "content":prompt})];
        request_messages.extend(wire_messages);
        let mut body = json!({
            "model": self.config.model, "stream": true,
            "temperature": 0, "reasoning_effort": "none",
            "chat_template_kwargs": {"enable_thinking": false},
            "max_tokens": tokens, "n_predict": tokens,
            "messages": request_messages
        });
        if let Some(slot) = slot {
            body["id_slot"] = json!(slot);
        }
        let body = serde_json::to_vec(&body)?;
        let mut request = Request::builder()
            .method("POST")
            .uri(&self.config.endpoint)
            .header("host", "localhost")
            .header("content-type", "application/json")
            .header("accept", "text/event-stream")
            .header("connection", "close");
        if let Some(app) = self.config.app_id.as_deref() {
            request = request.header("x-ugreen-app-id", app);
        }
        if let Some(openid) = self.openid.as_ref() {
            request = request.header("x-openid", openid);
        }
        let request = request
            .body(Full::new(Bytes::from(body)))
            .map_err(|_| Error::Model)?;
        let stream = UnixStream::connect(&self.config.socket_path)
            .await
            .map_err(|_| Error::Model)?;
        let (mut sender, connection) = http1::handshake(TokioIo::new(stream))
            .await
            .map_err(|_| Error::Model)?;
        let operation = async {
            let io_started = Instant::now();
            let mut response = sender
                .send_request(request)
                .await
                .map_err(|_| Error::Model)?;
            if !response.status().is_success() {
                return Err(Error::Model);
            }
            let content_type = response
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .map(str::to_ascii_lowercase);
            let header_is_sse = content_type
                .as_deref()
                .is_some_and(|v| v.contains("text/event-stream"));
            let header_is_json = content_type
                .as_deref()
                .is_some_and(|v| v.contains("application/json"));
            let sse_wire_limit = self
                .config
                .max_response_bytes
                .saturating_mul(64)
                .clamp(4 * 1024 * 1024, 32 * 1024 * 1024);
            let header_limit = if header_is_sse {
                sse_wire_limit
            } else {
                self.config.max_response_bytes
            };
            if response
                .headers()
                .get("content-length")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.parse::<usize>().ok())
                .is_some_and(|n| n > header_limit)
            {
                return Err(Error::Capacity);
            }
            let mut raw_bytes = 0usize;
            let mut mode: Option<bool> = if header_is_sse {
                Some(true)
            } else if header_is_json {
                Some(false)
            } else {
                None
            };
            let mut json_buf = Vec::new();
            let mut sse = SseAccumulator::default();
            while let Some(frame) = response.body_mut().frame().await {
                let frame = frame.map_err(|_| Error::Model)?;
                if let Ok(data) = frame.into_data() {
                    raw_bytes = raw_bytes.saturating_add(data.len());
                    if mode.is_none() {
                        if raw_bytes > self.config.max_response_bytes {
                            return Err(Error::Capacity);
                        }
                        json_buf.extend_from_slice(&data);
                        if let Some(&first) = json_buf.iter().find(|b| !b.is_ascii_whitespace()) {
                            let is_sse = first != b'{';
                            mode = Some(is_sse);
                            if is_sse {
                                let initial = std::mem::take(&mut json_buf);
                                sse.push_bytes(&initial, self.config.max_response_bytes)?;
                                if sse.done {
                                    break;
                                }
                            }
                        }
                    } else if mode == Some(true) {
                        if raw_bytes > sse_wire_limit {
                            return Err(Error::Capacity);
                        }
                        sse.push_bytes(&data, self.config.max_response_bytes)?;
                        if sse.done {
                            break;
                        }
                    } else {
                        if raw_bytes > self.config.max_response_bytes {
                            return Err(Error::Capacity);
                        }
                        json_buf.extend_from_slice(&data);
                    }
                }
            }
            let content_bytes = if mode == Some(true) {
                sse.content.len()
            } else {
                json_buf.len()
            };
            let output = if mode == Some(true) {
                sse.finish(self.config.max_response_bytes)
            } else {
                parse_response(&json_buf)
            };
            tracing::debug!(
                stage = "model.response",
                task,
                io_ms = io_started.elapsed().as_millis(),
                response_bytes = raw_bytes,
                content_bytes,
                streaming = mode == Some(true),
                status = if output.is_ok() { "ok" } else { "invalid" }
            );
            output
        };
        tokio::pin!(connection, operation);
        // Poll the HTTP connection in this future: cancellation drops its socket
        // and no detached connection task survives the caller's deadline.
        tokio::select! {
            result = &mut operation => result,
            result = &mut connection => {
                result.map_err(|_| Error::Model)?;
                operation.await
            }
        }
    }
}

#[async_trait]
impl Model for QwenModel {
    async fn complete(&self, task: &str, input: Value, budget: Duration) -> Result<Value> {
        let start = Instant::now();
        let operation = async {
            let (task_input, mut transcript, semantic_retry) =
                if let Some(turns) = input.get(RETRY_MESSAGES_KEY).and_then(Value::as_array) {
                    let mut clean = input.clone();
                    let (correction, latest_rejection) = if let Some(object) = clean.as_object_mut()
                    {
                        object.remove(RETRY_MESSAGES_KEY);
                        (
                            object.remove("correction"),
                            object.remove("latest_rejection"),
                        )
                    } else {
                        (None, None)
                    };
                    let mut turns = turns.clone();
                    attach_semantic_feedback(&mut turns, correction, latest_rejection);
                    (clean, turns, true)
                } else {
                    let initial = vec![json!({
                        "role": "user",
                        "content": serde_json::to_string(&input)?,
                    })];
                    (input.clone(), initial, false)
                };
            let mut last_error = String::new();
            for attempt in 0..=self.config.json_repair_retries {
                let mode = if attempt > 0 {
                    RequestMode::JsonRepair
                } else if semantic_retry {
                    RequestMode::SemanticCorrection
                } else {
                    RequestMode::Initial
                };
                let raw = self
                    .request(task, task_input.clone(), &transcript, mode)
                    .await?;
                if task == "note_compress" {
                    let text = raw.trim();
                    return if text.is_empty() || text.contains('\0') {
                        Err(Error::ModelOutput)
                    } else {
                        Ok(Value::String(text.to_owned()))
                    };
                }
                match json_recovery::recover(task, &raw) {
                    Ok(recovered) => {
                        tracing::debug!(
                            stage = "model.json",
                            task,
                            attempt,
                            recovery = recovered.stage
                        );
                        return Ok(recovered.value);
                    }
                    Err(failure) => {
                        last_error = failure.original_error;
                        if attempt >= self.config.json_repair_retries {
                            break;
                        }
                        transcript.push(json!({"role": "assistant", "content": raw}));
                        transcript.push(json!({
                            "role": "user",
                            "content": serde_json::to_string(&json!({
                                "type": "model_json_correction",
                                "diagnostic": {
                                    "original_error": last_error,
                                    "attempt": attempt,
                                },
                                "requirements": "Inspect the original request and rejected assistant output. Return exactly one complete JSON object in the requested task shape. All fields present in the task contract must be present; omitted fields may later default to empty values.",
                            }))?
                        }));
                        tracing::warn!(
                            stage = "model.json",
                            task,
                            attempt,
                            recovery = "model_retry"
                        );
                    }
                }
            }
            tracing::debug!(stage = "model.json", task, recovery = "failed", error = %last_error);
            Err(Error::ModelOutput)
        };
        let result = match timeout_at(start + budget, operation).await {
            Ok(result) => result,
            Err(_) => Err(Error::Deadline),
        };
        tracing::debug!(
            stage = "model.complete",
            task,
            elapsed_ms = start.elapsed().as_millis(),
            status = if result.is_ok() { "ok" } else { "error" }
        );
        result
    }
}

fn prompt(task: &str) -> Result<(&'static str, bool)> {
    match task {
        "extract_public_memory" => Ok((include_str!("../prompts/extract_public_memory.md"), false)),
        "extract_private_memory" => {
            Ok((include_str!("../prompts/extract_private_memory.md"), false))
        }
        "note_refine" => Ok((include_str!("../prompts/note_refine.md"), false)),
        "note_compress" => Ok((include_str!("../prompts/note_compress.md"), false)),
        "dream_consolidate" => Ok((include_str!("../prompts/dream_consolidate.md"), false)),

        "search_plan" => Ok((include_str!("../prompts/search_plan.md"), true)),
        "select_memory" => Ok((include_str!("../prompts/select_memory.md"), true)),
        _ => Err(Error::Invalid("unknown_model_task")),
    }
}

#[derive(Default)]
struct SseAccumulator {
    line_buf: Vec<u8>,
    content: String,
    finish_reason: Option<String>,
    done: bool,
}

impl SseAccumulator {
    fn push_bytes(&mut self, data: &[u8], max_content_bytes: usize) -> Result<()> {
        let max_line_bytes = max_content_bytes.saturating_mul(4).max(64 * 1024);
        self.line_buf.extend_from_slice(data);
        while let Some(pos) = self.line_buf.iter().position(|&b| b == b'\n') {
            let mut line: Vec<u8> = self.line_buf.drain(..=pos).collect();
            while matches!(line.last(), Some(b'\n' | b'\r')) {
                line.pop();
            }
            self.process_line(&line, max_content_bytes)?;
            if self.done {
                break;
            }
        }
        if self.line_buf.len() > max_line_bytes {
            return Err(Error::Capacity);
        }
        Ok(())
    }

    fn process_line(&mut self, line: &[u8], max_content_bytes: usize) -> Result<()> {
        let text = std::str::from_utf8(line).map_err(|_| Error::ModelOutput)?;
        let trimmed = text.trim();
        if trimmed.is_empty() || trimmed.starts_with(':') {
            return Ok(());
        }
        let Some(payload) = trimmed.strip_prefix("data:") else {
            return Ok(());
        };
        let payload = payload.trim();
        if payload.is_empty() {
            return Ok(());
        }
        if payload == "[DONE]" {
            self.done = true;
            return Ok(());
        }
        let chunk = json_recovery::strict_json(payload.as_bytes())?;
        let choices = chunk
            .get("choices")
            .and_then(Value::as_array)
            .ok_or(Error::ModelOutput)?;
        if choices.is_empty() {
            // Usage-only trailing chunk emitted by some OpenAI-compatible servers.
            return Ok(());
        }
        if choices.len() != 1 {
            return Err(Error::ModelOutput);
        }
        if let Some(reason) = choices[0].get("finish_reason").and_then(Value::as_str) {
            self.finish_reason = Some(reason.to_owned());
        }
        let delta = choices[0]
            .get("delta")
            .or_else(|| choices[0].get("message"));
        if let Some(delta) = delta {
            if delta
                .get("tool_calls")
                .is_some_and(|v| !v.is_null() && v.as_array().is_none_or(|a| !a.is_empty()))
            {
                return Err(Error::ModelOutput);
            }
            if let Some(piece) = delta.get("content").and_then(Value::as_str) {
                self.content.push_str(piece);
                if self.content.len() > max_content_bytes {
                    return Err(Error::Capacity);
                }
            }
        }
        Ok(())
    }

    fn finish(mut self, max_content_bytes: usize) -> Result<String> {
        if !self.done && !self.line_buf.is_empty() {
            let mut trailing = std::mem::take(&mut self.line_buf);
            while matches!(trailing.last(), Some(b'\n' | b'\r')) {
                trailing.pop();
            }
            self.process_line(&trailing, max_content_bytes)?;
        }
        if self.finish_reason.as_deref() != Some("stop") {
            return Err(Error::ModelOutput);
        }
        Ok(self.content)
    }
}

fn parse_response(bytes: &[u8]) -> Result<String> {
    let response = json_recovery::strict_json(bytes)?;
    let choices = response
        .get("choices")
        .and_then(Value::as_array)
        .ok_or(Error::ModelOutput)?;
    if choices.len() != 1 || choices[0].get("finish_reason").and_then(Value::as_str) != Some("stop")
    {
        return Err(Error::ModelOutput);
    }
    let message = choices[0].get("message").ok_or(Error::ModelOutput)?;
    if message
        .get("tool_calls")
        .is_some_and(|v| !v.is_null() && v.as_array().is_none_or(|a| !a.is_empty()))
    {
        return Err(Error::ModelOutput);
    }
    message
        .get("content")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or(Error::ModelOutput)
}
