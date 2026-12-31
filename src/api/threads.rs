use super::{is_voice_session_header, parse_device_id_header, principal, ApiState, Input, PathInput, QueryInput};
use crate::{
    error::{Error, Result},
    store::threads::{ListThreadMessagesInput, ListThreadsInput, UpsertThreadInput},
};
use axum::{extract::State, http::HeaderMap, Json};
use serde::Deserialize;
use serde_json::Value;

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
    Input(mut req): Input<UpsertThreadInput>,
) -> Result<Json<Value>> {
    require_public_writer(&s)?;
    let p = principal(&s, &headers, None, req.home_id.as_deref())?;
    let voice_session = is_voice_session_header(&headers)?;
    let hdr_device = parse_device_id_header(&headers)?;
    if req.device_id.is_none() {
        if let Some(dev) = hdr_device {
            req.device_id = Some(Some(dev));
        }
    }
    let t = s
        .store
        .upsert_public_thread_with_context(p, req, voice_session)
        .await?;
    Ok(Json(serde_json::to_value(t).map_err(|_| Error::Storage)?))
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
    Ok(Json(s.store.delete_public_thread(p, thread_id).await?))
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
