use super::{emit_api_trace, principal, ApiState, Input, QueryInput};
use crate::{
    error::{Error, Result},
    store::entries::{ClearPrivateEntriesInput, ListPrivateEntriesInput, WritePrivateEntryInput},
};
use axum::{extract::State, http::HeaderMap, Json};
use serde::Deserialize;
use serde_json::{json, Value};
use std::time::Instant;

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
    let started = Instant::now();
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
    let trace_tid = write_req
        .thread_id
        .clone()
        .or_else(|| {
            write_req
                .ephemeral_session_id
                .as_ref()
                .map(|e| format!("ephemeral:{e}"))
        })
        .unwrap_or_else(|| "_".into());
    let meta_in = json!({
        "threadId": write_req.thread_id,
        "ephemeral": write_req.ephemeral_session_id.is_some(),
        "entryKind": write_req.entry_kind,
        "securityTier": p.security_tier.as_str(),
    });
    let res = s.store.write_private_entry(p.clone(), write_req).await;
    let meta_out = match &res {
        Ok(v) => Ok(json!({
            "duplicate": v.get("duplicate"),
            "entrySeq": v.get("entry").and_then(|e| e.get("entrySeq")),
        })),
        Err(Error::Conflict(c)) => Err(Error::Conflict(c)),
        Err(Error::Invalid(c)) => Err(Error::Invalid(c)),
        Err(Error::Forbidden) => Err(Error::Forbidden),
        Err(Error::NotFound) => Err(Error::NotFound),
        Err(Error::Capacity) => Err(Error::Capacity),
        Err(_) => Err(Error::Storage),
    };
    emit_api_trace(
        &s,
        &p.to_scope(trace_tid),
        "api.private_entries.write",
        "entries",
        None,
        meta_in,
        &meta_out,
        started.elapsed().as_millis() as u64,
    );
    Ok(Json(res?))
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
    let res = s.store.list_private_entries(p, req).await?;
    Ok(Json(res))
}
