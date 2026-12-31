use crate::{
    config::AgentSocket,
    contract::{
        validate_device_principal, validate_subject_owner_id, CallerPrincipal, MessageInput, Scope,
        SecurityTier, SubjectKind, HOME_SHARED_OWNER,
    },
    error::{Error, Result},
    recall::Recall,
    store::Store,
};
mod entries;
mod memory_crud;
mod threads;

use axum::{
    extract::{DefaultBodyLimit, FromRequest, FromRequestParts, MatchedPath, Path, Query, State},
    http::{HeaderMap, Request, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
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

struct OptionalBytes(axum::body::Bytes);
impl<S> FromRequest<S> for OptionalBytes
where
    S: Send + Sync,
{
    type Rejection = Response;
    async fn from_request(
        request: axum::extract::Request,
        state: &S,
    ) -> std::result::Result<Self, Self::Rejection> {
        axum::body::Bytes::from_request(request, state)
            .await
            .map(Self)
            .map_err(|error| {
                let status = error.status();
                let code = match status {
                    StatusCode::PAYLOAD_TOO_LARGE => "body_too_large",
                    _ => "invalid_request",
                };
                (status, Json(json!({"error":{"code":code}}))).into_response()
            })
    }
}

struct QueryInput<T>(T);
impl<S, T> FromRequestParts<S> for QueryInput<T>
where
    S: Send + Sync,
    T: serde::de::DeserializeOwned,
{
    type Rejection = Response;
    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        state: &S,
    ) -> std::result::Result<Self, Self::Rejection> {
        Query::<T>::from_request_parts(parts, state)
            .await
            .map(|Query(value)| Self(value))
            .map_err(|_| Error::Invalid("invalid_query").into_response())
    }
}

struct PathInput<T>(T);
impl<S, T> FromRequestParts<S> for PathInput<T>
where
    S: Send + Sync,
    T: serde::de::DeserializeOwned + Send,
{
    type Rejection = Response;
    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        state: &S,
    ) -> std::result::Result<Self, Self::Rejection> {
        Path::<T>::from_request_parts(parts, state)
            .await
            .map(|Path(value)| Self(value))
            .map_err(|_| Error::Invalid("invalid_path").into_response())
    }
}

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
    #[serde(default)]
    lang: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct QueryRequest {
    thread_id: String,
    agent_id: Option<String>,
    query: String,
    #[serde(default)]
    lang: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PrivateRecallRequest {
    thread_id: String,
    agent_id: Option<String>,
    query: String,
    #[serde(default)]
    lang: Option<String>,
    #[serde(default)]
    timeout_ms: Option<Value>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RecentRequest {
    thread_id: String,
    agent_id: Option<String>,
    turn_count: Option<usize>,
    #[serde(default)]
    lang: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SearchRequest {
    thread_id: String,
    agent_id: Option<String>,
    query: String,
    #[serde(default)]
    lang: Option<String>,
    max_turns: Option<usize>,
    max_bytes: Option<usize>,
    #[serde(default)]
    timeout_ms: Option<Value>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FusedRecallRequest {
    thread_id: String,
    agent_id: Option<String>,
    query: String,
    #[serde(default)]
    lang: Option<String>,
    recent_turn_count: Option<usize>,
    max_turns: Option<usize>,
    max_bytes: Option<usize>,
    #[serde(default)]
    max_memories: Option<usize>,
}
fn default_true() -> bool {
    true
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct HealthQuery {
    #[serde(default)]
    ready: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WriteRequest {
    thread_id: String,
    agent_id: Option<String>,
    #[serde(default)]
    lang: Option<String>,
    #[serde(default = "default_true")]
    manage_memory: bool,
    #[serde(default)]
    public_refs: Option<Value>,
    messages: Vec<MessageInput>,
}

pub(crate) fn is_voice_session_header(headers: &HeaderMap) -> Result<bool> {
    let count = headers.get_all("x-session-source").iter().count();
    if count == 0 {
        return Ok(false);
    }
    if count > 1 {
        return Err(Error::Forbidden);
    }
    let raw = headers
        .get("x-session-source")
        .and_then(|h| h.to_str().ok())
        .filter(|s| !s.is_empty() && s.len() <= 32 && s.trim() == *s && !s.chars().any(char::is_control))
        .ok_or(Error::Forbidden)?;
    match raw {
        "client" => Ok(false),
        "voice" | "audio" | "speaker" => Ok(true),
        _ => Err(Error::Forbidden),
    }
}

pub(crate) fn parse_device_id_header(headers: &HeaderMap) -> Result<Option<String>> {
    let count = headers.get_all("x-device-id").iter().count();
    if count == 0 {
        return Ok(None);
    }
    if count > 1 {
        return Err(Error::Forbidden);
    }
    let raw = headers
        .get("x-device-id")
        .and_then(|h| h.to_str().ok())
        .filter(|s| !s.is_empty() && s.len() <= 128 && s.trim() == *s && !s.chars().any(char::is_control))
        .ok_or(Error::Forbidden)?;
    Ok(Some(raw.to_owned()))
}

pub fn principal(
    state: &ApiState,
    headers: &HeaderMap,
    requested_agent: Option<&str>,
    requested_home: Option<&str>,
) -> Result<CallerPrincipal> {
    let _ = is_voice_session_header(headers)?;
    let _ = parse_device_id_header(headers)?;
    if requested_agent.is_some_and(|id| id != state.caller.agent_id) {
        return Err(Error::Forbidden);
    }
    let single = |key: &str| -> Result<&str> {
        if headers.get_all(key).iter().count() != 1 {
            return Err(Error::Forbidden);
        }
        headers
            .get(key)
            .and_then(|h| h.to_str().ok())
            .filter(|s| !s.is_empty() && s.len() <= 512 && s.trim() == *s && !s.chars().any(char::is_control))
            .ok_or(Error::Forbidden)
    };
    let absent = |key: &str| -> Result<()> {
        if headers.get_all(key).iter().next().is_some() {
            return Err(Error::Forbidden);
        }
        Ok(())
    };
    let kind = SubjectKind::parse(single("x-subject-kind")?).ok_or(Error::Forbidden)?;
    let verification = single("x-speaker-verification")?;
    let (owner_id, home_id, security_tier) = match (kind, verification) {
        (SubjectKind::User, "verified") => {
            absent("x-device-principal")?;
            let openid = single("x-openid")?;
            let home = single("x-home-id")?;
            let digest = Sha256::digest(openid.as_bytes());
            (format!("usr:{digest:x}"), home.to_owned(), SecurityTier::Verified)
        }
        (SubjectKind::User, "device_bound_unverified") => {
            absent("x-device-principal")?;
            let openid = single("x-openid")?;
            let home = single("x-home-id")?;
            let digest = Sha256::digest(openid.as_bytes());
            (
                format!("usr:{digest:x}"),
                home.to_owned(),
                SecurityTier::UnverifiedVoice,
            )
        }
        (SubjectKind::DevicePublic, "public_unverified") => {
            absent("x-openid")?;
            let dev = single("x-device-principal")?;
            let (parsed_home, _sn) = validate_device_principal(dev)?;
            if headers.get_all("x-home-id").iter().next().is_some() {
                let hdr_home = single("x-home-id")?;
                if hdr_home != parsed_home {
                    return Err(Error::Forbidden);
                }
            }
            (dev.to_owned(), parsed_home, SecurityTier::DevicePublic)
        }
        _ => return Err(Error::Forbidden),
    };
    if owner_id == HOME_SHARED_OWNER || home_id.len() > 256 {
        return Err(Error::Forbidden);
    }
    if requested_home.is_some_and(|h| h != home_id) {
        return Err(Error::Forbidden);
    }
    let out = CallerPrincipal {
        owner_id,
        home_id,
        agent_id: state.caller.agent_id.clone(),
        subject_kind: kind,
        security_tier,
    };
    out.to_scope("_".into()).validate()?;
    Ok(out)
}

fn scope(
    state: &ApiState,
    headers: &HeaderMap,
    thread: String,
    requested_agent: Option<String>,
) -> Result<Scope> {
    let caller = principal(state, headers, requested_agent.as_deref(), None)?;
    if !caller.security_tier.is_verified() {
        return Err(Error::Forbidden);
    }
    let scope = caller.to_scope(thread);
    scope.validate()?;
    Ok(scope)
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct AdminSubjectPurgeRequest {
    #[serde(default, alias = "rawOpenid")]
    raw_openid: Option<String>,
    #[serde(default, alias = "homeId")]
    home_id: Option<String>,
    #[serde(default, alias = "includeHome")]
    include_home: bool,
}
pub fn router(state: ApiState) -> Router {
    if state.caller.admin {
        let admin_router = Router::new()
            .route("/healthz", get(healthz))
            .route("/v1/admin/subjects/{segment}", post(admin_subject_action));
        return admin_router
            .fallback(|| async { Error::Forbidden })
            .layer(DefaultBodyLimit::max(256 * 1024))
            .layer(middleware::from_fn_with_state(state.clone(), observe))
            .with_state(state);
    }
    let compact_routes = Router::new()
        .route("/healthz", get(healthz))
        .route("/v1/context/public", post(public_context))
        .route("/v1/context/private/recent", post(private_recent))
        .route("/v1/context/private/search", post(private_search))
        .route("/v1/threads/{thread_id}", delete(threads::delete_thread))
        .route(
            "/v1/threads/{thread_id}/messages",
            get(threads::list_thread_messages),
        )
        .route("/v1/memory/public/recall", post(public_memory))
        .route("/v1/memory/private/recall", post(private_memory))
        .route("/v1/recall/fused", post(fused_recall))
        .route(
            "/v1/admin/subjects/{segment}",
            post(|| async { Error::Forbidden }),
        )
        .layer(DefaultBodyLimit::max(96 * 1024));
    let rich_routes = Router::new()
        .route("/v1/messages", post(write))
        .route(
            "/v1/threads",
            get(threads::list_threads).put(threads::upsert_thread),
        )
        .route(
            "/v1/private-entries",
            get(entries::list_private_entries).post(entries::handle_private_entries),
        )
        .route(
            "/v1/memory/public",
            get(memory_crud::list_public)
                .put(memory_crud::upsert_public)
                .delete(memory_crud::delete_public),
        )
        .route(
            "/v1/memory/private",
            get(memory_crud::list_private)
                .put(memory_crud::upsert_private)
                .delete(memory_crud::delete_private),
        )
        .layer(DefaultBodyLimit::max(2 * 1024 * 1024));
    compact_routes
        .merge(rich_routes)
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
async fn healthz(
    State(s): State<ApiState>,
    QueryInput(q): QueryInput<HealthQuery>,
) -> Result<Json<Value>> {
    if !q.ready {
        return Ok(Json(json!({"status":"ok"})));
    }
    s.store.readiness().await?;
    tokio::time::timeout(
        Duration::from_millis(200),
        tokio::net::UnixStream::connect(&s.model_socket),
    )
    .await
    .map_err(|_| Error::DependencyUnavailable)?
    .map_err(|_| Error::DependencyUnavailable)?;
    Ok(Json(json!({
        "status":"ready",
        "storage":"ready",
        "model_transport_ready":true,
        "model_inference_checked":false
    })))
}
fn resolve_message_lang(
    req_lang: Option<crate::lang::Lang>,
    msg: &mut MessageInput,
    default_lang: crate::lang::Lang,
) -> Result<crate::lang::Lang> {
    let msg_lang = if msg.lang.trim().is_empty() {
        None
    } else {
        Some(crate::lang::Lang::parse(&msg.lang).ok_or(Error::Invalid("invalid_message"))?)
    };
    if let (Some(a), Some(b)) = (req_lang, msg_lang) {
        if a != b {
            return Err(Error::Invalid("invalid_lang"));
        }
    }
    let resolved =
        crate::lang::resolve_api_lang_with_default(msg_lang.or(req_lang), &msg.content, default_lang);
    msg.lang = resolved.as_str().to_owned();
    Ok(resolved)
}

async fn write(
    State(s): State<ApiState>,
    h: HeaderMap,
    Input(r): Input<WriteRequest>,
) -> Result<Json<Value>> {
    let p = principal(&s, &h, r.agent_id.as_deref(), None)?;
    let voice_session = is_voice_session_header(&h)?;
    let hdr_device_id = parse_device_id_header(&h)?;
    let req_lang = parse_optional_lang(r.lang.as_deref())?;
    let mut batch = r.messages;
    if batch.is_empty() || batch.len() > 64 {
        return Err(Error::Invalid("invalid_messages"));
    }
    for m in &mut batch {
        resolve_message_lang(req_lang, m, s.store.default_lang())?;
    }
    if !p.security_tier.is_verified() {
        if !s.caller.public_writer {
            return Err(Error::Forbidden);
        }
        let res = s
            .store
            .append_non_verified_public_batch_with_context(
                p,
                r.thread_id,
                batch,
                r.public_refs,
                voice_session,
                hdr_device_id,
            )
            .await?;
        return Ok(Json(res));
    }
    let scope = p.to_scope(r.thread_id);
    scope.validate()?;
    if r.public_refs.is_some() && !s.caller.public_writer {
        return Err(Error::Forbidden);
    }
    let manage_memory = r.manage_memory && !voice_session;
    let output = s
        .store
        .append_batch_with_session_context(
            scope,
            batch,
            manage_memory,
            r.public_refs,
            voice_session,
            hdr_device_id,
        )
        .await?;
    if manage_memory {
        s.wake.notify_waiters();
    }
    Ok(Json(output))
}

async fn public_context(
    State(s): State<ApiState>,
    h: HeaderMap,
    Input(r): Input<ContextRequest>,
) -> Result<Json<Value>> {
    let _ = parse_optional_lang(r.lang.as_deref())?;
    let sc = scope(&s, &h, r.thread_id, r.agent_id)?;
    Ok(Json(s.recall.public_context(sc).await?))
}

async fn private_recent(
    State(s): State<ApiState>,
    h: HeaderMap,
    Input(r): Input<RecentRequest>,
) -> Result<Json<Value>> {
    let _ = parse_optional_lang(r.lang.as_deref())?;
    let sc = scope(&s, &h, r.thread_id, r.agent_id)?;
    let turns = r.turn_count.unwrap_or(2);
    Ok(Json(s.recall.private_recent(sc, turns).await?))
}

fn parse_optional_lang(raw: Option<&str>) -> Result<Option<crate::lang::Lang>> {
    match raw.map(str::trim) {
        None | Some("") => Ok(None),
        Some(value) => crate::lang::Lang::parse(value)
            .map(Some)
            .ok_or(Error::Invalid("invalid_lang")),
    }
}

fn clamp_recall_timeout_ms(raw: Option<u64>, request_timeout: Duration) -> Option<u64> {
    raw.map(|ms| {
        if ms == 0 {
            0
        } else {
            let cap = (request_timeout.as_millis() as u64)
                .saturating_sub(1000)
                .max(1);
            ms.min(cap)
        }
    })
}

async fn private_search(
    State(s): State<ApiState>,
    h: HeaderMap,
    Input(r): Input<SearchRequest>,
) -> Result<Json<Value>> {
    let model_timeout_ms = clamp_recall_timeout_ms(
        crate::recall::parse_model_timeout_ms(r.timeout_ms.as_ref()),
        s.request_timeout,
    );
    let explicit_lang = parse_optional_lang(r.lang.as_deref())?;
    let sc = scope(&s, &h, r.thread_id, r.agent_id)?;
    let max_turns = r.max_turns.unwrap_or(10);
    let max_bytes = r.max_bytes.unwrap_or(4096);
    Ok(Json(
        s.recall
            .search_private_context_with_options(
                sc,
                &r.query,
                max_turns,
                max_bytes,
                model_timeout_ms,
                explicit_lang,
            )
            .await?,
    ))
}

async fn public_memory(
    State(s): State<ApiState>,
    h: HeaderMap,
    Input(r): Input<QueryRequest>,
) -> Result<Json<Value>> {
    let explicit_lang = parse_optional_lang(r.lang.as_deref())?;
    let p = principal(&s, &h, r.agent_id.as_deref(), None)?;
    let sc = p.to_scope(r.thread_id);
    sc.validate()?;
    Ok(Json(
        s.recall
            .shared_memory_with_tier_and_lang(sc, p.security_tier, &r.query, explicit_lang)
            .await?,
    ))
}

async fn private_memory(
    State(s): State<ApiState>,
    h: HeaderMap,
    Input(r): Input<PrivateRecallRequest>,
) -> Result<Json<Value>> {
    let model_timeout_ms = clamp_recall_timeout_ms(
        crate::recall::parse_model_timeout_ms(r.timeout_ms.as_ref()),
        s.request_timeout,
    );
    let explicit_lang = parse_optional_lang(r.lang.as_deref())?;
    let sc = scope(&s, &h, r.thread_id, r.agent_id)?;
    Ok(Json(
        s.recall
            .private_memory_with_options(sc, &r.query, model_timeout_ms, explicit_lang)
            .await?,
    ))
}

async fn fused_recall(
    State(s): State<ApiState>,
    h: HeaderMap,
    Input(r): Input<FusedRecallRequest>,
) -> Result<Json<Value>> {
    let explicit_lang = parse_optional_lang(r.lang.as_deref())?;
    let sc = scope(&s, &h, r.thread_id, r.agent_id)?;
    let recent_turn_count = r.recent_turn_count.unwrap_or(4);
    let max_turns = r.max_turns.unwrap_or(5);
    let max_bytes = r.max_bytes.unwrap_or(4096);
    Ok(Json(
        s.recall
            .fused_recall_with_max_memories(
                sc,
                &r.query,
                recent_turn_count,
                max_turns,
                max_bytes,
                explicit_lang,
                r.max_memories,
            )
            .await?,
    ))
}

async fn admin_subject_action(
    State(s): State<ApiState>,
    Path(segment): Path<String>,
    OptionalBytes(body): OptionalBytes,
) -> Result<Json<Value>> {
    let owner_id = segment
        .strip_suffix(":purge")
        .ok_or(Error::NotFound)?
        .to_owned();
    admin_subject_purge_impl(s, owner_id, body).await
}

async fn admin_subject_purge_impl(
    s: ApiState,
    owner_id: String,
    body: axum::body::Bytes,
) -> Result<Json<Value>> {
    if !s.caller.admin {
        return Err(Error::Forbidden);
    }
    validate_subject_owner_id(&owner_id)?;
    let req: AdminSubjectPurgeRequest = if body.is_empty() {
        AdminSubjectPurgeRequest::default()
    } else {
        serde_json::from_slice(&body).map_err(|_| Error::Invalid("invalid_request"))?
    };
    if let Some(ref raw_openid) = req.raw_openid {
        if raw_openid.is_empty()
            || raw_openid.len() > 512
            || raw_openid.trim() != raw_openid
            || raw_openid.chars().any(char::is_control)
        {
            return Err(Error::Invalid("invalid_raw_openid"));
        }
        let digest = Sha256::digest(raw_openid.as_bytes());
        let expected = format!("usr:{digest:x}");
        if expected != owner_id {
            return Err(Error::Invalid("raw_openid_mismatch"));
        }
    }
    s.store
        .purge_subject(owner_id.clone(), req.home_id, req.include_home)
        .await?;
    Ok(Json(json!({"status": "purged", "ownerId": owner_id})))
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
