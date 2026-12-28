use super::{emit_api_trace, principal, ApiState, Input, PathInput, QueryInput};
use crate::{
    error::{Error, Result},
    store::threads::{ListThreadMessagesInput, ListThreadsInput, UpsertThreadInput},
};
use axum::{extract::State, http::HeaderMap, Json};
use serde::Deserialize;
use serde_json::{json, Value};
use std::time::Instant;

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct DeleteThreadQuery {
    home_id: Option<String>,
}

fn require_public_writer(state: &ApiState) -> Result<()> {
    if !state.caller.public_writer {
        return Err(Error::Forbidden);
    }
    Ok(())
}

pub(super) async fn upsert_thread(
    State(s): State<ApiState>,
    headers: HeaderMap,
    Input(req): Input<UpsertThreadInput>,
) -> Result<Json<Value>> {
    require_public_writer(&s)?;
    let started = Instant::now();
    let p = principal(&s, &headers, None, req.home_id.as_deref())?;
    let meta_in = json!({
        "threadId": req.thread_id,
        "threadType": req.thread_type.as_deref().unwrap_or("default"),
        "securityTier": p.security_tier.as_str(),
    });
    let res = s
        .store
        .upsert_public_thread(p.clone(), req)
        .await
        .and_then(|t| serde_json::to_value(t).map_err(|_| Error::Storage));
    let trace_tid = res
        .as_ref()
        .ok()
        .and_then(|v| v.get("threadId").and_then(Value::as_str))
        .unwrap_or("_")
        .to_owned();
    let meta_out = res.as_ref().map(|v| {
        json!({
            "threadId": v.get("threadId"),
            "contentRevision": v.get("contentRevision"),
            "securityTier": v.get("securityTier")
        })
    });
    emit_api_trace(
        &s,
        &p.to_scope(trace_tid),
        "api.threads.upsert",
        "threads",
        None,
        meta_in,
        &meta_out.map_err(|e| match e {
            Error::Conflict(c) => Error::Conflict(c),
            Error::Invalid(c) => Error::Invalid(c),
            Error::Forbidden => Error::Forbidden,
            Error::NotFound => Error::NotFound,
            _ => Error::Storage,
        }),
        started.elapsed().as_millis() as u64,
    );
    Ok(Json(res?))
}

pub(super) async fn list_threads(
    State(s): State<ApiState>,
    headers: HeaderMap,
    QueryInput(req): QueryInput<ListThreadsInput>,
) -> Result<Json<Value>> {
    let p = principal(&s, &headers, None, req.home_id.as_deref())?;
    let res = s.store.list_public_threads(p, req).await?;
    Ok(Json(serde_json::to_value(res).map_err(|_| Error::Storage)?))
}

pub(super) async fn delete_thread(
    State(s): State<ApiState>,
    headers: HeaderMap,
    PathInput(thread_id): PathInput<String>,
    QueryInput(req): QueryInput<DeleteThreadQuery>,
) -> Result<Json<Value>> {
    require_public_writer(&s)?;
    let p = principal(&s, &headers, None, req.home_id.as_deref())?;
    let res = s.store.delete_public_thread(p, thread_id).await?;
    Ok(Json(res))
}

pub(super) async fn list_thread_messages(
    State(s): State<ApiState>,
    headers: HeaderMap,
    PathInput(thread_id): PathInput<String>,
    QueryInput(req): QueryInput<ListThreadMessagesInput>,
) -> Result<Json<Value>> {
    let p = principal(&s, &headers, None, req.home_id.as_deref())?;
    let res = s
        .store
        .list_public_thread_messages(p, thread_id, req)
        .await?;
    Ok(Json(serde_json::to_value(res).map_err(|_| Error::Storage)?))
}
