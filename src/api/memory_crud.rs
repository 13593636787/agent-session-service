use super::{is_voice_session_header, principal, ApiState, Input, QueryInput};
use crate::{
    error::{Error, Result},
    store::memory_crud::{
        DeletePrivateMemoryInput, DeletePublicMemoryInput, ListPrivateMemoriesInput,
        ListPublicMemoriesInput, UpsertPrivateMemoryInput, UpsertPublicMemoryInput,
    },
};
use axum::{extract::State, http::HeaderMap, Json};
use serde_json::{json, Value};

pub(super) async fn list_public(
    State(s): State<ApiState>,
    headers: HeaderMap,
    QueryInput(req): QueryInput<ListPublicMemoriesInput>,
) -> Result<Json<Value>> {
    let p = principal(&s, &headers, None, req.home_id.as_deref())?;
    Ok(Json(s.store.list_public_memories(p, req).await?))
}

pub(super) async fn upsert_public(
    State(s): State<ApiState>,
    headers: HeaderMap,
    Input(req): Input<UpsertPublicMemoryInput>,
) -> Result<Json<Value>> {
    if is_voice_session_header(&headers)? {
        return Err(Error::Forbidden);
    }
    let p = principal(
        &s,
        &headers,
        req.agent_id.as_deref(),
        req.home_id.as_deref(),
    )?;
    Ok(Json(
        s.store
            .upsert_public_memory(p, s.caller.public_writer, req)
            .await?,
    ))
}

pub(super) async fn delete_public(
    State(s): State<ApiState>,
    headers: HeaderMap,
    QueryInput(req): QueryInput<DeletePublicMemoryInput>,
) -> Result<Json<Value>> {
    if is_voice_session_header(&headers)? {
        return Err(Error::Forbidden);
    }
    let p = principal(&s, &headers, None, req.home_id.as_deref())?;
    if req.all {
        if req.memory_id.is_some() || req.category.is_some() || req.expected_revision.is_some() {
            return Err(Error::Invalid("invalid_query"));
        }
        if !s.caller.public_writer || !p.security_tier.allows_memory_writes() {
            return Err(Error::Forbidden);
        }
        let scope_mode = match req.scope_type.as_deref() {
            None | Some("all") => crate::store::SharedClearScope::All,
            Some("user") => crate::store::SharedClearScope::User,
            Some("home") => crate::store::SharedClearScope::Home,
            Some(_) => return Err(Error::Invalid("invalid_scope_type")),
        };
        s.store
            .clear_public_memory_scoped(p.to_scope("_".into()), scope_mode)
            .await?;
        return Ok(Json(json!({
            "deleted": true,
            "cleared": true,
            "scope_type": scope_mode.as_str()
        })));
    }
    let memory_id = req
        .memory_id
        .clone()
        .ok_or(Error::Invalid("invalid_memory_id"))?;
    Ok(Json(
        s.store
            .delete_public_memory(p, s.caller.public_writer, memory_id, req)
            .await?,
    ))
}

pub(super) async fn list_private(
    State(s): State<ApiState>,
    headers: HeaderMap,
    QueryInput(req): QueryInput<ListPrivateMemoriesInput>,
) -> Result<Json<Value>> {
    let p = principal(
        &s,
        &headers,
        req.agent_id.as_deref(),
        req.home_id.as_deref(),
    )?;
    Ok(Json(s.store.list_private_memories(p, req).await?))
}

pub(super) async fn upsert_private(
    State(s): State<ApiState>,
    headers: HeaderMap,
    Input(req): Input<UpsertPrivateMemoryInput>,
) -> Result<Json<Value>> {
    if is_voice_session_header(&headers)? {
        return Err(Error::Forbidden);
    }
    let p = principal(
        &s,
        &headers,
        req.agent_id.as_deref(),
        req.home_id.as_deref(),
    )?;
    Ok(Json(s.store.upsert_private_memory(p, req).await?))
}

pub(super) async fn delete_private(
    State(s): State<ApiState>,
    headers: HeaderMap,
    QueryInput(req): QueryInput<DeletePrivateMemoryInput>,
) -> Result<Json<Value>> {
    if is_voice_session_header(&headers)? {
        return Err(Error::Forbidden);
    }
    let p = principal(
        &s,
        &headers,
        req.agent_id.as_deref(),
        req.home_id.as_deref(),
    )?;
    if req.all {
        if req.id.is_some()
            || req.namespace.is_some()
            || req.memory_key.is_some()
            || req.expected_revision.is_some()
        {
            return Err(Error::Invalid("invalid_query"));
        }
        if !p.security_tier.allows_private_memories() {
            return Err(Error::Forbidden);
        }
        s.store.clear_memory(p.to_scope("_".into()), false).await?;
        return Ok(Json(json!({"deleted": true, "cleared": true})));
    }
    if let Some(id) = req.id.clone() {
        return Ok(Json(s.store.delete_private_memory_by_id(p, id, req).await?));
    }
    if let Some(key) = req.memory_key.clone() {
        let ns = req.namespace.clone().unwrap_or_else(|| "default".into());
        return Ok(Json(
            s.store.delete_private_memory_by_key(p, ns, key, req).await?,
        ));
    }
    Err(Error::Invalid("missing_private_memory_selector"))
}
