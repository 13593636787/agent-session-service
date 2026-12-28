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
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex,
    },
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
    fn recall_circuit_breaker(&self) -> Option<Arc<ModelCircuitBreaker>> {
        None
    }
}

pub(crate) const RETRY_MESSAGES_KEY: &str = "_retry_messages";

pub(crate) fn start_conversation(input: &Value) -> Value {
    Value::Array(vec![json!({
        "role": "user",
        "content": serde_json::to_string(input).unwrap_or_else(|_| "{}".into()),
    })])
}

fn slim_diagnostic(error: &Value) -> Value {
    let mut slim = error.clone();
    if let Some(obj) = slim.as_object_mut() {
        obj.remove("original_output");
    }
    slim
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
            "diagnostic": slim_diagnostic(error),
            "requirements": "Fix only the reported error in the rejected assistant output above. Return one complete valid JSON object matching the task schema; never invent facts or IDs.",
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

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PromptLanguage {
    #[default]
    Auto,
    Zh,
    En,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PromptVersion {
    V1,
    #[default]
    V2,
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
    #[serde(default)]
    pub prompt_language: PromptLanguage,
    #[serde(default)]
    pub prompt_version: PromptVersion,
    #[serde(default = "default_max_context_tokens")]
    pub max_context_tokens: u32,
}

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
            extract_public_memory: 512,
            extract_private_memory: 768,
            note_refine: 384,
            note_compress: 1400,
            dream_consolidate: 1024,
            search_plan: 96,
            select_memory: 64,
        }
    }
}

pub const DEFAULT_MAX_CONTEXT_TOKENS: u32 = 4096;
const CONTEXT_SAFETY_MARGIN_TOKENS: u32 = 96;
const MAX_OVERFLOW_TRIM_RETRIES: u8 = 2;
const MAX_TRANSIENT_HTTP_RETRIES: u8 = 2;
const TRANSIENT_RETRY_BACKOFFS_MS: [u64; 2] = [150, 350];
const TRANSIENT_RETRY_MIN_REMAINING_MS: u64 = 400;
const MIN_CIRCUIT_DEADLINE_BUDGET: Duration = Duration::from_millis(1000);
const OMITTED_ASSISTANT_PLACEHOLDER: &str = "[omitted]";

fn default_max_context_tokens() -> u32 {
    DEFAULT_MAX_CONTEXT_TOKENS
}

fn default_json_repair_retries() -> u8 {
    2
}

pub fn estimate_tokens(text: &str) -> u32 {
    let mut sum = 0.0_f64;
    for ch in text.chars() {
        if matches!(ch, '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}') {
            sum += 0.68;
        } else if ch.is_ascii_digit() {
            sum += 0.40;
        } else if ch.is_ascii_alphabetic() || ch == ' ' {
            sum += 0.235;
        } else if ch.is_ascii() || matches!(ch, '\u{00c0}'..='\u{024f}') {
            sum += 0.38;
        } else {
            sum += 0.70;
        }
    }
    sum.ceil() as u32
}

fn estimate_messages_tokens(system_prompt: &str, wire_messages: &[Value]) -> u32 {
    let mut total = 16u32
        .saturating_add(8)
        .saturating_add(estimate_tokens(system_prompt));
    for m in wire_messages {
        let content = m.get("content").and_then(Value::as_str).unwrap_or_default();
        total = total
            .saturating_add(8)
            .saturating_add(estimate_tokens(content));
    }
    total
}

fn task_min_output_reserve(task: &str) -> u32 {
    match task {
        "dream_consolidate" => 640,
        "extract_private_memory" => 512,
        "extract_public_memory" => 384,
        "note_compress" => 1024,
        "note_refine" => 256,
        "search_plan" => 96,
        "select_memory" => 64,
        _ => 256,
    }
}

fn truncate_utf8_in_place(text: &mut String, max_bytes: usize) -> bool {
    if text.len() <= max_bytes {
        return false;
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    true
}

fn trim_json_payload_once(obj: &mut serde_json::Map<String, Value>, allow_empty_memory: bool) -> bool {
    if let Some(cands) = obj.get_mut("candidates").and_then(Value::as_object_mut) {
        if let Some((longest_key, longest_len)) = cands
            .iter()
            .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.len())))
            .filter(|(_, len)| *len > 256)
            .max_by_key(|(_, len)| *len)
        {
            if let Some(Value::String(s)) = cands.get_mut(&longest_key) {
                let target = (longest_len / 2).max(160);
                if truncate_utf8_in_place(s, target) {
                    return true;
                }
            }
        }
    }
    if let Some(mem) = obj.get_mut("memory").and_then(Value::as_array_mut) {
        if let Some((longest_idx, longest_len)) = mem
            .iter()
            .enumerate()
            .filter_map(|(i, v)| v.get("text").and_then(Value::as_str).map(|s| (i, s.len())))
            .filter(|(_, len)| *len > 256)
            .max_by_key(|(_, len)| *len)
        {
            if let Some(Value::String(s)) = mem
                .get_mut(longest_idx)
                .and_then(Value::as_object_mut)
                .and_then(|o| o.get_mut("text"))
            {
                let target = (longest_len / 2).max(160);
                if truncate_utf8_in_place(s, target) {
                    return true;
                }
            }
        }
        let floor = usize::from(!allow_empty_memory);
        if mem.len() > floor {
            let drop_n = if mem.len() > 8 {
                (mem.len() / 4).max(1).min(mem.len() - floor)
            } else {
                1
            };
            mem.truncate(mem.len() - drop_n);
            return true;
        }
    }
    if let Some(cands) = obj.get_mut("candidates").and_then(Value::as_object_mut) {
        let floor = usize::from(!allow_empty_memory);
        if cands.len() > floor {
            let drop_n = if cands.len() > 8 {
                (cands.len() / 4).max(1).min(cands.len() - floor)
            } else {
                1
            };
            let mut ranked: Vec<(usize, String)> = cands
                .keys()
                .enumerate()
                .map(|(idx, k)| {
                    let ord = k
                        .strip_prefix('c')
                        .and_then(|n| n.parse::<usize>().ok())
                        .unwrap_or(usize::MAX - idx);
                    (ord, k.clone())
                })
                .collect();
            ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
            let mut removed = false;
            for (_, k) in ranked.into_iter().take(drop_n) {
                if cands.remove(&k).is_some() {
                    removed = true;
                }
            }
            if removed {
                return true;
            }
        }
    }
    if let Some(shared_val) = obj.get_mut("existing_shared") {
        if let Some(arr) = shared_val.as_array_mut() {
            if !arr.is_empty() {
                let drop_n = if arr.len() > 8 {
                    (arr.len() / 4).max(1)
                } else {
                    1
                };
                arr.truncate(arr.len().saturating_sub(drop_n));
                return true;
            }
        } else if let Some(shared) = shared_val.as_object_mut() {
            let largest = shared
                .iter()
                .filter_map(|(k, v)| v.as_array().map(|a| (a.len(), k.clone())))
                .filter(|(len, _)| *len > 0)
                .max_by_key(|(len, _)| *len)
                .map(|(_, k)| k);
            if let Some(k) = largest {
                if let Some(arr) = shared.get_mut(&k).and_then(Value::as_array_mut) {
                    arr.pop();
                    return true;
                }
            }
        }
    }
    if let Some(turns_val) = obj.get_mut("recent_turns") {
        if let Some(turns) = turns_val.as_array_mut() {
            if !turns.is_empty() {
                turns.remove(0);
                return true;
            }
        } else if let Some(turns_obj) = turns_val.as_object_mut() {
            if let Some(msgs) = turns_obj.get_mut("messages").and_then(Value::as_array_mut) {
                if !msgs.is_empty() {
                    msgs.remove(0);
                    turns_obj.insert("truncated".into(), Value::Bool(true));
                    return true;
                }
            }
        }
    }
    if let Some(dialogue) = obj.get_mut("dialogue").and_then(Value::as_array_mut) {
        if allow_empty_memory && dialogue.len() > 1 {
            dialogue.remove(0);
            return true;
        }
        if let Some(first) = dialogue.first_mut().and_then(Value::as_object_mut) {
            if let Some(content) = first.get("content").and_then(Value::as_str).map(str::to_owned) {
                if content.len() > 160 {
                    let mut next = content;
                    let target = (next.len() * 7 / 10).max(120);
                    if truncate_utf8_in_place(&mut next, target) {
                        first.insert("content".into(), Value::String(next));
                        return true;
                    }
                }
            }
        }
    }
    if let Some(msgs) = obj.get_mut("messages").and_then(Value::as_array_mut) {
        if let Some((idx, len)) = msgs
            .iter()
            .enumerate()
            .filter_map(|(i, m)| m.get("content").and_then(Value::as_str).map(|s| (i, s.len())))
            .filter(|(_, l)| *l > 160)
            .max_by_key(|(_, l)| *l)
        {
            if let Some(mobj) = msgs[idx].as_object_mut() {
                let mut next = mobj
                    .get("content")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let target = (len * 7 / 10).max(120);
                if truncate_utf8_in_place(&mut next, target) {
                    mobj.insert("content".into(), Value::String(next));
                    return true;
                }
            }
        }
    }
    for key in ["summary", "existing_notes", "notes", "text", "query", "content"] {
        if let Some(s) = obj.get(key).and_then(Value::as_str).map(str::to_owned) {
            if s.len() > 200 {
                let mut next = s;
                let target = (next.len() * 3 / 4).max(160);
                if truncate_utf8_in_place(&mut next, target) {
                    obj.insert(key.into(), Value::String(next));
                    return true;
                }
            }
        }
    }
    false
}

