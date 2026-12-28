use crate::error::{Error, Result};
use axum::http::HeaderMap;
use base64::Engine;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, VecDeque},
    future::Future,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, OnceLock,
    },
    time::{Duration, Instant},
};
use tokio::sync::{mpsc, oneshot};

pub const DEFAULT_LANGFUSE_HOST: &str = "https://langfuse.ugreencloud.com";
const MAX_PAYLOAD_STRING_BYTES: usize = 32 * 1024;
const MAX_TRACE_LINKS: usize = 8192;
const PROMPT_NEGATIVE_CACHE_SECS: u64 = 30;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct LangfuseConfig {
    pub enabled: bool,
    pub host: String,
    pub public_key_env: String,
    pub secret_key_env: String,
    pub environment: String,
    pub release: String,
    pub capture_content: bool,
    pub sample_rate: f64,
    pub batch_size: usize,
    pub flush_interval_ms: u64,
    pub queue_capacity: usize,
    pub timeout_ms: u64,
    pub ca_cert_path: String,
    pub insecure_skip_verify: bool,
    pub prompt_management_enabled: bool,
    pub prompt_label: String,
    pub prompt_cache_ttl_secs: u64,
    pub prompt_name_prefix: String,
}

impl Default for LangfuseConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            host: DEFAULT_LANGFUSE_HOST.to_owned(),
            public_key_env: "LANGFUSE_PUBLIC_KEY".to_owned(),
            secret_key_env: "LANGFUSE_SECRET_KEY".to_owned(),
            environment: "production".to_owned(),
            release: env!("CARGO_PKG_VERSION").to_owned(),
            capture_content: true,
            sample_rate: 1.0,
            batch_size: 32,
            flush_interval_ms: 2000,
            queue_capacity: 2048,
            timeout_ms: 5000,
            ca_cert_path: String::new(),
            insecure_skip_verify: false,
            prompt_management_enabled: false,
            prompt_label: "production".to_owned(),
            prompt_cache_ttl_secs: 300,
            prompt_name_prefix: "agent-session".to_owned(),
        }
    }
}

