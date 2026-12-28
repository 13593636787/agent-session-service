use super::{emit_api_trace, principal, ApiState, Input, QueryInput};
use crate::{
    error::{Error, Result},
    store::memory_crud::{
        DeletePrivateMemoryInput, DeletePublicMemoryInput, ListPrivateMemoriesInput,
        ListPublicMemoriesInput, UpsertPrivateMemoryInput, UpsertPublicMemoryInput,
    },
};
use axum::{extract::State, http::HeaderMap, Json};
use serde_json::{json, Value};
use std::time::Instant;

pub(super) async fn list_public(
    State(s): State<ApiState>,
    headers: HeaderMap,
    QueryInput(req): QueryInput<ListPublicMemoriesInput>,
) -> Result<Json<Value>> {
    let p = principal(&s, &headers, None, req.home_id.as_deref())?;
    let res = s.store.list_public_memories(p, req).await?;
    Ok(Json(res))
}

pub(super) async fn upsert_public(
    State(s): State<ApiState>,
    headers: HeaderMap,
    Input(req): Input<UpsertPublicMemoryInput>,
) -> Result<Json<Value>> {
    let started = Instant::now();
    let p = principal(
        &s,
        &headers,
        req.agent_id.as_deref(),
        req.home_id.as_deref(),
    )?;
    let meta_in = json!({
        "category": req.category,
        "memory_key": req.memory_key,
        "expected_revision": req.expected_revision,
        "security_tier": p.security_tier.as_str(),
    });
    let category_tag = req.category.clone();
    let res = s
        .store
        .upsert_public_memory(p.clone(), s.caller.public_writer, req)
        .await;
    if res.is_ok() {
        crate::rsi::signals::record_manual_memory_mutation(
            "public",
            "upsert",
            Some(&category_tag),
            false,
            p.security_tier.as_str(),
        );
    }
    let meta_out = match &res {
        Ok(v) => Ok(json!({
            "memory_id": v.get("memory").and_then(|m| m.get("memory_id")),
            "revision": v.get("memory").and_then(|m| m.get("revision")),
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
        &p.to_scope("public_memory".into()),
        "api.memory.public.upsert",
        "public_memory",
        None,
        meta_in,
        &meta_out,
        started.elapsed().as_millis() as u64,
    );
    Ok(Json(res?))
}

pub(super) async fn delete_public(
    State(s): State<ApiState>,
    headers: HeaderMap,
    QueryInput(req): QueryInput<DeletePublicMemoryInput>,
) -> Result<Json<Value>> {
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
        crate::rsi::signals::record_manual_memory_mutation(
            "public",
            "clear_all",
            None,
            false,
            p.security_tier.as_str(),
        );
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
    let res = s
        .store
        .delete_public_memory(p.clone(), s.caller.public_writer, memory_id, req)
        .await?;
    crate::rsi::signals::record_manual_memory_mutation(
        "public",
        "delete",
        None,
        false,
        p.security_tier.as_str(),
    );
    Ok(Json(res))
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
    let res = s.store.list_private_memories(p, req).await?;
    Ok(Json(res))
}

pub(super) async fn upsert_private(
    State(s): State<ApiState>,
    headers: HeaderMap,
    Input(req): Input<UpsertPrivateMemoryInput>,
) -> Result<Json<Value>> {
    let started = Instant::now();
    let p = principal(
        &s,
        &headers,
        req.agent_id.as_deref(),
        req.home_id.as_deref(),
    )?;
    let meta_in = json!({
        "id": req.id,
        "namespace": req.namespace,
        "memory_key": req.memory_key,
        "text_bytes": req.text.len(),
        "expected_revision": req.expected_revision,
        "security_tier": p.security_tier.as_str(),
    });
    let is_kv = req.memory_key.is_some();
    let res = s.store.upsert_private_memory(p.clone(), req).await;
    if res.is_ok() {
        crate::rsi::signals::record_manual_memory_mutation(
            "private",
            "upsert",
            None,
            is_kv,
            p.security_tier.as_str(),
        );
    }
    let meta_out = match &res {
        Ok(v) => Ok(json!({
            "id": v.get("memory").and_then(|m| m.get("id")),
            "row_revision": v.get("memory").and_then(|m| m.get("row_revision")),
        })),
        Err(Error::Conflict(c)) => Err(Error::Conflict(c)),
        Err(Error::Invalid(c)) => Err(Error::Invalid(c)),
        Err(Error::Forbidden) => Err(Error::Forbidden),
        Err(Error::Capacity) => Err(Error::Capacity),
        Err(_) => Err(Error::Storage),
    };
    emit_api_trace(
        &s,
        &p.to_scope("private_memory".into()),
        "api.memory.private.upsert",
        "private_memory",
        None,
        meta_in,
        &meta_out,
        started.elapsed().as_millis() as u64,
    );
    Ok(Json(res?))
}

pub(super) async fn delete_private(
    State(s): State<ApiState>,
    headers: HeaderMap,
    QueryInput(req): QueryInput<DeletePrivateMemoryInput>,
) -> Result<Json<Value>> {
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
        crate::rsi::signals::record_manual_memory_mutation(
            "private",
            "clear_all",
            None,
            false,
            p.security_tier.as_str(),
        );
        return Ok(Json(json!({"deleted": true, "cleared": true})));
    }
    if let Some(id) = req.id.clone() {
        let res = s.store.delete_private_memory_by_id(p.clone(), id, req).await?;
        crate::rsi::signals::record_manual_memory_mutation(
            "private",
            "delete",
            None,
            false,
            p.security_tier.as_str(),
        );
        return Ok(Json(res));
    }
    if let Some(key) = req.memory_key.clone() {
        let ns = req.namespace.clone().unwrap_or_else(|| "default".into());
        let res = s
            .store
            .delete_private_memory_by_key(p.clone(), ns, key, req)
            .await?;
        crate::rsi::signals::record_manual_memory_mutation(
            "private",
            "delete",
            None,
            true,
            p.security_tier.as_str(),
        );
        return Ok(Json(res));
    }
    Err(Error::Invalid("missing_private_memory_selector"))
}