fn compact_correction_message(msg: &mut Value) -> bool {
    let Some(raw) = msg.get("content").and_then(Value::as_str).map(str::to_owned) else {
        return false;
    };
    let before_len = raw.len();
    if let Ok(Value::Object(mut obj)) = serde_json::from_str::<Value>(&raw) {
        let mut changed = false;
        for diag_key in ["diagnostic", "latest_rejection"] {
            if let Some(diag) = obj.get_mut(diag_key).and_then(Value::as_object_mut) {
                if diag.remove("rejected_output").is_some()
                    || diag.remove("original_output").is_some()
                    || diag.remove("valid_ids").is_some()
                {
                    changed = true;
                }
                if !changed {
                    for (_, v) in diag.iter_mut() {
                        if let Some(s) = v.as_str() {
                            if s.len() > 160 {
                                let mut next = s.to_owned();
                                if truncate_utf8_in_place(&mut next, 140) {
                                    *v = Value::String(next);
                                    changed = true;
                                }
                            }
                        }
                    }
                }
            }
        }
        if !changed {
            if let Some(req) = obj.get("requirements").and_then(Value::as_str) {
                let short = "Fix the error and return one valid JSON object.";
                if req.len() > short.len() {
                    obj.insert("requirements".into(), Value::String(short.into()));
                    changed = true;
                }
            }
        }
        if !changed {
            if let Some(corr) = obj.get("correction").and_then(Value::as_str) {
                if corr.len() > 160 {
                    let mut next = corr.to_owned();
                    if truncate_utf8_in_place(&mut next, 140) {
                        obj.insert("correction".into(), Value::String(next));
                        changed = true;
                    }
                }
            }
        }
        if changed {
            if let Ok(serialized) = serde_json::to_string(&Value::Object(obj)) {
                if serialized.len() < before_len {
                    if let Some(mobj) = msg.as_object_mut() {
                        mobj.insert("content".into(), Value::String(serialized));
                        return true;
                    }
                }
            }
        }
        return false;
    }
    if before_len > 200 {
        let mut next = raw;
        let target = (before_len * 3 / 4).max(160);
        if truncate_utf8_in_place(&mut next, target) {
            if let Some(mobj) = msg.as_object_mut() {
                mobj.insert("content".into(), Value::String(next));
                return true;
            }
        }
    }
    false
}

fn aggressive_trim_initial_message(first: &mut Value, allow_empty_memory: bool) -> bool {
    let Some(raw) = first.get("content").and_then(Value::as_str).map(str::to_owned) else {
        return false;
    };
    if let Ok(Value::Object(mut obj)) = serde_json::from_str::<Value>(&raw) {
        if trim_json_payload_once(&mut obj, allow_empty_memory) {
            if let Ok(serialized) = serde_json::to_string(&obj) {
                if let Some(mobj) = first.as_object_mut() {
                    mobj.insert("content".into(), Value::String(serialized));
                    return true;
                }
            }
        }
        let longest_key = obj
            .iter()
            .filter_map(|(k, v)| v.as_str().map(|s| (s.len(), k.clone())))
            .filter(|(len, _)| *len > 80)
            .max_by_key(|(len, _)| *len)
            .map(|(_, k)| k);
        if let Some(key) = longest_key {
            if let Some(s) = obj.get(&key).and_then(Value::as_str).map(str::to_owned) {
                let mut next = s;
                let target = (next.len() / 2).max(64);
                if truncate_utf8_in_place(&mut next, target) {
                    obj.insert(key, Value::String(next));
                    if let Ok(serialized) = serde_json::to_string(&obj) {
                        if let Some(mobj) = first.as_object_mut() {
                            mobj.insert("content".into(), Value::String(serialized));
                            return true;
                        }
                    }
                }
            }
        }
        if let Some(msgs) = obj.get_mut("messages").and_then(Value::as_array_mut) {
            if let Some((idx, len)) = msgs
                .iter()
                .enumerate()
                .filter_map(|(i, m)| m.get("content").and_then(Value::as_str).map(|s| (i, s.len())))
                .filter(|(_, l)| *l > 80)
                .max_by_key(|(_, l)| *l)
            {
                if let Some(mobj) = msgs[idx].as_object_mut() {
                    let mut next = mobj
                        .get("content")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned();
                    let target = (len / 2).max(64);
                    if truncate_utf8_in_place(&mut next, target) {
                        mobj.insert("content".into(), Value::String(next));
                        if let Ok(serialized) = serde_json::to_string(&obj) {
                            if let Some(first_obj) = first.as_object_mut() {
                                first_obj.insert("content".into(), Value::String(serialized));
                                return true;
                            }
                        }
                    }
                }
            }
        }
        return false;
    }
    if raw.len() > 80 {
        let mut next = raw;
        let target = (next.len() / 2).max(64);
        if truncate_utf8_in_place(&mut next, target) {
            if let Some(mobj) = first.as_object_mut() {
                mobj.insert("content".into(), Value::String(next));
                return true;
            }
        }
    }
    false
}

fn is_json_correction_message(msg: &Value) -> bool {
    msg.get("role").and_then(Value::as_str) == Some("user")
        && msg
            .get("content")
            .and_then(Value::as_str)
            .is_some_and(|raw| raw.contains("\"model_json_correction\""))
}

fn preserve_semantic_context_into_json_repair(wire_messages: &mut [Value]) {
    if wire_messages.len() <= 3 {
        return;
    }
    let last_idx = wire_messages.len() - 1;
    if !is_json_correction_message(&wire_messages[last_idx]) {
        return;
    }
    let dropped_semantic = wire_messages[2]
        .get("content")
        .and_then(Value::as_str)
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
        .and_then(|v| {
            let obj = v.as_object()?;
            let is_semantic = obj.get("type").and_then(Value::as_str)
                == Some("model_output_correction");
            if !is_semantic {
                return None;
            }
            let diag = obj
                .get("latest_rejection")
                .or_else(|| obj.get("diagnostic"))
                .cloned()?;
            Some(slim_diagnostic(&diag))
        });
    let Some(semantic_diag) = dropped_semantic else {
        return;
    };
    let Some(last_raw) = wire_messages[last_idx]
        .get("content")
        .and_then(Value::as_str)
        .map(str::to_owned)
    else {
        return;
    };
    if let Ok(Value::Object(mut obj)) = serde_json::from_str::<Value>(&last_raw) {
        obj.insert("prior_validation_error".into(), semantic_diag);
        if let Ok(serialized) = serde_json::to_string(&Value::Object(obj)) {
            if let Some(mobj) = wire_messages[last_idx].as_object_mut() {
                mobj.insert("content".into(), Value::String(serialized));
            }
        }
    }
}