impl LangfuseConfig {
    pub fn validate(&self) -> Result<()> {
        let host = self.host.trim();
        if !(host.starts_with("https://") || host.starts_with("http://"))
            || host.len() > 512
            || host.chars().any(char::is_control)
            || self.public_key_env.trim().is_empty()
            || self.secret_key_env.trim().is_empty()
            || self.environment.trim().is_empty()
            || self.environment.len() > 64
            || self.release.len() > 64
            || !(0.0..=1.0).contains(&self.sample_rate)
            || !self.sample_rate.is_finite()
            || !(1..=256).contains(&self.batch_size)
            || !(100..=60000).contains(&self.flush_interval_ms)
            || !(64..=65536).contains(&self.queue_capacity)
            || !(500..=60000).contains(&self.timeout_ms)
            || !(5..=86400).contains(&self.prompt_cache_ttl_secs)
            || self.prompt_label.trim().is_empty()
            || self.prompt_label.len() > 64
            || self.prompt_name_prefix.trim().is_empty()
            || self.prompt_name_prefix.len() > 64
        {
            return Err(Error::Invalid("invalid_langfuse_config"));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Default)]
pub struct TraceContext {
    pub trace_id: String,
    pub parent_observation_id: Option<String>,
    pub session_id: Option<String>,
    pub user_id: Option<String>,
    pub tags: Vec<String>,
    pub run_name: Option<String>,
    pub sampled: bool,
}

impl TraceContext {
    pub fn with_parent(&self, parent_id: String) -> Self {
        let mut next = self.clone();
        next.parent_observation_id = Some(parent_id);
        next
    }
}

tokio::task_local! {
    static ACTIVE_TRACE: TraceContext;
}

pub async fn scope_trace<F: Future>(ctx: TraceContext, fut: F) -> F::Output {
    ACTIVE_TRACE.scope(ctx, fut).await
}

pub fn current_trace() -> Option<TraceContext> {
    ACTIVE_TRACE.try_with(Clone::clone).ok()
}

pub fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

pub fn now_iso() -> String {
    Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

pub fn ts_iso(dt: DateTime<Utc>) -> String {
    dt.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn sanitize_header_token(raw: &str, max_len: usize) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > max_len
        || trimmed.chars().any(char::is_control)
    {
        return None;
    }
    Some(trimmed.to_owned())
}

fn parse_traceparent(header: &str) -> Option<(String, String)> {
    let parts: Vec<&str> = header.trim().split('-').collect();
    if parts.len() != 4 {
        return None;
    }
    let trace_id = parts[1];
    let span_id = parts[2];
    if trace_id.len() != 32
        || span_id.len() != 16
        || !trace_id.bytes().all(|b| b.is_ascii_hexdigit())
        || !span_id.bytes().all(|b| b.is_ascii_hexdigit())
        || trace_id.bytes().all(|b| b == b'0')
    {
        return None;
    }
    Some((trace_id.to_ascii_lowercase(), span_id.to_ascii_lowercase()))
}

pub fn extract_header_trace_ctx(headers: &HeaderMap, sampled: bool) -> TraceContext {
    let explicit_trace = headers
        .get("x-langfuse-trace-id")
        .or_else(|| headers.get("x-trace-id"))
        .and_then(|v| v.to_str().ok())
        .and_then(|s| sanitize_header_token(s, 128));
    let explicit_parent = headers
        .get("x-langfuse-parent-span-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| sanitize_header_token(s, 128));
    let traceparent = headers
        .get("traceparent")
        .and_then(|v| v.to_str().ok())
        .and_then(parse_traceparent);
    let (trace_id, parent_observation_id) = match (explicit_trace, explicit_parent, traceparent) {
        (Some(tid), pid, _) => (tid, pid),
        (None, Some(pid), Some((tid, _))) => (tid, Some(pid)),
        (None, None, Some((tid, pid))) => (tid, Some(pid)),
        (None, pid, None) => (new_id(), pid),
    };
    let session_id = headers
        .get("x-langfuse-session-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| sanitize_header_token(s, 256));
    let run_name = headers
        .get("x-langfuse-run-name")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| sanitize_header_token(s, 128));
    let mut tags = Vec::new();
    if let Some(raw_tags) = headers
        .get("x-langfuse-tags")
        .and_then(|v| v.to_str().ok())
    {
        for part in raw_tags.split(',') {
            if let Some(tag) = sanitize_header_token(part, 64) {
                if !tags.contains(&tag) && tags.len() < 16 {
                    tags.push(tag);
                }
            }
        }
    }
    if let Some(run) = &run_name {
        let run_tag = format!("run:{run}");
        if !tags.contains(&run_tag) && tags.len() < 16 {
            tags.push(run_tag);
        }
    }
    TraceContext {
        trace_id,
        parent_observation_id,
        session_id,
        user_id: None,
        tags,
        run_name,
        sampled,
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct TraceLinkKey {
    pub owner_id: String,
    pub home_id: String,
    pub agent_id: String,
    pub thread_id: String,
    pub turn_id: String,
    pub message_seq: i64,
}

struct TraceLinkStore {
    max_entries: usize,
    seq: u64,
    order: VecDeque<(TraceLinkKey, u64)>,
    entries: HashMap<TraceLinkKey, (TraceContext, u64)>,
}

impl Default for TraceLinkStore {
    fn default() -> Self {
        Self::with_capacity(MAX_TRACE_LINKS)
    }
}

impl TraceLinkStore {
    fn with_capacity(max_entries: usize) -> Self {
        Self {
            max_entries: max_entries.max(1),
            seq: 0,
            order: VecDeque::new(),
            entries: HashMap::new(),
        }
    }

    fn next_seq(&mut self) -> u64 {
        self.seq = self.seq.wrapping_add(1);
        if self.seq == 0 {
            self.seq = 1;
        }
        self.seq
    }

    fn compact_if_needed(&mut self) {
        if self.order.len() <= self.max_entries.saturating_mul(2) {
            return;
        }
        self.order
            .retain(|(k, s)| self.entries.get(k).is_some_and(|(_, cur)| cur == s));
    }

    fn insert(&mut self, key: TraceLinkKey, ctx: TraceContext) {
        let s = self.next_seq();
        if let Some(slot) = self.entries.get_mut(&key) {
            *slot = (ctx, s);
            self.order.push_back((key, s));
            self.compact_if_needed();
            return;
        }
        while self.entries.len() >= self.max_entries {
            let Some((oldest_key, oldest_seq)) = self.order.pop_front() else {
                break;
            };
            if self
                .entries
                .get(&oldest_key)
                .is_some_and(|(_, cur)| *cur == oldest_seq)
            {
                self.entries.remove(&oldest_key);
            }
        }
        self.order.push_back((key.clone(), s));
        self.entries.insert(key, (ctx, s));
        self.compact_if_needed();
    }

    fn get(&mut self, key: &TraceLinkKey) -> Option<TraceContext> {
        let ctx = self.entries.get(key)?.0.clone();
        let s = self.next_seq();
        if let Some(slot) = self.entries.get_mut(key) {
            slot.1 = s;
        }
        self.order.push_back((key.clone(), s));
        self.compact_if_needed();
        Some(ctx)
    }
}

#[derive(Clone, Debug)]
enum PromptCacheEntry {
    Hit {
        text: String,
        version: u64,
        fetched_at: Instant,
    },
    Negative {
        stale: Option<(String, u64)>,
        failed_at: Instant,
    },
}

#[derive(Clone, Debug)]
pub struct ResolvedPrompt {
    pub text: String,
    pub name: String,
    pub version: Option<u64>,
    pub source: &'static str,
}

#[derive(Clone, Debug)]
pub struct TraceRecord {
    pub id: String,
    pub name: String,
    pub user_id: Option<String>,
    pub session_id: Option<String>,
    pub input: Option<Value>,
    pub output: Option<Value>,
    pub metadata: Value,
    pub tags: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct SpanRecord {
    pub id: Option<String>,
    pub trace_id: String,
    pub parent_observation_id: Option<String>,
    pub name: String,
    pub start_time: DateTime<Utc>,
    pub end_time: DateTime<Utc>,
    pub input: Option<Value>,
    pub output: Option<Value>,
    pub metadata: Value,
    pub level: &'static str,
    pub status_message: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct TokenUsage {
    pub input: Option<u64>,
    pub output: Option<u64>,
    pub total: Option<u64>,
    pub reasoning: Option<u64>,
}

#[derive(Clone, Debug)]
pub struct GenerationRecord {
    pub id: Option<String>,
    pub trace_id: String,
    pub parent_observation_id: Option<String>,
    pub name: String,
    pub model: String,
    pub model_parameters: Value,
    pub start_time: DateTime<Utc>,
    pub end_time: DateTime<Utc>,
    pub input: Value,
    pub output: Value,
    pub metadata: Value,
    pub level: &'static str,
    pub status_message: Option<String>,
    pub prompt_name: Option<String>,
    pub prompt_version: Option<u64>,
    pub usage: Option<TokenUsage>,
}

#[derive(Clone, Debug)]
pub struct ScoreRecord {
    pub trace_id: String,
    pub observation_id: Option<String>,
    pub name: String,
    pub value: f64,
    pub comment: Option<String>,
}

enum ExporterMsg {
    Event(Value),
    Flush(oneshot::Sender<()>),
    Shutdown(oneshot::Sender<()>),
}

struct ActiveClient {
    config: LangfuseConfig,
    http: reqwest::Client,
    auth_header: String,
    tx: mpsc::Sender<ExporterMsg>,
    dropped_events: AtomicU64,
    links: Mutex<TraceLinkStore>,
    prompt_cache: Mutex<HashMap<String, PromptCacheEntry>>,
    policy: Option<Arc<crate::shared::Policy>>,
}

#[derive(Clone, Default)]
pub struct LangfuseClient {
    inner: Option<Arc<ActiveClient>>,
}

fn ensure_rustls_provider() {
    if rustls::crypto::CryptoProvider::get_default().is_none() {
        let _ = rustls::crypto::ring::default_provider().install_default();
    }
}

fn build_http_client(cfg: &LangfuseConfig) -> std::result::Result<reqwest::Client, String> {
    ensure_rustls_provider();
    let mut builder = reqwest::Client::builder()
        .timeout(Duration::from_millis(cfg.timeout_ms))
        .connect_timeout(Duration::from_millis(cfg.timeout_ms.min(5000)));
    if cfg.insecure_skip_verify {
        builder = builder.danger_accept_invalid_certs(true);
    }
    if !cfg.ca_cert_path.trim().is_empty() {
        let pem = std::fs::read(cfg.ca_cert_path.trim()).map_err(|e| e.to_string())?;
        let cert = reqwest::Certificate::from_pem(&pem).map_err(|e| e.to_string())?;
        builder = builder.add_root_certificate(cert);
    }
    builder.build().map_err(|e| e.to_string())
}

fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &s[..end])
}

static BARE_SECRET_RE: OnceLock<regex::Regex> = OnceLock::new();

fn bare_secret_regex() -> &'static regex::Regex {
    BARE_SECRET_RE.get_or_init(|| {
        regex::Regex::new(concat!(
            r"(?-u:\b)(?i:Bearer)\s+[A-Za-z0-9._~+/=-]{12,}",
            r"|(?-u:\b)(?i:Basic)\s+[A-Za-z0-9+/]{12,}={0,2}",
            r"|(?-u:\b)eyJ[A-Za-z0-9_-]{8,}\.eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}(?-u:\b)",
            r"|(?-u:\b)sk-[A-Za-z0-9_-]{16,}(?-u:\b)",
            r"|(?-u:\b)pk-lf-[A-Za-z0-9_-]{12,}(?-u:\b)",
            r"|(?-u:\b)(?:AKIA|ASIA)[0-9A-Z]{16}(?-u:\b)",
            r"|(?-u:\b)AIza[0-9A-Za-z_-]{30,}(?-u:\b)",
            r"|(?-u:\b)gh[pousr]_[A-Za-z0-9_]{20,}(?-u:\b)",
            r"|(?-u:\b)github_pat_[A-Za-z0-9_]{20,}(?-u:\b)",
            r"|(?-u:\b)xox[baprs]-[A-Za-z0-9-]{10,}(?-u:\b)",
            r"|(?-u:\b)(?:sk|pk|rk)_(?:live|test)_[A-Za-z0-9]{16,}(?-u:\b)",
            r"|-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----",
            r"|[a-zA-Z][a-zA-Z0-9+.-]{1,15}://[^\s/@:?#]*:[^\s/@?#]+@",
        ))
        .expect("valid bare secret regex")
    })
}

fn is_sensitive_key(key: &str) -> bool {
    let mut norm = String::with_capacity(key.len() + 4);
    let mut prev_is_lower_or_digit = false;
    for c in key.trim().chars() {
        if c == '-' || c == '.' {
            if !norm.ends_with('_') {
                norm.push('_');
            }
            prev_is_lower_or_digit = false;
        } else if c.is_ascii_uppercase() {
            if prev_is_lower_or_digit && !norm.ends_with('_') {
                norm.push('_');
            }
            norm.push(c.to_ascii_lowercase());
            prev_is_lower_or_digit = false;
        } else {
            norm.push(c.to_ascii_lowercase());
            prev_is_lower_or_digit = c.is_ascii_lowercase() || c.is_ascii_digit();
        }
    }
    matches!(
        norm.as_str(),
        "authorization"
            | "proxy_authorization"
            | "cookie"
            | "set_cookie"
            | "x_api_key"
            | "api_key"
            | "apikey"
            | "x_openid"
            | "openid"
            | "secret"
            | "secret_key"
            | "public_key"
            | "client_secret"
            | "access_token"
            | "refresh_token"
            | "id_token"
            | "auth_token"
            | "bearer_token"
            | "session_token"
            | "private_key"
            | "password"
            | "passwd"
            | "pwd"
            | "credential"
            | "credentials"
            | "passphrase"
    ) || norm.ends_with("_password")
        || norm.ends_with("_passwd")
        || norm.ends_with("_secret")
        || norm.ends_with("_api_key")
        || norm.ends_with("_private_key")
        || norm.ends_with("_access_token")
        || norm.ends_with("_refresh_token")
        || norm.ends_with("_auth_token")
        || norm.ends_with("_session_token")
        || norm.ends_with("_bearer_token")
        || norm.ends_with("_id_token")
        || norm.ends_with("_openid")
}

fn scrub_string(s: &str, policy: Option<&crate::shared::Policy>) -> String {
    if policy.is_some_and(|p| p.contains_credentials(s)) || bare_secret_regex().is_match(s) {
        return "[REDACTED_CREDENTIAL]".to_owned();
    }
    truncate_utf8_bytes(s, MAX_PAYLOAD_STRING_BYTES)
}

fn scrub_value_inner(value: Value, policy: Option<&crate::shared::Policy>, depth: usize) -> Value {
    if depth > 12 {
        return Value::String("[TRUNCATED_DEPTH]".to_owned());
    }
    match value {
        Value::String(s) => Value::String(scrub_string(&s, policy)),
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .take(128)
                .map(|v| scrub_value_inner(v, policy, depth + 1))
                .collect(),
        ),
        Value::Object(map) => {
            let mut out = serde_json::Map::new();
            for (k, v) in map {
                if is_sensitive_key(&k) && !v.is_null() {
                    out.insert(k, Value::String("[REDACTED_CREDENTIAL]".to_owned()));
                } else {
                    out.insert(k, scrub_value_inner(v, policy, depth + 1));
                }
            }
            Value::Object(out)
        }
        other => other,
    }
}

fn scrub_policy() -> Option<&'static crate::shared::Policy> {
    crate::shared::Policy::default_cached().ok()
}

fn sanitize_short_text_with(
    s: &str,
    max_bytes: usize,
    policy: Option<&crate::shared::Policy>,
) -> String {
    let effective = match policy {
        Some(p) => Some(p),
        None => scrub_policy(),
    };
    let scrubbed = scrub_string(s, effective);
    truncate_utf8_bytes(&scrubbed, max_bytes)
}

#[cfg(test)]
fn sanitize_short_text(s: &str, max_bytes: usize) -> String {
    sanitize_short_text_with(s, max_bytes, None)
}

fn sanitize_payload_with(
    value: Value,
    capture_content: bool,
    policy: Option<&crate::shared::Policy>,
) -> Value {
    if !capture_content {
        return Value::String("[REDACTED_CAPTURE_DISABLED]".to_owned());
    }
    let effective = match policy {
        Some(p) => Some(p),
        None => scrub_policy(),
    };
    scrub_value_inner(value, effective, 0)
}

#[cfg(test)]
fn sanitize_payload(value: Value, capture_content: bool) -> Value {
    sanitize_payload_with(value, capture_content, None)
}

fn url_encode_path_segment(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 2);
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

async fn send_batch(
    http: &reqwest::Client,
    url: &str,
    auth: &str,
    batch: Vec<Value>,
    release: &str,
) {
    if batch.is_empty() {
        return;
    }
    let payload = json!({
        "batch": batch,
        "metadata": {
            "sdk_name": "agent-session-service-rust",
            "sdk_version": release
        }
    });
    let Ok(body) = serde_json::to_vec(&payload) else {
        return;
    };
    match http
        .post(url)
        .header("authorization", auth)
        .header("content-type", "application/json")
        .header("accept", "application/json")
        .body(body)
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => {
            let status = resp.status().as_u16();
            if status == 207 {
                if let Ok(detail) = resp.text().await {
                    if let Ok(val) = serde_json::from_str::<Value>(&detail) {
                        let err_count = val
                            .get("errors")
                            .and_then(Value::as_array)
                            .map_or(0, Vec::len);
                        if err_count > 0 {
                            tracing::warn!(
                                stage = "langfuse.export",
                                status,
                                partial_errors = err_count,
                                detail = %truncate_utf8_bytes(&detail, 256)
                            );
                        }
                    }
                }
            }
        }
        Ok(resp) => {
            let status = resp.status().as_u16();
            let detail = resp.text().await.unwrap_or_default();
            tracing::warn!(
                stage = "langfuse.export",
                status,
                detail = %truncate_utf8_bytes(&detail, 256)
            );
        }
        Err(err) => {
            tracing::warn!(stage = "langfuse.export", error = %err);
        }
    }
}

async fn exporter_loop(
    mut rx: mpsc::Receiver<ExporterMsg>,
    http: reqwest::Client,
    ingestion_url: String,
    auth: String,
    batch_size: usize,
    flush_interval: Duration,
    release: String,
) {
    let mut buf: Vec<Value> = Vec::with_capacity(batch_size);
    let mut ticker = tokio::time::interval(flush_interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            msg = rx.recv() => {
                match msg {
                    Some(ExporterMsg::Event(ev)) => {
                        buf.push(ev);
                        if buf.len() >= batch_size {
                            let batch = std::mem::take(&mut buf);
                            send_batch(&http, &ingestion_url, &auth, batch, &release).await;
                        }
                    }
                    Some(ExporterMsg::Flush(ack)) => {
                        let mut flush_acks = vec![ack];
                        let mut shutdown_acks = Vec::new();
                        loop {
                            match rx.try_recv() {
                                Ok(ExporterMsg::Event(ev)) => {
                                    buf.push(ev);
                                    if buf.len() >= batch_size {
                                        let batch = std::mem::take(&mut buf);
                                        send_batch(&http, &ingestion_url, &auth, batch, &release).await;
                                    }
                                }
                                Ok(ExporterMsg::Flush(other)) => flush_acks.push(other),
                                Ok(ExporterMsg::Shutdown(sd)) => shutdown_acks.push(sd),
                                Err(_) => break,
                            }
                        }
                        if !buf.is_empty() {
                            let batch = std::mem::take(&mut buf);
                            send_batch(&http, &ingestion_url, &auth, batch, &release).await;
                        }
                        for a in flush_acks {
                            let _ = a.send(());
                        }
                        if !shutdown_acks.is_empty() {
                            for a in shutdown_acks {
                                let _ = a.send(());
                            }
                            break;
                        }
                    }
                    Some(ExporterMsg::Shutdown(ack)) => {
                        let mut all_acks = vec![ack];
                        loop {
                            match rx.try_recv() {
                                Ok(ExporterMsg::Event(ev)) => {
                                    buf.push(ev);
                                    if buf.len() >= batch_size {
                                        let batch = std::mem::take(&mut buf);
                                        send_batch(&http, &ingestion_url, &auth, batch, &release).await;
                                    }
                                }
                                Ok(ExporterMsg::Flush(other)) | Ok(ExporterMsg::Shutdown(other)) => {
                                    all_acks.push(other);
                                }
                                Err(_) => break,
                            }
                        }
                        if !buf.is_empty() {
                            let batch = std::mem::take(&mut buf);
                            send_batch(&http, &ingestion_url, &auth, batch, &release).await;
                        }
                        for a in all_acks {
                            let _ = a.send(());
                        }
                        break;
                    }
                    None => {
                        if !buf.is_empty() {
                            let batch = std::mem::take(&mut buf);
                            send_batch(&http, &ingestion_url, &auth, batch, &release).await;
                        }
                        break;
                    }
                }
            }
            _ = ticker.tick() => {
                if !buf.is_empty() {
                    let batch = std::mem::take(&mut buf);
                    send_batch(&http, &ingestion_url, &auth, batch, &release).await;
                }
            }
        }
    }
}

