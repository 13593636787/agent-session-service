use crate::{
    config::AgentSocket,
    contract::{MessageInput, Scope},
    error::{Error, Result},
    recall::Recall,
    store::Store,
};
use axum::{
    extract::{DefaultBodyLimit, FromRequest, MatchedPath, State},
    http::{HeaderMap, Request, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
use tokio::sync::Notify;

/// Keep protocol errors stable and never echo request values from serde errors.
struct Input<T>(T);
impl<S, T> FromRequest<S> for Input<T>
where
    S: Send + Sync,
    T: serde::de::DeserializeOwned,
{
    type Rejection = Response;
    async fn from_request(
        request: axum::extract::Request,
        state: &S,
    ) -> std::result::Result<Self, Self::Rejection> {
        Json::<T>::from_request(request, state)
            .await
            .map(|Json(value)| Self(value))
            .map_err(|error| {
                let status = error.status();
                let code = match status {
                    StatusCode::PAYLOAD_TOO_LARGE => "body_too_large",
                    StatusCode::UNSUPPORTED_MEDIA_TYPE => "unsupported_media_type",
                    _ => "invalid_request",
                };
                (status, Json(json!({"error":{"code":code}}))).into_response()
            })
    }
}

#[derive(Clone)]
pub struct ApiState {
    pub store: Store,
    pub recall: Arc<Recall>,
    pub caller: AgentSocket,
    pub wake: Arc<Notify>,
    pub request_timeout: Duration,
    pub model_socket: PathBuf,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ContextRequest {
    thread_id: String,
    agent_id: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct QueryRequest {
    thread_id: String,
    agent_id: Option<String>,
    query: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PrivateRecallRequest {
    thread_id: String,
    agent_id: Option<String>,
    query: String,
    #[serde(default)]
    timeout_ms: Option<Value>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RecentRequest {
    thread_id: String,
    agent_id: Option<String>,
    turn_count: Option<usize>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SearchRequest {
    thread_id: String,
    agent_id: Option<String>,
    query: String,
    max_turns: Option<usize>,
    max_bytes: Option<usize>,
    #[serde(default)]
    timeout_ms: Option<Value>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WriteRequest {
    thread_id: String,
    agent_id: Option<String>,
    message: MessageInput,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MemoryWriteRequest {
    thread_id: String,
    agent_id: Option<String>,
    turn_id: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClearRequest {
    thread_id: String,
    agent_id: Option<String>,
    scope: MemoryScope,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RetryRequest {
    thread_id: String,
    agent_id: Option<String>,
    turn_id: String,
    kind: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum MemoryScope {
    Public,
    Private,
}

fn scope(
    state: &ApiState,
    headers: &HeaderMap,
    thread: String,
    requested_agent: Option<String>,
) -> Result<Scope> {
    if requested_agent.is_some_and(|id| id != state.caller.agent_id) {
        return Err(Error::Forbidden);
    }
    let text = |key: &str| {
        if headers.get_all(key).iter().count() != 1 {
            return Err(Error::Forbidden);
        }
        headers
            .get(key)
            .and_then(|h| h.to_str().ok())
            .filter(|s| !s.is_empty() && s.len() <= 512 && s.trim() == *s)
            .ok_or(Error::Forbidden)
    };
    // Only an authenticated local gateway/agent UID may inject these headers.
    // Unverified/device-public modes fail closed instead of sharing user data.
    if text("x-subject-kind")? != "user" || text("x-speaker-verification")? != "verified" {
        return Err(Error::Forbidden);
    }
    let openid = text("x-openid")?;
    let home = text("x-home-id")?;
    let digest = Sha256::digest(openid.as_bytes());
    let scope = Scope {
        owner_id: format!("usr:{digest:x}"),
        home_id: home.into(),
        thread_id: thread,
        agent_id: state.caller.agent_id.clone(),
    };
    scope.validate()?;
    Ok(scope)
}
pub fn router(state: ApiState) -> Router {
    if state.caller.admin {
        return Router::new()
            .route("/healthz", get(|| async { Json(json!({"status":"ok"})) }))
            .route("/readyz", get(ready))
            .route("/v1/admin/purge", post(purge))
            .route("/v1/admin/maintenance/notifications", post(notifications))
            .route("/v1/admin/maintenance/inspect", post(inspect_dead))
            .route("/v1/admin/maintenance/resolve", post(resolve_dead))
            .fallback(|| async { Error::Forbidden })
            .layer(DefaultBodyLimit::max(96 * 1024))
            .layer(middleware::from_fn_with_state(state.clone(), observe))
            .with_state(state);
    }
    let router = Router::new()
        .route("/healthz", get(|| async { Json(json!({"status":"ok"})) }))
        .route("/readyz", get(ready))
        .route("/v1/messages", post(write))
        .route("/v1/context/public", post(public_context))
        .route("/v1/context/private/recent", post(private_recent))
        .route("/v1/context/private/search", post(private_search))
        .route("/v1/memory/public/recall", post(public_memory))
        .route("/v1/memory/public/state", post(public_state))
        .route("/v1/memory/private/state", post(private_state))
        .route("/v1/memory/private/recall", post(private_memory))
        .route("/v1/memory/write", post(memory_write))
        .route("/v1/memory/clear", post(clear))
        .route("/v1/threads/delete", post(delete_thread))
        .route("/v1/maintenance/status", post(jobs))
        .route("/v1/maintenance/retry", post(retry))
        .route("/v1/admin/purge", post(|| async { Error::Forbidden }))
        .layer(DefaultBodyLimit::max(96 * 1024));
    router
        .layer(middleware::from_fn_with_state(state.clone(), observe))
        .with_state(state)
}
static REQUEST_SEQ: AtomicU64 = AtomicU64::new(1);
async fn observe(
    State(state): State<ApiState>,
    request: Request<axum::body::Body>,
    next: Next,
) -> Response {
    let start = Instant::now();
    let request_id = REQUEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let route = request
        .extensions()
        .get::<MatchedPath>()
        .map(|path| path.as_str().to_owned())
        .unwrap_or_else(|| "unmatched".to_owned());
    let response = tokio::time::timeout(state.request_timeout, next.run(request))
        .await
        .unwrap_or_else(|_| Error::Deadline.into_response());
    tracing::info!(
        stage = "http",
        request_id,
        route,
        status = response.status().as_u16(),
        elapsed_ms = start.elapsed().as_millis() as u64
    );
    response
}
async fn ready(State(s): State<ApiState>) -> Result<Json<Value>> {
    s.store.readiness().await?;
    tokio::time::timeout(
        Duration::from_millis(200),
        tokio::net::UnixStream::connect(&s.model_socket),
    )
    .await
    .map_err(|_| Error::DependencyUnavailable)?
    .map_err(|_| Error::DependencyUnavailable)?;
    Ok(Json(
        json!({"status":"ready","storage":"ready","model_transport_ready":true,
        "model_inference_checked":false}),
    ))
}
async fn write(
    State(s): State<ApiState>,
    h: HeaderMap,
    Input(r): Input<WriteRequest>,
) -> Result<Json<Value>> {
    let scope = scope(&s, &h, r.thread_id, r.agent_id)?;
    let output = s.store.append(scope, r.message).await?;
    s.wake.notify_waiters();
    Ok(Json(output))
}
async fn public_context(
    State(s): State<ApiState>,
    h: HeaderMap,
    Input(r): Input<ContextRequest>,
) -> Result<Json<Value>> {
    Ok(Json(
        s.recall
            .public_context(scope(&s, &h, r.thread_id, r.agent_id)?)
            .await?,
    ))
}
async fn private_recent(
    State(s): State<ApiState>,
    h: HeaderMap,
    Input(r): Input<RecentRequest>,
) -> Result<Json<Value>> {
    Ok(Json(
        s.recall
            .private_recent(
                scope(&s, &h, r.thread_id, r.agent_id)?,
                r.turn_count.unwrap_or(2),
            )
            .await?,
    ))
}
async fn private_search(
    State(s): State<ApiState>,
    h: HeaderMap,
    Input(r): Input<SearchRequest>,
) -> Result<Json<Value>> {
    let model_timeout_ms = crate::recall::parse_model_timeout_ms(r.timeout_ms.as_ref());
    Ok(Json(
        s.recall
            .search_private_context_with_timeout(
                scope(&s, &h, r.thread_id, r.agent_id)?,
                &r.query,
                r.max_turns.unwrap_or(10),
                r.max_bytes.unwrap_or(4096),
                model_timeout_ms,
            )
            .await?,
    ))
}
async fn public_memory(
    State(s): State<ApiState>,
    h: HeaderMap,
    Input(r): Input<QueryRequest>,
) -> Result<Json<Value>> {
    Ok(Json(
        s.recall
            .shared_memory(scope(&s, &h, r.thread_id, r.agent_id)?, &r.query)
            .await?,
    ))
}
async fn private_memory(
    State(s): State<ApiState>,
    h: HeaderMap,
    Input(r): Input<PrivateRecallRequest>,
) -> Result<Json<Value>> {
    let model_timeout_ms = crate::recall::parse_model_timeout_ms(r.timeout_ms.as_ref());
    Ok(Json(
        s.recall
            .private_memory_with_timeout(
                scope(&s, &h, r.thread_id, r.agent_id)?,
                &r.query,
                model_timeout_ms,
            )
            .await?,
    ))
}
async fn memory_write(
    State(s): State<ApiState>,
    h: HeaderMap,
    Input(r): Input<MemoryWriteRequest>,
) -> Result<Json<Value>> {
    let result = s
        .store
        .enqueue_memory(scope(&s, &h, r.thread_id, r.agent_id)?, r.turn_id)
        .await?;
    s.wake.notify_waiters();
    Ok(Json(result))
}
async fn jobs(
    State(s): State<ApiState>,
    h: HeaderMap,
    Input(r): Input<ContextRequest>,
) -> Result<Json<Value>> {
    Ok(Json(
        s.store
            .jobs(scope(&s, &h, r.thread_id, r.agent_id)?)
            .await?,
    ))
}
async fn clear(
    State(s): State<ApiState>,
    h: HeaderMap,
    Input(r): Input<ClearRequest>,
) -> Result<Json<Value>> {
    let shared = matches!(r.scope, MemoryScope::Public);
    if shared && !s.caller.public_writer {
        return Err(Error::Forbidden);
    }
    s.store
        .clear_memory(scope(&s, &h, r.thread_id, r.agent_id)?, shared)
        .await?;
    Ok(Json(json!({"status":"cleared"})))
}
async fn delete_thread(
    State(s): State<ApiState>,
    h: HeaderMap,
    Input(r): Input<ContextRequest>,
) -> Result<Json<Value>> {
    if !s.caller.public_writer {
        return Err(Error::Forbidden);
    }
    s.store
        .delete_thread(scope(&s, &h, r.thread_id, r.agent_id)?)
        .await?;
    Ok(Json(json!({"status":"deleted"})))
}
async fn retry(
    State(s): State<ApiState>,
    h: HeaderMap,
    Input(r): Input<RetryRequest>,
) -> Result<Json<Value>> {
    let result = s
        .store
        .retry_job(scope(&s, &h, r.thread_id, r.agent_id)?, r.kind, r.turn_id)
        .await?;
    s.wake.notify_waiters();
    Ok(Json(result))
}
async fn purge(
    State(s): State<ApiState>,
    h: HeaderMap,
    Input(r): Input<ContextRequest>,
) -> Result<Json<Value>> {
    if !s.caller.admin {
        return Err(Error::Forbidden);
    }
    s.store
        .purge_owner(scope(&s, &h, r.thread_id, r.agent_id)?)
        .await?;
    Ok(Json(json!({"status":"purged"})))
}

async fn public_state(
    State(s): State<ApiState>,
    h: HeaderMap,
    Input(r): Input<ContextRequest>,
) -> Result<Json<Value>> {
    let categories = s
        .store
        .shared(scope(&s, &h, r.thread_id, r.agent_id)?)
        .await?;
    Ok(Json(json!({"categories":categories})))
}
async fn private_state(
    State(s): State<ApiState>,
    h: HeaderMap,
    Input(r): Input<ContextRequest>,
) -> Result<Json<Value>> {
    let snapshot = s
        .store
        .private(scope(&s, &h, r.thread_id, r.agent_id)?)
        .await?;
    Ok(Json(
        json!({"revision":snapshot.revision,"memory":snapshot.entries,
        "content_bytes":crate::contract::memory_bytes(&snapshot.entries),
        "limits":{"memory_items":crate::contract::MEMORY_ITEMS,"new_memory_text_bytes":crate::contract::MEMORY_TEXT_BYTES}}),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NotificationRequest {
    agent_id: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InspectRequest {
    agent_id: String,
    job_id: i64,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ResolveRequest {
    agent_id: String,
    decision: crate::store::ReviewDecision,
}
fn admin_scope(s: &ApiState, h: &HeaderMap, agent: String) -> Result<Scope> {
    if !s.caller.admin {
        return Err(Error::Forbidden);
    }
    let mut target = scope(s, h, "maintenance".into(), None)?;
    target.agent_id = agent;
    target.validate()?;
    Ok(target)
}
async fn notifications(
    State(s): State<ApiState>,
    h: HeaderMap,
    Input(r): Input<NotificationRequest>,
) -> Result<Json<Value>> {
    Ok(Json(
        s.store
            .maintenance_notifications(admin_scope(&s, &h, r.agent_id)?)
            .await?,
    ))
}
async fn inspect_dead(
    State(s): State<ApiState>,
    h: HeaderMap,
    Input(r): Input<InspectRequest>,
) -> Result<Json<Value>> {
    Ok(Json(
        s.store
            .inspect_dead_job(admin_scope(&s, &h, r.agent_id)?, r.job_id)
            .await?,
    ))
}
async fn resolve_dead(
    State(s): State<ApiState>,
    h: HeaderMap,
    Input(r): Input<ResolveRequest>,
) -> Result<Json<Value>> {
    let result = s
        .store
        .resolve_dead_job(admin_scope(&s, &h, r.agent_id)?, r.decision)
        .await?;
    s.wake.notify_waiters();
    Ok(Json(result))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_recall_request_accepts_optional_and_invalid_timeout_ms_while_rejecting_unknown_fields(
    ) {
        let omitted: PrivateRecallRequest =
            serde_json::from_value(json!({"thread_id": "t1", "query": "我喜欢什么咖啡？"}))
                .unwrap();
        assert_eq!(
            crate::recall::parse_model_timeout_ms(omitted.timeout_ms.as_ref()),
            None
        );

        let valid: PrivateRecallRequest = serde_json::from_value(
            json!({"thread_id": "t1", "query": "我喜欢什么咖啡？", "timeout_ms": 1500}),
        )
        .unwrap();
        assert_eq!(
            crate::recall::parse_model_timeout_ms(valid.timeout_ms.as_ref()),
            Some(1500)
        );

        for bypass in [json!(0), json!(-1), json!(-10)] {
            let parsed: PrivateRecallRequest = serde_json::from_value(
                json!({"thread_id": "t1", "query": "我喜欢什么咖啡？", "timeout_ms": bypass}),
            )
            .unwrap();
            assert_eq!(
                crate::recall::parse_model_timeout_ms(parsed.timeout_ms.as_ref()),
                Some(0)
            );
            let search: SearchRequest = serde_json::from_value(
                json!({"thread_id": "t1", "query": "昨天聊了什么？", "timeout_ms": bypass}),
            )
            .unwrap();
            assert_eq!(
                crate::recall::parse_model_timeout_ms(search.timeout_ms.as_ref()),
                Some(0)
            );
        }

        for invalid in [
            json!(null),
            json!(1.5),
            json!("3000"),
            json!(true),
            json!(180_001),
        ] {
            let parsed: PrivateRecallRequest = serde_json::from_value(
                json!({"thread_id": "t1", "query": "我喜欢什么咖啡？", "timeout_ms": invalid}),
            )
            .unwrap();
            assert_eq!(
                crate::recall::parse_model_timeout_ms(parsed.timeout_ms.as_ref()),
                None
            );
            let search: SearchRequest = serde_json::from_value(
                json!({"thread_id": "t1", "query": "昨天聊了什么？", "timeout_ms": invalid}),
            )
            .unwrap();
            assert_eq!(
                crate::recall::parse_model_timeout_ms(search.timeout_ms.as_ref()),
                None
            );
        }

        let valid_search: SearchRequest = serde_json::from_value(
            json!({"thread_id": "t1", "query": "昨天聊了什么？", "timeout_ms": 2000}),
        )
        .unwrap();
        assert_eq!(
            crate::recall::parse_model_timeout_ms(valid_search.timeout_ms.as_ref()),
            Some(2000)
        );

        let unknown = serde_json::from_value::<PrivateRecallRequest>(
            json!({"thread_id": "t1", "query": "我喜欢什么咖啡？", "unknown": 1}),
        );
        assert!(unknown.is_err());
        let unknown_search = serde_json::from_value::<SearchRequest>(
            json!({"thread_id": "t1", "query": "昨天聊了什么？", "unknown": 1}),
        );
        assert!(unknown_search.is_err());
    }
}