fn fit_wire_messages_to_budget(
    system_prompt: &str,
    wire_messages: &mut Vec<Value>,
    max_input_tokens: u32,
    allow_empty_memory: bool,
) -> bool {
    let mut trimmed = false;
    for _ in 0..96 {
        if estimate_messages_tokens(system_prompt, wire_messages) <= max_input_tokens {
            break;
        }
        if wire_messages.len() > 3 {
            preserve_semantic_context_into_json_repair(wire_messages);
            wire_messages.drain(1..3);
            trimmed = true;
            continue;
        }
        if wire_messages.len() > 1 {
            let mut shrunk_assistant = false;
            for msg in wire_messages.iter_mut().skip(1) {
                if msg.get("role").and_then(Value::as_str) == Some("assistant") {
                    if let Some(c) = msg.get("content").and_then(Value::as_str).map(str::to_owned) {
                        if c.len() > 320 {
                            let mut next = c;
                            let target = (next.len() / 2).max(240);
                            if truncate_utf8_in_place(&mut next, target) {
                                if let Some(obj) = msg.as_object_mut() {
                                    obj.insert("content".into(), Value::String(next));
                                    shrunk_assistant = true;
                                    trimmed = true;
                                    break;
                                }
                            }
                        }
                    }
                }
            }
            if shrunk_assistant {
                continue;
            }
        }
        let mut payload_trimmed = false;
        if let Some(first) = wire_messages.first_mut() {
            if let Some(raw) = first.get("content").and_then(Value::as_str).map(str::to_owned) {
                if let Ok(Value::Object(mut obj)) = serde_json::from_str::<Value>(&raw) {
                    if trim_json_payload_once(&mut obj, allow_empty_memory) {
                        if let Ok(serialized) = serde_json::to_string(&Value::Object(obj)) {
                            if let Some(mobj) = first.as_object_mut() {
                                mobj.insert("content".into(), Value::String(serialized));
                                payload_trimmed = true;
                                trimmed = true;
                            }
                        }
                    }
                } else if raw.len() > 256 {
                    let mut next = raw;
                    let target = (next.len() * 3 / 4).max(200);
                    if truncate_utf8_in_place(&mut next, target) {
                        if let Some(mobj) = first.as_object_mut() {
                            mobj.insert("content".into(), Value::String(next));
                            payload_trimmed = true;
                            trimmed = true;
                        }
                    }
                }
            }
        }
        if payload_trimmed {
            continue;
        }
        if wire_messages.len() > 1 {
            let keep_last_assistant_for_json_repair = wire_messages
                .last()
                .is_some_and(is_json_correction_message);
            let last_assistant_idx = wire_messages.len().saturating_sub(2);
            let mut omitted_assistant = false;
            for (idx, msg) in wire_messages.iter_mut().enumerate().skip(1) {
                if msg.get("role").and_then(Value::as_str) == Some("assistant") {
                    if keep_last_assistant_for_json_repair && idx == last_assistant_idx {
                        continue;
                    }
                    let cur_len = msg.get("content").and_then(Value::as_str).map_or(0, str::len);
                    if cur_len > OMITTED_ASSISTANT_PLACEHOLDER.len() {
                        if let Some(obj) = msg.as_object_mut() {
                            obj.insert(
                                "content".into(),
                                Value::String(OMITTED_ASSISTANT_PLACEHOLDER.into()),
                            );
                            omitted_assistant = true;
                            trimmed = true;
                            break;
                        }
                    }
                }
            }
            if omitted_assistant {
                continue;
            }
            if let Some(last) = wire_messages.last_mut() {
                if last.get("role").and_then(Value::as_str) == Some("user")
                    && compact_correction_message(last)
                {
                    trimmed = true;
                    continue;
                }
            }
        }
        if wire_messages.len() > 1 || allow_empty_memory {
            if let Some(first) = wire_messages.first_mut() {
                if aggressive_trim_initial_message(first, allow_empty_memory) {
                    trimmed = true;
                    continue;
                }
            }
        }
        break;
    }
    trimmed
}

fn force_shrink_wire_messages(
    task: &str,
    system_prompt: &str,
    wire_messages: &mut Vec<Value>,
    factor_num: u32,
    factor_den: u32,
) -> bool {
    let before = estimate_messages_tokens(system_prompt, wire_messages);
    let sys_base = 24u32.saturating_add(estimate_tokens(system_prompt));
    let wire_only = before.saturating_sub(sys_base);
    if wire_only <= 48 {
        return false;
    }
    let target_wire = (wire_only.saturating_mul(factor_num) / factor_den).max(32);
    let target_total = sys_base.saturating_add(target_wire);
    let allow_empty_memory = !matches!(task, "select_memory" | "dream_consolidate");
    let changed =
        fit_wire_messages_to_budget(system_prompt, wire_messages, target_total, allow_empty_memory);
    let after = estimate_messages_tokens(system_prompt, wire_messages);
    changed && after < before
}

fn is_context_length_overflow(
    status: u16,
    body: &str,
    estimated_input_tokens: u32,
    effective_max_tokens: u32,
    max_context_tokens: u32,
) -> bool {
    let lower = body.to_ascii_lowercase();
    let explicit_signal = [
        "exceed_context_size",
        "exceeds the available context",
        "context size",
        "context length",
        "context_length_exceeded",
        "maximum context",
        "n_ctx",
        "too many tokens",
        "prompt is too long",
        "input is too long",
        "token limit",
        "tokens exceed",
        "exceeds maximum",
        "kv cache",
        "超上限",
        "超过上限",
        "超长",
    ]
    .iter()
    .any(|kw| lower.contains(kw));
    if matches!(status, 400 | 413 | 422 | 500) && explicit_signal {
        return true;
    }
    if status == 500 {
        let non_overflow_500 = [
            "bad gateway",
            "service unavailable",
            "gateway timeout",
            "upstream",
            "proxy",
            "connection refused",
            "connection reset",
            "invalid token",
            "token expired",
            "unauthorized",
            "authentication",
            "permission",
            "no available slot",
            "slot busy",
        ]
        .iter()
        .any(|kw| lower.contains(kw));
        if non_overflow_500 {
            return false;
        }
        let soft_signal = ["token", "context", "slot", "prompt"]
            .iter()
            .any(|kw| lower.contains(kw));
        if soft_signal {
            return true;
        }
        if lower.trim().is_empty()
            && estimated_input_tokens.saturating_add(effective_max_tokens)
                >= max_context_tokens.saturating_mul(3) / 4
        {
            return true;
        }
    }
    false
}

enum TransportError {
    ContextOverflow(u16, String),
    RetryableTransient {
        status: Option<u16>,
        reason: &'static str,
    },
    Other(Error),
}

fn is_retryable_http_status(status: u16) -> bool {
    matches!(status, 429 | 502 | 503 | 504)
}

fn is_retryable_connect_error(err: &std::io::Error) -> bool {
    matches!(
        err.kind(),
        std::io::ErrorKind::ConnectionReset
            | std::io::ErrorKind::ConnectionAborted
            | std::io::ErrorKind::Interrupted
            | std::io::ErrorKind::WouldBlock
            | std::io::ErrorKind::TimedOut
    )
}

fn is_foreground_task(task: &str) -> bool {
    matches!(task, "search_plan" | "select_memory")
}

fn is_known_task(task: &str) -> bool {
    matches!(
        task,
        "extract_public_memory"
            | "extract_private_memory"
            | "note_refine"
            | "note_compress"
            | "dream_consolidate"
            | "search_plan"
            | "select_memory"
    )
}

#[derive(Debug)]
struct CircuitState {
    epoch: u64,
    phase: CircuitPhase,
}

#[derive(Debug)]
enum CircuitPhase {
    Closed { consecutive_failures: u32 },
    Open { until: Instant, backoff_level: u32 },
    HalfOpen { probing: bool, backoff_level: u32 },
}