impl LangfuseClient {
    pub fn disabled() -> Self {
        Self { inner: None }
    }

    pub fn from_config(config: &LangfuseConfig) -> Self {
        Self::from_config_with_policy(config, None)
    }

    pub fn from_config_with_policy(
        config: &LangfuseConfig,
        policy: Option<Arc<crate::shared::Policy>>,
    ) -> Self {
        if !config.enabled {
            return Self::disabled();
        }
        let pk = std::env::var(config.public_key_env.trim())
            .ok()
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty());
        let sk = std::env::var(config.secret_key_env.trim())
            .ok()
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty());
        let (Some(pk), Some(sk)) = (pk, sk) else {
            tracing::warn!(
                stage = "langfuse.init",
                status = "disabled_missing_keys",
                public_key_env = %config.public_key_env,
                secret_key_env = %config.secret_key_env
            );
            return Self::disabled();
        };
        Self::with_credentials_and_policy(config.clone(), &pk, &sk, policy)
    }

    pub fn with_credentials(config: LangfuseConfig, public_key: &str, secret_key: &str) -> Self {
        Self::with_credentials_and_policy(config, public_key, secret_key, None)
    }

    pub fn with_credentials_and_policy(
        config: LangfuseConfig,
        public_key: &str,
        secret_key: &str,
        policy: Option<Arc<crate::shared::Policy>>,
    ) -> Self {
        if !config.enabled || public_key.trim().is_empty() || secret_key.trim().is_empty() {
            return Self::disabled();
        }
        let http = match build_http_client(&config) {
            Ok(client) => client,
            Err(error) => {
                tracing::warn!(stage = "langfuse.init", status = "http_client_failed", error = %error);
                return Self::disabled();
            }
        };
        let encoded = base64::engine::general_purpose::STANDARD
            .encode(format!("{}:{}", public_key.trim(), secret_key.trim()));
        let auth_header = format!("Basic {encoded}");
        let host = config.host.trim().trim_end_matches('/').to_owned();
        let ingestion_url = format!("{host}/api/public/ingestion");
        let (tx, rx) = mpsc::channel(config.queue_capacity.max(64));
        let task_http = http.clone();
        let task_auth = auth_header.clone();
        let batch_size = config.batch_size.max(1);
        let flush_interval = Duration::from_millis(config.flush_interval_ms.max(100));
        let release = config.release.clone();
        tokio::spawn(exporter_loop(
            rx,
            task_http,
            ingestion_url,
            task_auth,
            batch_size,
            flush_interval,
            release,
        ));
        tracing::info!(
            stage = "langfuse.init",
            status = "enabled",
            host = %host,
            environment = %config.environment,
            prompt_management = config.prompt_management_enabled
        );
        Self {
            inner: Some(Arc::new(ActiveClient {
                config,
                http,
                auth_header,
                tx,
                dropped_events: AtomicU64::new(0),
                links: Mutex::new(TraceLinkStore::default()),
                prompt_cache: Mutex::new(HashMap::new()),
                policy,
            })),
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.inner.is_some()
    }

    pub fn dropped_events(&self) -> u64 {
        self.inner
            .as_ref()
            .map_or(0, |a| a.dropped_events.load(Ordering::Relaxed))
    }

    pub fn should_sample(&self, seed: &str) -> bool {
        let Some(active) = &self.inner else {
            return false;
        };
        if active.config.sample_rate >= 1.0 {
            return true;
        }
        if active.config.sample_rate <= 0.0 {
            return false;
        }
        let digest = Sha256::digest(seed.as_bytes());
        let sample = u64::from_be_bytes(digest[..8].try_into().unwrap_or([0; 8]));
        let ratio = (sample as f64) / (u64::MAX as f64);
        ratio <= active.config.sample_rate
    }

    fn enqueue(&self, event: Value) {
        let Some(active) = &self.inner else {
            return;
        };
        if active.tx.try_send(ExporterMsg::Event(event)).is_err() {
            let dropped = active.dropped_events.fetch_add(1, Ordering::Relaxed) + 1;
            if dropped == 1 || dropped.is_multiple_of(100) {
                tracing::warn!(stage = "langfuse.queue", status = "dropped", dropped);
            }
        }
    }

    pub fn link_message_trace(&self, key: TraceLinkKey, ctx: TraceContext) {
        let Some(active) = &self.inner else {
            return;
        };
        if let Ok(mut guard) = active.links.lock() {
            guard.insert(key, ctx);
        }
    }

    pub fn lookup_message_trace(&self, key: &TraceLinkKey) -> Option<TraceContext> {
        let active = self.inner.as_ref()?;
        active.links.lock().ok()?.get(key)
    }

    pub fn record_trace(&self, params: TraceRecord) {
        let Some(active) = &self.inner else {
            return;
        };
        let capture = active.config.capture_content;
        let policy = active.policy.as_deref();
        let mut clean_tags: Vec<String> = params
            .tags
            .into_iter()
            .map(|t| sanitize_short_text_with(&t, 128, policy))
            .collect();
        if let Some(harness_ver) = crate::rsi::active_version_tag() {
            let tag = format!("harness:{harness_ver}");
            if !clean_tags.iter().any(|existing| existing == &tag) {
                clean_tags.push(tag);
            }
        }
        let mut body = json!({
            "id": params.id,
            "timestamp": now_iso(),
            "name": params.name,
            "environment": active.config.environment,
            "release": active.config.release,
            "metadata": sanitize_payload_with(params.metadata, true, policy),
            "tags": clean_tags,
        });
        if let Some(obj) = body.as_object_mut() {
            if let Some(uid) = params.user_id {
                obj.insert(
                    "userId".into(),
                    Value::String(sanitize_short_text_with(&uid, 256, policy)),
                );
            }
            if let Some(sid) = params.session_id {
                obj.insert(
                    "sessionId".into(),
                    Value::String(sanitize_short_text_with(&sid, 256, policy)),
                );
            }
            if let Some(input) = params.input {
                obj.insert("input".into(), sanitize_payload_with(input, capture, policy));
            }
            if let Some(output) = params.output {
                obj.insert("output".into(), sanitize_payload_with(output, capture, policy));
            }
        }
        self.enqueue(json!({
            "id": new_id(),
            "type": "trace-create",
            "timestamp": now_iso(),
            "body": body,
        }));
    }

    pub fn record_span(&self, params: SpanRecord) -> String {
        let span_id = params.id.unwrap_or_else(new_id);
        let Some(active) = &self.inner else {
            return span_id;
        };
        let capture = active.config.capture_content;
        let policy = active.policy.as_deref();
        let mut body = json!({
            "id": span_id,
            "traceId": params.trace_id,
            "name": params.name,
            "startTime": ts_iso(params.start_time),
            "endTime": ts_iso(params.end_time),
            "environment": active.config.environment,
            "level": params.level,
            "metadata": sanitize_payload_with(params.metadata, true, policy),
        });
        if let Some(obj) = body.as_object_mut() {
            if let Some(parent) = params.parent_observation_id {
                obj.insert("parentObservationId".into(), Value::String(parent));
            }
            if let Some(input) = params.input {
                obj.insert("input".into(), sanitize_payload_with(input, capture, policy));
            }
            if let Some(output) = params.output {
                obj.insert("output".into(), sanitize_payload_with(output, capture, policy));
            }
            if let Some(msg) = params.status_message {
                obj.insert(
                    "statusMessage".into(),
                    Value::String(sanitize_short_text_with(&msg, 512, policy)),
                );
            }
        }
        self.enqueue(json!({
            "id": new_id(),
            "type": "span-create",
            "timestamp": now_iso(),
            "body": body,
        }));
        span_id
    }

    pub fn record_generation(&self, params: GenerationRecord) -> String {
        let gen_id = params.id.unwrap_or_else(new_id);
        let Some(active) = &self.inner else {
            return gen_id;
        };
        let capture = active.config.capture_content;
        let policy = active.policy.as_deref();
        let mut body = json!({
            "id": gen_id,
            "traceId": params.trace_id,
            "name": params.name,
            "model": params.model,
            "modelParameters": sanitize_payload_with(params.model_parameters, true, policy),
            "startTime": ts_iso(params.start_time),
            "endTime": ts_iso(params.end_time),
            "environment": active.config.environment,
            "level": params.level,
            "input": sanitize_payload_with(params.input, capture, policy),
            "output": sanitize_payload_with(params.output, capture, policy),
            "metadata": sanitize_payload_with(params.metadata, true, policy),
        });
        if let Some(obj) = body.as_object_mut() {
            if let Some(parent) = params.parent_observation_id {
                obj.insert("parentObservationId".into(), Value::String(parent));
            }
            if let Some(msg) = params.status_message {
                obj.insert(
                    "statusMessage".into(),
                    Value::String(sanitize_short_text_with(&msg, 512, policy)),
                );
            }
            if let Some(pname) = params.prompt_name {
                obj.insert("promptName".into(), Value::String(pname));
            }
            if let Some(pver) = params.prompt_version {
                obj.insert("promptVersion".into(), json!(pver));
            }
            if let Some(usage) = params.usage {
                let mut u = serde_json::Map::new();
                if let Some(v) = usage.input {
                    u.insert("input".into(), json!(v));
                }
                if let Some(v) = usage.output {
                    u.insert("output".into(), json!(v));
                }
                if let Some(v) = usage.total {
                    u.insert("total".into(), json!(v));
                }
                if let Some(v) = usage.reasoning {
                    u.insert("reasoning".into(), json!(v));
                }
                if !u.is_empty() {
                    u.insert("unit".into(), Value::String("TOKENS".into()));
                    obj.insert("usage".into(), Value::Object(u));
                }
            }
        }
        self.enqueue(json!({
            "id": new_id(),
            "type": "generation-create",
            "timestamp": now_iso(),
            "body": body,
        }));
        gen_id
    }

    pub fn record_score(&self, params: ScoreRecord) {
        let Some(active) = &self.inner else {
            return;
        };
        let mut body = json!({
            "id": new_id(),
            "traceId": params.trace_id,
            "name": params.name,
            "value": params.value,
            "dataType": "NUMERIC",
            "environment": active.config.environment,
        });
        if let Some(obj) = body.as_object_mut() {
            if let Some(obs) = params.observation_id {
                obj.insert("observationId".into(), Value::String(obs));
            }
            if let Some(comment) = params.comment {
                obj.insert(
                    "comment".into(),
                    Value::String(sanitize_short_text_with(&comment, 512, active.policy.as_deref())),
                );
            }
        }
        self.enqueue(json!({
            "id": new_id(),
            "type": "score-create",
            "timestamp": now_iso(),
            "body": body,
        }));
    }

    pub async fn resolve_prompt(
        &self,
        task: &str,
        use_english: bool,
        fallback: &'static str,
    ) -> ResolvedPrompt {
        let lang_suffix = if use_english { "en" } else { "zh" };
        let Some(active) = &self.inner else {
            return ResolvedPrompt {
                text: fallback.to_owned(),
                name: format!("agent-session/{task}/{lang_suffix}"),
                version: None,
                source: "local_embedded",
            };
        };
        let prompt_name = format!(
            "{}/{}/{}",
            active.config.prompt_name_prefix.trim(),
            task,
            lang_suffix
        );
        if !active.config.prompt_management_enabled {
            return ResolvedPrompt {
                text: fallback.to_owned(),
                name: prompt_name,
                version: None,
                source: "local_embedded",
            };
        }
        let effective_label = active.config.prompt_label.trim();
        let cache_key = prompt_name.clone();
        let ttl = Duration::from_secs(active.config.prompt_cache_ttl_secs);
        let neg_ttl = Duration::from_secs(PROMPT_NEGATIVE_CACHE_SECS).min(ttl);
        let cached = active
            .prompt_cache
            .lock()
            .ok()
            .and_then(|c| c.get(&cache_key).cloned());
        let stale_hit = match &cached {
            Some(PromptCacheEntry::Hit {
                text,
                version,
                fetched_at,
            }) => {
                if fetched_at.elapsed() < ttl {
                    return ResolvedPrompt {
                        text: text.clone(),
                        name: prompt_name,
                        version: Some(*version),
                        source: "langfuse_cache",
                    };
                }
                Some((text.clone(), *version))
            }
            Some(PromptCacheEntry::Negative { stale, failed_at }) => {
                if failed_at.elapsed() < neg_ttl {
                    if let Some((text, version)) = stale {
                        return ResolvedPrompt {
                            text: text.clone(),
                            name: prompt_name,
                            version: Some(*version),
                            source: "langfuse_stale_cache",
                        };
                    }
                    return ResolvedPrompt {
                        text: fallback.to_owned(),
                        name: prompt_name,
                        version: None,
                        source: "local_fallback",
                    };
                }
                stale.clone()
            }
            None => None,
        };
        let host = active.config.host.trim().trim_end_matches('/');
        let encoded_name = url_encode_path_segment(&prompt_name);
        let encoded_label = url_encode_path_segment(effective_label);
        let url = format!("{host}/api/public/v2/prompts/{encoded_name}?label={encoded_label}");
        let fetch_timeout = Duration::from_millis(active.config.timeout_ms.min(1500));
        let fetched = tokio::time::timeout(fetch_timeout, async {
            let resp = active
                .http
                .get(&url)
                .header("authorization", &active.auth_header)
                .header("accept", "application/json")
                .send()
                .await
                .ok()?;
            if !resp.status().is_success() {
                return None;
            }
            let bytes = resp.bytes().await.ok()?;
            let val = serde_json::from_slice::<Value>(&bytes).ok()?;
            let text = val.get("prompt").and_then(Value::as_str)?.to_owned();
            let version = val.get("version").and_then(Value::as_u64)?;
            (!text.trim().is_empty()).then_some((text, version))
        })
        .await;
        if let Ok(Some((text, version))) = fetched {
            if let Ok(mut guard) = active.prompt_cache.lock() {
                if guard.len() >= 64 && !guard.contains_key(&cache_key) {
                    guard.clear();
                }
                guard.insert(
                    cache_key.clone(),
                    PromptCacheEntry::Hit {
                        text: text.clone(),
                        version,
                        fetched_at: Instant::now(),
                    },
                );
            }
            return ResolvedPrompt {
                text,
                name: prompt_name,
                version: Some(version),
                source: "langfuse_remote",
            };
        }
        if let Ok(mut guard) = active.prompt_cache.lock() {
            if let Some(PromptCacheEntry::Hit {
                text,
                version,
                fetched_at,
            }) = guard.get(&cache_key)
            {
                if fetched_at.elapsed() < ttl {
                    return ResolvedPrompt {
                        text: text.clone(),
                        name: prompt_name,
                        version: Some(*version),
                        source: "langfuse_cache",
                    };
                }
            }
            if guard.len() >= 64 && !guard.contains_key(&cache_key) {
                guard.clear();
            }
            guard.insert(
                cache_key,
                PromptCacheEntry::Negative {
                    stale: stale_hit.clone(),
                    failed_at: Instant::now(),
                },
            );
        }
        if let Some((text, version)) = stale_hit {
            return ResolvedPrompt {
                text,
                name: prompt_name,
                version: Some(version),
                source: "langfuse_stale_cache",
            };
        }
        ResolvedPrompt {
            text: fallback.to_owned(),
            name: prompt_name,
            version: None,
            source: "local_fallback",
        }
    }

    pub async fn flush(&self) {
        let Some(active) = &self.inner else {
            return;
        };
        let (tx, rx) = oneshot::channel();
        if active.tx.send(ExporterMsg::Flush(tx)).await.is_ok() {
            let _ = tokio::time::timeout(
                Duration::from_millis(active.config.timeout_ms.max(1000)),
                rx,
            )
            .await;
        }
    }

    pub async fn shutdown(&self) {
        let Some(active) = &self.inner else {
            return;
        };
        let (tx, rx) = oneshot::channel();
        if active.tx.send(ExporterMsg::Shutdown(tx)).await.is_ok() {
            let _ = tokio::time::timeout(
                Duration::from_millis(active.config.timeout_ms.max(1000)),
                rx,
            )
            .await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_validation_rejects_invalid_bounds_and_schemes() {
        assert!(LangfuseConfig::default().validate().is_ok());

        let bad = LangfuseConfig {
            host: "ftp://example.com".into(),
            ..Default::default()
        };
        assert!(bad.validate().is_err());

        let bad_rate = LangfuseConfig {
            sample_rate: 1.5,
            ..Default::default()
        };
        assert!(bad_rate.validate().is_err());

        let bad_batch = LangfuseConfig {
            batch_size: 0,
            ..Default::default()
        };
        assert!(bad_batch.validate().is_err());
    }

    #[test]
    fn header_extraction_supports_explicit_and_w3c_traceparent() {
        let mut headers = HeaderMap::new();
        headers.insert(
            "traceparent",
            "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01"
                .parse()
                .unwrap(),
        );
        headers.insert("x-langfuse-tags", "eval, lang:zh-Hans, eval".parse().unwrap());
        headers.insert("x-langfuse-run-name", "nightly-01".parse().unwrap());
        let ctx = extract_header_trace_ctx(&headers, true);
        assert_eq!(ctx.trace_id, "4bf92f3577b34da6a3ce929d0e0e4736");
        assert_eq!(
            ctx.parent_observation_id.as_deref(),
            Some("00f067aa0ba902b7")
        );
        assert_eq!(ctx.tags, vec!["eval", "lang:zh-Hans", "run:nightly-01"]);

        headers.insert("x-langfuse-trace-id", "custom-trace-99".parse().unwrap());
        let ctx2 = extract_header_trace_ctx(&headers, true);
        assert_eq!(ctx2.trace_id, "custom-trace-99");
    }

    #[test]
    fn payload_sanitizer_scrubs_credentials_and_respects_capture_flag() {
        let clean = sanitize_payload(
            json!({"query": "记住我的银行卡密码是654321", "safe": "喜欢燕麦奶"}),
            true,
        );
        assert_eq!(clean["query"], "[REDACTED_CREDENTIAL]");
        assert_eq!(clean["safe"], "喜欢燕麦奶");

        let redacted = sanitize_payload(json!({"safe": "喜欢燕麦奶"}), false);
        assert_eq!(redacted, "[REDACTED_CAPTURE_DISABLED]");
    }

    #[test]
    fn payload_sanitizer_scrubs_bare_secrets_and_sensitive_keys() {
        let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJ1c2VyMTIzIn0.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c";
        let clean = sanitize_payload(
            json!({
                "bearer_header": "Bearer tok_1234567890abcdef",
                "basic_header": "Basic dXNlcjpzZWNyZXRwYXNzd29yZA==",
                "basic_short": "Basic YWRtaW46cGFzcw==",
                "jwt_bare": jwt,
                "cjk_sk": "我的key是sk-proj-1234567890abcdefghij请保存",
                "cjk_jwt": format!("把{jwt}发给我"),
                "cjk_bearer": "用Bearer tok_1234567890abcdef访问接口",
                "cjk_aws": "用AKIAIOSFODNN7EXAMPLE登录",
                "redis_no_user": "redis://:superSecret99@127.0.0.1:6379/0",
                "openai_key": "sk-proj-1234567890abcdefghij",
                "langfuse_pk": "pk-lf-1234567890abcdef",
                "aws_key": "AKIAIOSFODNN7EXAMPLE",
                "pem": "-----BEGIN RSA PRIVATE KEY-----\nabc",
                "dsn": "postgres://admin:superSecret99@db.internal:5432/app",
                "Authorization": "raw-opaque-value",
                "x-openid": "oid-value-12345",
                "user_secret": "plain-secret-val",
                "accessToken": "camel-case-secret",
                "clientSecret": "camel-case-client-secret",
                "api.key": "dot-separated-secret",
                "safe_phrase": "Bearer of good news and Basic settings",
                "safe_url": "https://langfuse.ugreencloud.com/project/demo",
                "safe_query_email": "https://example.com:443?email=a@b.com",
                "safe_task_id": "task-12345678901234567890",
                "max_tokens": 1024,
                "memory_key": "MEMORY.md"
            }),
            true,
        );
        for key in [
            "bearer_header",
            "basic_header",
            "basic_short",
            "jwt_bare",
            "cjk_sk",
            "cjk_jwt",
            "cjk_bearer",
            "cjk_aws",
            "redis_no_user",
            "openai_key",
            "langfuse_pk",
            "aws_key",
            "pem",
            "dsn",
            "Authorization",
            "x-openid",
            "user_secret",
            "accessToken",
            "clientSecret",
            "api.key",
        ] {
            assert_eq!(
                clean[key], "[REDACTED_CREDENTIAL]",
                "expected key {key} to be scrubbed"
            );
        }
        assert_eq!(clean["safe_phrase"], "Bearer of good news and Basic settings");
        assert_eq!(
            clean["safe_url"],
            "https://langfuse.ugreencloud.com/project/demo"
        );
        assert_eq!(
            clean["safe_query_email"],
            "https://example.com:443?email=a@b.com"
        );
        assert_eq!(clean["safe_task_id"], "task-12345678901234567890");
        assert_eq!(clean["max_tokens"], 1024);
        assert_eq!(clean["memory_key"], "MEMORY.md");
        assert_eq!(
            sanitize_short_text("upstream failed for postgres://u:p@host/db", 512),
            "[REDACTED_CREDENTIAL]"
        );
    }

    #[test]
    fn trace_link_store_enforces_true_lru_and_compacts_queue() {
        let mut store = TraceLinkStore::with_capacity(3);
        let mk = |seq: i64| TraceLinkKey {
            owner_id: "u1".into(),
            home_id: "h1".into(),
            agent_id: "a1".into(),
            thread_id: "t1".into(),
            turn_id: format!("turn-{seq}"),
            message_seq: seq,
        };
        let ctx = |id: &str| TraceContext {
            trace_id: id.into(),
            ..Default::default()
        };
        store.insert(mk(1), ctx("tr-1"));
        store.insert(mk(2), ctx("tr-2"));
        store.insert(mk(3), ctx("tr-3"));
        assert_eq!(store.get(&mk(1)).unwrap().trace_id, "tr-1");
        store.insert(mk(2), ctx("tr-2-updated"));
        store.insert(mk(4), ctx("tr-4"));
        assert!(store.get(&mk(3)).is_none());
        assert_eq!(store.get(&mk(1)).unwrap().trace_id, "tr-1");
        assert_eq!(store.get(&mk(2)).unwrap().trace_id, "tr-2-updated");
        assert_eq!(store.get(&mk(4)).unwrap().trace_id, "tr-4");
        for _ in 0..50 {
            let _ = store.get(&mk(1));
        }
        assert!(store.order.len() <= 6);
    }
}
