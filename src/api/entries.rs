use super::{principal, ApiState, Input, QueryInput};
use crate::{
    error::{Error, Result},
    store::entries::{ClearPrivateEntriesInput, ListPrivateEntriesInput, WritePrivateEntryInput},
};
use axum::{extract::State, http::HeaderMap, Json};
use serde::Deserialize;
use serde_json::Value;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct PrivateEntriesRequest {
    #[serde(default)]
    clear: bool,
    home_id: Option<String>,
    agent_id: Option<String>,
    thread_id: Option<String>,
    ephemeral_session_id: Option<String>,
    parent_turn_id: Option<String>,
    parent_message_id: Option<String>,
    sub_task_id: Option<String>,
    entry_kind: Option<String>,
    entry_kinds: Option<Vec<String>>,
    payload: Option<Value>,
    idempotency_key: Option<String>,
    expires_at_ms: Option<i64>,
    ttl_ms: Option<i64>,
}

pub(super) async fn handle_private_entries(
    State(s): State<ApiState>,
    headers: HeaderMap,
    Input(req): Input<PrivateEntriesRequest>,
) -> Result<Json<Value>> {
    let p = principal(
        &s,
        &headers,
        req.agent_id.as_deref(),
        req.home_id.as_deref(),
    )?;
    if req.clear {
        if req.entry_kind.is_some()
            || req.payload.is_some()
            || req.idempotency_key.is_some()
            || req.expires_at_ms.is_some()
            || req.ttl_ms.is_some()
            || req.parent_message_id.is_some()
            || req.sub_task_id.is_some()
        {
            return Err(Error::Invalid("invalid_request"));
        }
        let clear_req = ClearPrivateEntriesInput {
            home_id: req.home_id,
            agent_id: req.agent_id,
            thread_id: req.thread_id,
            ephemeral_session_id: req.ephemeral_session_id,
            entry_kinds: req.entry_kinds,
            parent_turn_id: req.parent_turn_id,
        };
        let res = s.store.clear_private_entries(p, clear_req).await?;
        return Ok(Json(res));
    }
    if req.entry_kinds.is_some() {
        return Err(Error::Invalid("invalid_request"));
    }
    let write_req = WritePrivateEntryInput {
        home_id: req.home_id,
        agent_id: req.agent_id,
        thread_id: req.thread_id,
        ephemeral_session_id: req.ephemeral_session_id,
        parent_turn_id: req.parent_turn_id.ok_or(Error::Invalid("invalid_turn_id"))?,
        parent_message_id: req.parent_message_id,
        sub_task_id: req.sub_task_id,
        entry_kind: req.entry_kind.ok_or(Error::Invalid("invalid_entry_kind"))?,
        payload: req.payload.ok_or(Error::Invalid("invalid_payload"))?,
        idempotency_key: req
            .idempotency_key
            .ok_or(Error::Invalid("invalid_idempotency_key"))?,
        expires_at_ms: req.expires_at_ms,
        ttl_ms: req.ttl_ms,
    };
    Ok(Json(s.store.write_private_entry(p, write_req).await?))
}

pub(super) async fn list_private_entries(
    State(s): State<ApiState>,
    headers: HeaderMap,
    QueryInput(req): QueryInput<ListPrivateEntriesInput>,
) -> Result<Json<Value>> {
    let p = principal(
        &s,
        &headers,
        req.agent_id.as_deref(),
        req.home_id.as_deref(),
    )?;
    Ok(Json(s.store.list_private_entries(p, req).await?))
}