pub struct ModelCircuitBreaker {
    failure_threshold: u32,
    base_cooldown: Duration,
    max_cooldown: Duration,
    state: Mutex<CircuitState>,
}

pub struct CircuitPermit<'a> {
    breaker: &'a ModelCircuitBreaker,
    epoch: u64,
    is_probe: bool,
    settled: bool,
}

impl CircuitPermit<'_> {
    pub fn record_success(mut self) {
        self.settled = true;
        self.breaker.record_success(self.epoch);
    }

    pub fn record_infra_failure(mut self) {
        self.settled = true;
        self.breaker.record_infra_failure(self.epoch, self.is_probe);
    }

    pub fn record_non_infra_result(mut self) {
        self.settled = true;
        self.breaker.record_non_infra_result(self.epoch);
    }

    pub fn disarm(mut self) {
        self.settled = true;
        if self.is_probe {
            self.breaker.release_probe(self.epoch);
        }
    }
}

impl Drop for CircuitPermit<'_> {
    fn drop(&mut self) {
        if !self.settled && self.is_probe {
            self.breaker.release_probe(self.epoch);
        }
    }
}

impl ModelCircuitBreaker {
    pub fn new(failure_threshold: u32, base_cooldown: Duration, max_cooldown: Duration) -> Self {
        Self {
            failure_threshold: failure_threshold.max(1),
            base_cooldown,
            max_cooldown: max_cooldown.max(base_cooldown),
            state: Mutex::new(CircuitState {
                epoch: 0,
                phase: CircuitPhase::Closed {
                    consecutive_failures: 0,
                },
            }),
        }
    }

    pub fn default_recall() -> Self {
        Self::new(3, Duration::from_secs(20), Duration::from_secs(60))
    }

    pub fn default_background() -> Self {
        Self::new(3, Duration::from_secs(20), Duration::from_secs(60))
    }

    pub fn try_acquire(&self) -> Option<CircuitPermit<'_>> {
        let now = Instant::now();
        let mut guard = self.state.lock().ok()?;
        match guard.phase {
            CircuitPhase::Closed { .. } => Some(CircuitPermit {
                breaker: self,
                epoch: guard.epoch,
                is_probe: false,
                settled: false,
            }),
            CircuitPhase::Open {
                until,
                backoff_level,
            } => {
                if now >= until {
                    guard.epoch = guard.epoch.wrapping_add(1);
                    guard.phase = CircuitPhase::HalfOpen {
                        probing: true,
                        backoff_level,
                    };
                    Some(CircuitPermit {
                        breaker: self,
                        epoch: guard.epoch,
                        is_probe: true,
                        settled: false,
                    })
                } else {
                    None
                }
            }
            CircuitPhase::HalfOpen {
                probing,
                backoff_level,
            } => {
                if probing {
                    None
                } else {
                    guard.epoch = guard.epoch.wrapping_add(1);
                    guard.phase = CircuitPhase::HalfOpen {
                        probing: true,
                        backoff_level,
                    };
                    Some(CircuitPermit {
                        breaker: self,
                        epoch: guard.epoch,
                        is_probe: true,
                        settled: false,
                    })
                }
            }
        }
    }

    pub fn is_open(&self) -> bool {
        let now = Instant::now();
        let Ok(guard) = self.state.lock() else {
            return false;
        };
        matches!(guard.phase, CircuitPhase::Open { until, .. } if now < until)
    }

    fn release_probe(&self, epoch: u64) {
        if let Ok(mut guard) = self.state.lock() {
            if guard.epoch != epoch {
                return;
            }
            if let CircuitPhase::HalfOpen {
                probing: true,
                backoff_level,
            } = guard.phase
            {
                guard.phase = CircuitPhase::HalfOpen {
                    probing: false,
                    backoff_level,
                };
            }
        }
    }

    fn record_success(&self, epoch: u64) {
        if let Ok(mut guard) = self.state.lock() {
            if guard.epoch != epoch {
                return;
            }
            match guard.phase {
                CircuitPhase::HalfOpen { .. } => {
                    tracing::info!(stage = "model.circuit", state = "closed");
                    guard.epoch = guard.epoch.wrapping_add(1);
                    guard.phase = CircuitPhase::Closed {
                        consecutive_failures: 0,
                    };
                }
                CircuitPhase::Closed {
                    consecutive_failures,
                } => {
                    if consecutive_failures > 0 {
                        tracing::info!(stage = "model.circuit", state = "closed");
                    }
                    guard.phase = CircuitPhase::Closed {
                        consecutive_failures: 0,
                    };
                }
                CircuitPhase::Open { .. } => {}
            }
        }
    }

    fn record_non_infra_result(&self, epoch: u64) {
        if let Ok(mut guard) = self.state.lock() {
            if guard.epoch != epoch {
                return;
            }
            match guard.phase {
                CircuitPhase::HalfOpen { .. } => {
                    guard.epoch = guard.epoch.wrapping_add(1);
                    guard.phase = CircuitPhase::Closed {
                        consecutive_failures: 0,
                    };
                }
                CircuitPhase::Closed { .. } => {
                    guard.phase = CircuitPhase::Closed {
                        consecutive_failures: 0,
                    };
                }
                CircuitPhase::Open { .. } => {}
            }
        }
    }

    fn record_infra_failure(&self, epoch: u64, is_probe: bool) {
        let now = Instant::now();
        if let Ok(mut guard) = self.state.lock() {
            if guard.epoch != epoch {
                return;
            }
            match guard.phase {
                CircuitPhase::Closed {
                    consecutive_failures,
                } => {
                    let next = consecutive_failures.saturating_add(1);
                    if next >= self.failure_threshold {
                        let cooldown = self.base_cooldown.min(self.max_cooldown);
                        tracing::warn!(
                            stage = "model.circuit",
                            state = "open",
                            consecutive_failures = next,
                            cooldown_ms = cooldown.as_millis()
                        );
                        guard.epoch = guard.epoch.wrapping_add(1);
                        guard.phase = CircuitPhase::Open {
                            until: now + cooldown,
                            backoff_level: 1,
                        };
                    } else {
                        guard.phase = CircuitPhase::Closed {
                            consecutive_failures: next,
                        };
                    }
                }
                CircuitPhase::HalfOpen { backoff_level, .. } if is_probe => {
                    let next_level = backoff_level.saturating_add(1).min(4);
                    let mult = 1u32 << next_level.saturating_sub(1);
                    let cooldown = self
                        .base_cooldown
                        .saturating_mul(mult)
                        .min(self.max_cooldown);
                    tracing::warn!(
                        stage = "model.circuit",
                        state = "open",
                        backoff_level = next_level,
                        cooldown_ms = cooldown.as_millis()
                    );
                    guard.epoch = guard.epoch.wrapping_add(1);
                    guard.phase = CircuitPhase::Open {
                        until: now + cooldown,
                        backoff_level: next_level,
                    };
                }
                CircuitPhase::HalfOpen { .. } | CircuitPhase::Open { .. } => {}
            }
        }
    }
}

pub struct QwenModel {
    config: ModelConfig,
    openid: Option<hyper::header::HeaderValue>,
    foreground: Semaphore,
    background: Semaphore,
    notes: Semaphore,
    fg_pending: AtomicUsize,
    fg_idle: Notify,
    foreground_circuit: Arc<ModelCircuitBreaker>,
    background_circuit: Arc<ModelCircuitBreaker>,
    langfuse: crate::langfuse::LangfuseClient,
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
    let slim_rejection = latest_rejection.map(|r| slim_diagnostic(&r));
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
                    if let Some(ref r) = slim_rejection {
                        obj.remove("diagnostic");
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
    if let Some(r) = slim_rejection {
        payload.insert("latest_rejection".into(), r);
    }
    turns.push(json!({
        "role": "user",
        "content": serde_json::to_string(&Value::Object(payload)).unwrap_or_else(|_| "{}".into()),
    }));
}

impl ModelConfig {
    pub fn validate(&self, workers: usize) -> Result<()> {
        if !(1..=4).contains(&workers) {
            return Err(Error::Invalid("maintenance_workers"));
        }
        let background_concurrency = self.background_concurrency.unwrap_or(workers);
        if !(1..=16).contains(&background_concurrency) {
            return Err(Error::Invalid("invalid_model_config"));
        }
        if [
            self.slots.maintenance,
            self.slots.recall,
            self.slots.notes,
        ]
        .into_iter()
        .flatten()
        .any(|slot| slot > 63)
            || self.json_repair_retries > 2
            || !self.socket_path.is_absolute()
            || self.socket_path.as_os_str().is_empty()
            || !self.endpoint.starts_with('/')
            || self.endpoint.starts_with("//")
            || self.endpoint.parse::<hyper::Uri>().is_err()
            || self.model.trim().is_empty()
            || self.model.len() > 128
            || !(1024..=131_072).contains(&self.max_context_tokens)
            || !(256..=4 * 1024 * 1024).contains(&self.max_response_bytes)
            || [
                self.token_limits.extract_public_memory,
                self.token_limits.extract_private_memory,
                self.token_limits.note_refine,
                self.token_limits.note_compress,
                self.token_limits.dream_consolidate,
                self.token_limits.search_plan,
                self.token_limits.select_memory,
            ]
            .into_iter()
            .any(|limit| !(16..=8192).contains(&limit) || limit >= self.max_context_tokens)
        {
            return Err(Error::Invalid("invalid_model_config"));
        }
        if let Some(app) = self.app_id.as_deref() {
            hyper::header::HeaderValue::from_str(app)
                .map_err(|_| Error::Invalid("invalid_model_app_id"))?;
        }
        if let Some(name) = self.openid_env.as_deref() {
            if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
                return Err(Error::Invalid("invalid_model_identity_env"));
            }
        }
        Ok(())
    }
}

impl QwenModel {
    pub fn new(config: ModelConfig) -> Result<Self> {
        Self::with_maintenance_workers(config, 2)
    }
    pub fn with_maintenance_workers(config: ModelConfig, workers: usize) -> Result<Self> {
        config.validate(workers)?;
        let background_concurrency = config.background_concurrency.unwrap_or(workers);
        let openid = config
            .openid_env
            .as_deref()
            .map(|name| {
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
            foreground_circuit: Arc::new(ModelCircuitBreaker::default_recall()),
            background_circuit: Arc::new(ModelCircuitBreaker::default_background()),
            langfuse: crate::langfuse::LangfuseClient::disabled(),
        })
    }

    pub fn with_langfuse(mut self, langfuse: crate::langfuse::LangfuseClient) -> Self {
        self.langfuse = langfuse;
        self
    }

    pub fn foreground_circuit_breaker(&self) -> Arc<ModelCircuitBreaker> {
        self.foreground_circuit.clone()
    }

    pub fn background_circuit_breaker(&self) -> Arc<ModelCircuitBreaker> {
        self.background_circuit.clone()
    }

    pub fn with_circuit_breakers(
        mut self,
        foreground: Arc<ModelCircuitBreaker>,
        background: Arc<ModelCircuitBreaker>,
    ) -> Self {
        self.foreground_circuit = foreground;
        self.background_circuit = background;
        self
    }

    async fn request(
        &self,
        task: &str,
        input: Value,
        conversation: &[Value],
        mode: RequestMode,
        deadline: Instant,
        transport_started: &AtomicBool,
    ) -> Result<String> {
        let lang = input
            .get("lang")
            .and_then(Value::as_str)
            .and_then(crate::lang::Lang::parse)
            .unwrap_or(crate::lang::Lang::ZhHans);
        let use_english = match self.config.prompt_language {
            PromptLanguage::Auto => lang != crate::lang::Lang::ZhHans,
            PromptLanguage::Zh => false,
            PromptLanguage::En => true,
        };
        let (embedded_prompt, foreground) = prompt(task, use_english, self.config.prompt_version)?;
        let resolved_prompt = self
            .langfuse
            .resolve_prompt(task, use_english, embedded_prompt)
            .await;
        let prompt_base = resolved_prompt.text.as_str();
        let lang_code = lang.as_str();
        let lang_name = lang.display_name();
        let language_instruction = format!(
            "\n\n## Language\nTarget language: {lang_name} (lang={lang_code}). Write every natural-language field strictly in {lang_name} without translating into another language, and preserve names, numbers, negation, and verbatim quoted evidence. JSON keys and enum values remain exactly as specified."
        );
        let prompt = match (mode, use_english) {
            (RequestMode::Initial, _) => format!("{prompt_base}{language_instruction}"),
            (RequestMode::SemanticCorrection, false) => format!(
                "{prompt_base}{language_instruction}\n本次为业务校验纠错。请结合此前对话中的原始输入、被拒输出、latest_rejection 诊断信息与 correction 要求修正语义、字段、ID或证据；仅输出符合本任务契约的单个完整 JSON 对象，不可编造事实或复述诊断信息。"
            ),
            (RequestMode::SemanticCorrection, true) => format!(
                "{prompt_base}{language_instruction}\nThis is a validation correction pass. Inspect the original input, rejected output, latest_rejection diagnostics, and correction requirements to fix semantics, fields, IDs, or evidence. Output only one complete JSON object matching the task schema; never fabricate facts or echo diagnostics."
            ),
            (RequestMode::JsonRepair, false) => format!(
                "{prompt_base}{language_instruction}\n本次为JSON格式纠正。请根据诊断信息（model_json_correction）严格按原输出要求重新输出一个完整合法的 JSON 对象，只含必要字段；不可复述诊断信息、添加说明或虚构事实。"
            ),
            (RequestMode::JsonRepair, true) => format!(
                "{prompt_base}{language_instruction}\nThis is a JSON syntax repair pass. Using the model_json_correction diagnostic, return one complete valid JSON object with only the required task fields; never echo diagnostics, add commentary, or invent facts."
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
        transport_started.store(true, Ordering::Release);
        let mut wire_messages = if conversation.is_empty() {
            vec![json!({
                "role": "user",
                "content": serde_json::to_string(&input)?,
            })]
        } else {
            conversation.to_vec()
        };
        if conversation.is_empty() && serde_json::to_vec(&wire_messages)?.len() > 1024 * 1024 {
            return Err(Error::Capacity);
        }
        let min_out = task_min_output_reserve(task).min(tokens);
        let max_ctx = self.config.max_context_tokens;
        let max_in_budget = max_ctx.saturating_sub(min_out.saturating_add(CONTEXT_SAFETY_MARGIN_TOKENS));
        let proactive_trimmed =
            fit_wire_messages_to_budget(&prompt, &mut wire_messages, max_in_budget, false);
        let retry_round = if mode == RequestMode::Initial {
            0usize
        } else {
            conversation
                .iter()
                .filter(|m| m.get("role").and_then(Value::as_str) == Some("assistant"))
                .count()
                .max(1)
        };
        let temperature = match retry_round {
            0 => json!(0),
            1 => json!(0.15),
            _ => json!(0.30),
        };
        let start_utc = chrono::Utc::now();
        let io_wall = Instant::now();
        let mut overflow_trim_retries = 0u8;
        let mut transient_http_retries = 0u8;
        let mut last_overflow_status: Option<u16> = None;
        let mut final_estimated_input_tokens: u32 = 0;
        let mut final_effective_max_tokens: u32 = tokens;
        let mut trace_input_messages: Option<Value> = None;
        let transport_result: Result<(String, Option<crate::langfuse::TokenUsage>)> = loop {
            let wire_input = serde_json::to_vec(&wire_messages)?;
            if wire_input.len() > 1024 * 1024 {
                break Err(Error::Capacity);
            }
            let estimated_input_tokens = estimate_messages_tokens(&prompt, &wire_messages);
            let available_out = max_ctx.saturating_sub(estimated_input_tokens.saturating_add(32));
            let effective_max_tokens = tokens.min(available_out.max(16));
            final_estimated_input_tokens = estimated_input_tokens;
            final_effective_max_tokens = effective_max_tokens;
            tracing::debug!(
                stage = "model.admitted",
                task,
                foreground,
                slot = ?slot,
                queue_ms,
                input_bytes = wire_input.len(),
                prompt_bytes = prompt.len(),
                estimated_input_tokens,
                max_context_tokens = max_ctx,
                max_tokens = effective_max_tokens,
                proactive_trimmed,
                overflow_trim_retries,
                transient_http_retries
            );
            let mut request_messages = vec![json!({"role":"system", "content":prompt})];
            request_messages.extend(wire_messages.clone());
            trace_input_messages = if self.langfuse.is_enabled() {
                Some(Value::Array(request_messages.clone()))
            } else {
                None
            };
            let mut body = json!({
                "model": self.config.model, "stream": true,
                "temperature": temperature, "reasoning_effort": "none",
                "chat_template_kwargs": {"enable_thinking": false},
                "max_tokens": effective_max_tokens, "n_predict": effective_max_tokens,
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
            let request = match request.body(Full::new(Bytes::from(body))) {
                Ok(req) => req,
                Err(_) => break Err(Error::Model),
            };
            let attempt_res: std::result::Result<(String, Option<crate::langfuse::TokenUsage>), TransportError> = async {
                let stream = UnixStream::connect(&self.config.socket_path)
                    .await
                    .map_err(|err| {
                        if is_retryable_connect_error(&err) {
                            TransportError::RetryableTransient {
                                status: None,
                                reason: "uds_connect_transient",
                            }
                        } else {
                            TransportError::Other(Error::Model)
                        }
                    })?;
                let (mut sender, connection) = http1::handshake(TokioIo::new(stream))
                    .await
                    .map_err(|_| TransportError::RetryableTransient {
                        status: None,
                        reason: "http_handshake_failed",
                    })?;
                let headers_received = AtomicBool::new(false);
                let operation = async {
                    let io_started = Instant::now();
                    let mut response = sender
                        .send_request(request)
                        .await
                        .map_err(|_| TransportError::RetryableTransient {
                            status: None,
                            reason: "http_send_failed",
                        })?;
                    headers_received.store(true, Ordering::Release);
                    let status = response.status();
                    if !status.is_success() {
                        let status_code = status.as_u16();
                        if is_retryable_http_status(status_code) {
                            return Err(TransportError::RetryableTransient {
                                status: Some(status_code),
                                reason: "http_transient_status",
                            });
                        }
                        let mut err_buf = Vec::new();
                        while let Some(frame) = response.body_mut().frame().await {
                            let Ok(frame) = frame else {
                                break;
                            };
                            if let Ok(data) = frame.into_data() {
                                let rem = 8192usize.saturating_sub(err_buf.len());
                                if rem > 0 {
                                    err_buf.extend_from_slice(&data[..data.len().min(rem)]);
                                }
                                if err_buf.len() >= 8192 {
                                    break;
                                }
                            }
                        }
                        let err_text = String::from_utf8_lossy(&err_buf).into_owned();
                        if is_context_length_overflow(
                            status_code,
                            &err_text,
                            estimated_input_tokens,
                            effective_max_tokens,
                            max_ctx,
                        ) {
                            return Err(TransportError::ContextOverflow(status_code, err_text));
                        }
                        return Err(TransportError::Other(Error::Model));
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
                        return Err(TransportError::Other(Error::Capacity));
                    }
                    let mut raw_bytes = 0usize;
                    let mut mode_sse: Option<bool> = if header_is_sse {
                        Some(true)
                    } else if header_is_json {
                        Some(false)
                    } else {
                        None
                    };
                    let mut json_buf = Vec::new();
                    let mut sse = SseAccumulator::default();
                    while let Some(frame) = response.body_mut().frame().await {
                        let frame = frame.map_err(|_| TransportError::Other(Error::Model))?;
                        if let Ok(data) = frame.into_data() {
                            raw_bytes = raw_bytes.saturating_add(data.len());
                            if mode_sse.is_none() {
                                if raw_bytes > self.config.max_response_bytes {
                                    return Err(TransportError::Other(Error::Capacity));
                                }
                                json_buf.extend_from_slice(&data);
                                if let Some(&first) = json_buf.iter().find(|b| !b.is_ascii_whitespace())
                                {
                                    let is_sse = first != b'{';
                                    mode_sse = Some(is_sse);
                                    if is_sse {
                                        let initial = std::mem::take(&mut json_buf);
                                        sse.push_bytes(&initial, self.config.max_response_bytes)
                                            .map_err(TransportError::Other)?;
                                        if sse.done {
                                            break;
                                        }
                                    }
                                }
                            } else if mode_sse == Some(true) {
                                if raw_bytes > sse_wire_limit {
                                    return Err(TransportError::Other(Error::Capacity));
                                }
                                sse.push_bytes(&data, self.config.max_response_bytes)
                                    .map_err(TransportError::Other)?;
                                if sse.done {
                                    break;
                                }
                            } else {
                                if raw_bytes > self.config.max_response_bytes {
                                    return Err(TransportError::Other(Error::Capacity));
                                }
                                json_buf.extend_from_slice(&data);
                            }
                        }
                    }
                    let content_bytes = if mode_sse == Some(true) {
                        sse.content.len()
                    } else {
                        json_buf.len()
                    };
                    let output = if mode_sse == Some(true) {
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
                        streaming = mode_sse == Some(true),
                        status = if output.is_ok() { "ok" } else { "invalid" }
                    );
                    output.map_err(TransportError::Other)
                };
                tokio::pin!(connection, operation);
                tokio::select! {
                    result = &mut operation => result,
                    result = &mut connection => {
                        if result.is_err() {
                            if !headers_received.load(Ordering::Acquire) {
                                return Err(TransportError::RetryableTransient {
                                    status: None,
                                    reason: "http_connection_failed",
                                });
                            }
                            return Err(TransportError::Other(Error::Model));
                        }
                        operation.await
                    }
                }
            }
            .await;
            match attempt_res {
                Ok(ok) => break Ok(ok),
                Err(TransportError::ContextOverflow(status_code, err_text)) => {
                    last_overflow_status = Some(status_code);
                    if overflow_trim_retries >= MAX_OVERFLOW_TRIM_RETRIES {
                        tracing::warn!(
                            stage = "model.context_overflow",
                            task,
                            status_code,
                            overflow_trim_retries,
                            err = %err_text.chars().take(200).collect::<String>(),
                            action = "exhausted"
                        );
                        break Err(Error::Model);
                    }
                    let (num, den) = if overflow_trim_retries == 0 { (7, 10) } else { (1, 2) };
                    if !force_shrink_wire_messages(task, &prompt, &mut wire_messages, num, den) {
                        tracing::warn!(
                            stage = "model.context_overflow",
                            task,
                            status_code,
                            overflow_trim_retries,
                            action = "untrimmable"
                        );
                        break Err(Error::Model);
                    }
                    overflow_trim_retries += 1;
                    tracing::warn!(
                        stage = "model.context_overflow",
                        task,
                        status_code,
                        overflow_trim_retries,
                        action = "trimmed_and_retrying"
                    );
                }
                Err(TransportError::RetryableTransient { status, reason }) => {
                    if transient_http_retries >= MAX_TRANSIENT_HTTP_RETRIES {
                        tracing::warn!(
                            stage = "model.transient_retry",
                            task,
                            status = ?status,
                            reason,
                            transient_http_retries,
                            action = "exhausted"
                        );
                        break Err(Error::Model);
                    }
                    let backoff_ms = TRANSIENT_RETRY_BACKOFFS_MS
                        [usize::from(transient_http_retries).min(TRANSIENT_RETRY_BACKOFFS_MS.len() - 1)];
                    let backoff = Duration::from_millis(backoff_ms);
                    let min_needed =
                        backoff.saturating_add(Duration::from_millis(TRANSIENT_RETRY_MIN_REMAINING_MS));
                    let remaining_budget = deadline.saturating_duration_since(Instant::now());
                    if remaining_budget <= min_needed {
                        tracing::warn!(
                            stage = "model.transient_retry",
                            task,
                            status = ?status,
                            reason,
                            remaining_ms = remaining_budget.as_millis() as u64,
                            action = "skipped_low_budget"
                        );
                        break Err(Error::Model);
                    }
                    transient_http_retries += 1;
                    tracing::warn!(
                        stage = "model.transient_retry",
                        task,
                        status = ?status,
                        reason,
                        transient_http_retries,
                        backoff_ms,
                        action = "retrying"
                    );
                    tokio::time::sleep(backoff).await;
                }
                Err(TransportError::Other(err)) => break Err(err),
            }
        };
        if let Some(ctx) = crate::langfuse::current_trace() {
            if ctx.sampled && self.langfuse.is_enabled() {
                let end_utc = chrono::Utc::now();
                let mode_str = match mode {
                    RequestMode::Initial => "initial",
                    RequestMode::SemanticCorrection => "semantic_correction",
                    RequestMode::JsonRepair => "json_repair",
                };
                let local_ver = match self.config.prompt_version {
                    PromptVersion::V1 => "v1",
                    PromptVersion::V2 => "v2",
                };
                let (level, status_message, out_val, usage) = match &transport_result {
                    Ok((text, usage)) => (
                        if retry_round > 0 || overflow_trim_retries > 0 {
                            "WARNING"
                        } else {
                            "DEFAULT"
                        },
                        if overflow_trim_retries > 0 {
                            Some(format!("context_overflow_trimmed_{overflow_trim_retries}"))
                        } else if retry_round > 0 {
                            Some(format!("{mode_str}_retry_{retry_round}"))
                        } else {
                            None
                        },
                        Value::String(text.clone()),
                        usage.clone(),
                    ),
                    Err(err) => (
                        "ERROR",
                        Some(err.to_string()),
                        json!({"error": err.to_string()}),
                        None,
                    ),
                };
                self.langfuse
                    .record_generation(crate::langfuse::GenerationRecord {
                        id: None,
                        trace_id: ctx.trace_id,
                        parent_observation_id: ctx.parent_observation_id,
                        name: format!("llm.{task}"),
                        model: self.config.model.clone(),
                        model_parameters: json!({
                            "temperature": temperature,
                            "max_tokens": final_effective_max_tokens,
                            "configured_max_tokens": tokens,
                            "max_context_tokens": max_ctx,
                            "retry_round": retry_round,
                            "mode": mode_str,
                        }),
                        start_time: start_utc,
                        end_time: end_utc,
                        input: trace_input_messages.unwrap_or_else(|| json!([])),
                        output: out_val,
                        metadata: json!({
                            "task": task,
                            "lang": lang_code,
                            "prompt_source": resolved_prompt.source,
                            "local_prompt_version": local_ver,
                            "foreground": foreground,
                            "queue_ms": queue_ms as u64,
                            "io_ms": io_wall.elapsed().as_millis() as u64,
                            "max_context_tokens": max_ctx,
                            "estimated_input_tokens": final_estimated_input_tokens,
                            "effective_max_tokens": final_effective_max_tokens,
                            "proactive_trimmed": proactive_trimmed,
                            "overflow_trim_retries": overflow_trim_retries,
                            "transient_http_retries": transient_http_retries,
                            "overflow_status": last_overflow_status,
                        }),
                        level,
                        status_message,
                        prompt_name: resolved_prompt
                            .version
                            .map(|_| resolved_prompt.name.clone()),
                        prompt_version: resolved_prompt.version,
                        usage,
                    });
            }
        }
        transport_result.map(|(text, _)| text)
    }
}

#[async_trait]
impl Model for QwenModel {
    fn recall_circuit_breaker(&self) -> Option<Arc<ModelCircuitBreaker>> {
        Some(self.foreground_circuit.clone())
    }

    async fn complete(&self, task: &str, input: Value, budget: Duration) -> Result<Value> {
        if !is_known_task(task) {
            return Err(Error::Invalid("unknown_model_task"));
        }
        let start = Instant::now();
        let deadline = start + budget;
        let transport_started = AtomicBool::new(false);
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
                    .request(
                        task,
                        task_input.clone(),
                        &transcript,
                        mode,
                        deadline,
                        &transport_started,
                    )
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
                                    "expected_shape": task_json_shape(task),
                                },
                                "requirements": "Fix the JSON syntax error in your previous output and return exactly one complete, valid JSON object matching expected_shape. Output JSON only with no markdown fences, comments, or explanations.",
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
        let (circuit, circuit_pool) = if is_foreground_task(task) {
            (&self.foreground_circuit, "foreground")
        } else {
            (&self.background_circuit, "background")
        };
        let Some(circuit_permit) = circuit.try_acquire() else {
            tracing::warn!(
                stage = "model.complete",
                task,
                circuit_pool,
                status = "circuit_open"
            );
            if let Some(ctx) = crate::langfuse::current_trace() {
                if ctx.sampled && self.langfuse.is_enabled() {
                    let now = chrono::Utc::now();
                    self.langfuse.record_span(crate::langfuse::SpanRecord {
                        id: None,
                        trace_id: ctx.trace_id,
                        parent_observation_id: ctx.parent_observation_id,
                        name: format!("llm.circuit_open.{task}"),
                        start_time: now,
                        end_time: now,
                        input: None,
                        output: Some(json!({"reason": "model_circuit_open", "circuit_pool": circuit_pool})),
                        metadata: json!({"task": task, "circuit_pool": circuit_pool}),
                        level: "WARNING",
                        status_message: Some("model_circuit_open".into()),
                    });
                }
            }
            return Err(Error::CircuitOpen);
        };
        let result = match timeout_at(deadline, operation).await {
            Ok(result) => result,
            Err(_) => Err(Error::Deadline),
        };
        match &result {
            Ok(_) => circuit_permit.record_success(),
            Err(Error::CircuitOpen | Error::Invalid(_) | Error::Capacity) => {
                circuit_permit.disarm()
            }
            Err(Error::Deadline)
                if budget < MIN_CIRCUIT_DEADLINE_BUDGET
                    || !transport_started.load(Ordering::Acquire) =>
            {
                circuit_permit.disarm()
            }
            Err(Error::Deadline | Error::Model) => circuit_permit.record_infra_failure(),
            Err(_) => circuit_permit.record_non_infra_result(),
        }
        tracing::debug!(
            stage = "model.complete",
            task,
            circuit_pool,
            elapsed_ms = start.elapsed().as_millis(),
            status = if result.is_ok() { "ok" } else { "error" }
        );
        result
    }
}

fn task_json_shape(task: &str) -> &'static str {
    match task {
        "extract_public_memory" => r#"{"shared":[{"operation":"insert|update|delete","category":"...","id":"","value":{},"evidence":"..."}]}"#,
        "extract_private_memory" => r#"{"private":[{"operation":"insert|update|delete","target_ids":[],"text":"...","recall_triggers":[],"validity_date":"","evidence":"..."}]}"#,
        "dream_consolidate" => r#"{"triggers":[],"merges":[],"deletes":[]}"#,
        "note_refine" => r#"{"has_value":true,"refined_dialogue":"..."}"#,
        "search_plan" => r#"{"date_term":[],"keywords":[]}"#,
        "select_memory" => r#"{"ids":[]}"#,
        _ => "{}",
    }
}

fn prompt(task: &str, use_english: bool, version: PromptVersion) -> Result<(&'static str, bool)> {
    match (version, task, use_english) {
        (PromptVersion::V1, "extract_public_memory", false) => {
            Ok((include_str!("../prompts/extract_public_memory.md"), false))
        }
        (PromptVersion::V1, "extract_public_memory", true) => {
            Ok((include_str!("../prompts/en/extract_public_memory.md"), false))
        }
        (PromptVersion::V1, "extract_private_memory", false) => {
            Ok((include_str!("../prompts/extract_private_memory.md"), false))
        }
        (PromptVersion::V1, "extract_private_memory", true) => {
            Ok((include_str!("../prompts/en/extract_private_memory.md"), false))
        }
        (PromptVersion::V1, "note_refine", false) => {
            Ok((include_str!("../prompts/note_refine.md"), false))
        }
        (PromptVersion::V1, "note_refine", true) => {
            Ok((include_str!("../prompts/en/note_refine.md"), false))
        }
        (PromptVersion::V1, "note_compress", false) => {
            Ok((include_str!("../prompts/note_compress.md"), false))
        }
        (PromptVersion::V1, "note_compress", true) => {
            Ok((include_str!("../prompts/en/note_compress.md"), false))
        }
        (PromptVersion::V1, "dream_consolidate", false) => {
            Ok((include_str!("../prompts/dream_consolidate.md"), false))
        }
        (PromptVersion::V1, "dream_consolidate", true) => {
            Ok((include_str!("../prompts/en/dream_consolidate.md"), false))
        }
        (PromptVersion::V1, "search_plan", false) => {
            Ok((include_str!("../prompts/search_plan.md"), true))
        }
        (PromptVersion::V1, "search_plan", true) => {
            Ok((include_str!("../prompts/en/search_plan.md"), true))
        }
        (PromptVersion::V1, "select_memory", false) => {
            Ok((include_str!("../prompts/select_memory.md"), true))
        }
        (PromptVersion::V1, "select_memory", true) => {
            Ok((include_str!("../prompts/en/select_memory.md"), true))
        }
        (PromptVersion::V2, "extract_public_memory", false) => {
            Ok((include_str!("../prompts/v2/extract_public_memory.md"), false))
        }
        (PromptVersion::V2, "extract_public_memory", true) => {
            Ok((include_str!("../prompts/v2/en/extract_public_memory.md"), false))
        }
        (PromptVersion::V2, "extract_private_memory", false) => {
            Ok((include_str!("../prompts/v2/extract_private_memory.md"), false))
        }
        (PromptVersion::V2, "extract_private_memory", true) => {
            Ok((include_str!("../prompts/v2/en/extract_private_memory.md"), false))
        }
        (PromptVersion::V2, "note_refine", false) => {
            Ok((include_str!("../prompts/v2/note_refine.md"), false))
        }
        (PromptVersion::V2, "note_refine", true) => {
            Ok((include_str!("../prompts/v2/en/note_refine.md"), false))
        }
        (PromptVersion::V2, "note_compress", false) => {
            Ok((include_str!("../prompts/v2/note_compress.md"), false))
        }
        (PromptVersion::V2, "note_compress", true) => {
            Ok((include_str!("../prompts/v2/en/note_compress.md"), false))
        }
        (PromptVersion::V2, "dream_consolidate", false) => {
            Ok((include_str!("../prompts/v2/dream_consolidate.md"), false))
        }
        (PromptVersion::V2, "dream_consolidate", true) => {
            Ok((include_str!("../prompts/v2/en/dream_consolidate.md"), false))
        }
        (PromptVersion::V2, "search_plan", false) => {
            Ok((include_str!("../prompts/v2/search_plan.md"), true))
        }
        (PromptVersion::V2, "search_plan", true) => {
            Ok((include_str!("../prompts/v2/en/search_plan.md"), true))
        }
        (PromptVersion::V2, "select_memory", false) => {
            Ok((include_str!("../prompts/v2/select_memory.md"), true))
        }
        (PromptVersion::V2, "select_memory", true) => {
            Ok((include_str!("../prompts/v2/en/select_memory.md"), true))
        }
        _ => Err(Error::Invalid("unknown_model_task")),
    }
}

#[derive(Default)]
struct SseAccumulator {
    line_buf: Vec<u8>,
    content: String,
    finish_reason: Option<String>,
    usage: Option<crate::langfuse::TokenUsage>,
    done: bool,
}

fn parse_usage(val: &Value) -> Option<crate::langfuse::TokenUsage> {
    let obj = val.get("usage")?.as_object()?;
    let input = obj.get("prompt_tokens").and_then(Value::as_u64);
    let output = obj.get("completion_tokens").and_then(Value::as_u64);
    let total = obj.get("total_tokens").and_then(Value::as_u64);
    let reasoning = obj
        .get("completion_tokens_details")
        .and_then(|d| d.get("reasoning_tokens"))
        .and_then(Value::as_u64);
    if input.is_none() && output.is_none() && total.is_none() && reasoning.is_none() {
        return None;
    }
    Some(crate::langfuse::TokenUsage {
        input,
        output,
        total,
        reasoning,
    })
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
        if chunk.get("error").is_some_and(|v| !v.is_null()) {
            return Err(Error::Model);
        }
        let has_usage = if let Some(usage) = parse_usage(&chunk) {
            self.usage = Some(usage);
            true
        } else {
            false
        };
        let Some(choices) = chunk.get("choices").and_then(Value::as_array) else {
            return if has_usage {
                Ok(())
            } else {
                Err(Error::ModelOutput)
            };
        };
        if choices.is_empty() {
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

    fn finish(
        mut self,
        max_content_bytes: usize,
    ) -> Result<(String, Option<crate::langfuse::TokenUsage>)> {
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
        Ok((self.content, self.usage))
    }
}

fn parse_response(bytes: &[u8]) -> Result<(String, Option<crate::langfuse::TokenUsage>)> {
    let response = json_recovery::strict_json(bytes)?;
    let usage = parse_usage(&response);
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
    let content = message
        .get("content")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or(Error::ModelOutput)?;
    Ok((content, usage))
}

#[cfg(test)]
mod batch1_model_tests {
    use super::*;

    #[test]
    fn fit_wire_messages_preserves_latest_correction_under_extreme_budget() {
        let sys = "system prompt ".repeat(20);
        let huge_mem: Vec<Value> = (0..16)
            .map(|i| {
                json!({
                    "id": format!("c{i}"),
                    "text": format!("历史记忆条目{i}：{}", "详细信息".repeat(40)),
                })
            })
            .collect();
        let initial_user = json!({
            "role": "user",
            "content": serde_json::to_string(&json!({
                "messages": [{"role": "user", "content": "请更新我的行程安排".repeat(30)}],
                "memory": huge_mem,
            })).unwrap()
        });
        let rejected_assistant = json!({
            "role": "assistant",
            "content": format!("{{\"private\":[{{\"text\":\"{}\"}}]}}", "垃圾输出".repeat(300))
        });
        let latest_correction = json!({
            "role": "user",
            "content": serde_json::to_string(&json!({
                "type": "model_output_correction",
                "diagnostic": {
                    "location": "private[0].target_ids",
                    "problem": "unknown_target_id c99",
                    "how_to_fix": "Use valid c0..cN IDs or [] for insert.",
                    "rejected_output": "x".repeat(600),
                    "valid_ids": ["c0", "c1", "c2"]
                },
                "requirements": "Fix only the reported error in the rejected assistant output above. Return one complete valid JSON object matching the task schema."
            })).unwrap()
        });
        let mut wire = vec![
            initial_user.clone(),
            json!({"role": "assistant", "content": "old bad 1"}),
            json!({"role": "user", "content": "old correction 1"}),
            rejected_assistant,
            latest_correction,
        ];
        let trimmed = fit_wire_messages_to_budget(&sys, &mut wire, 220, false);
        assert!(trimmed);
        assert_eq!(wire.len(), 3);
        assert_eq!(wire[0]["role"], "user");
        assert_eq!(wire[1]["role"], "assistant");
        assert_eq!(wire[2]["role"], "user");
        let corr_str = wire[2]["content"].as_str().unwrap();
        assert!(corr_str.contains("model_output_correction"));
        assert!(corr_str.contains("unknown_target_id"));
        assert!(corr_str.contains("how_to_fix"));
    }

    #[test]
    fn context_overflow_detector_rejects_proxy_500_false_positives() {
        assert!(!is_context_length_overflow(
            500,
            "upstream slot service unavailable: bad gateway",
            2000,
            512,
            4096
        ));
        assert!(is_context_length_overflow(
            500,
            "exceed_context_size_error: n_ctx 4096 exceeded",
            2000,
            512,
            4096
        ));
        assert!(is_retryable_http_status(502));
        assert!(is_retryable_http_status(503));
        assert!(is_retryable_http_status(504));
        assert!(is_retryable_http_status(429));
        assert!(!is_retryable_http_status(500));
        assert!(!is_retryable_http_status(400));
    }
}
