use crate::{
    api::ApiState,
    error::{Error, Result},
    rsi::profile::HarnessProfile,
};
use axum::{
    body::Bytes,
    extract::State,
    routing::{get, post},
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ShadowRequest {
    #[serde(default)]
    clear: bool,
    #[serde(default)]
    profile: Option<HarnessProfile>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RollbackRequest {
    #[serde(default)]
    to_baseline: bool,
}

pub fn routes() -> Router<ApiState> {
    Router::new()
        .route("/v1/admin/rsi/status", get(status))
        .route("/v1/admin/rsi/profile", post(swap_profile))
        .route("/v1/admin/rsi/shadow", post(set_shadow))
        .route("/v1/admin/rsi/rollback", post(rollback))
}

async fn status(State(s): State<ApiState>) -> Result<Json<Value>> {
    if !s.caller.admin || !crate::rsi::is_enabled() {
        return Err(Error::Forbidden);
    }
    Ok(Json(crate::rsi::status_snapshot()))
}

async fn swap_profile(State(s): State<ApiState>, body: Bytes) -> Result<Json<Value>> {
    if !s.caller.admin || !crate::rsi::is_enabled() || !crate::rsi::allow_admin_hot_swap() {
        return Err(Error::Forbidden);
    }
    let text = std::str::from_utf8(&body).map_err(|_| Error::Invalid("invalid_rsi_profile"))?;
    let profile = HarnessProfile::parse_json(text)?;
    let (prev, active) =
        tokio::task::spawn_blocking(move || crate::rsi::swap_active_profile(profile))
            .await
            .map_err(|_| Error::Storage)??;
    Ok(Json(json!({
        "swapped": true,
        "previous_version": prev,
        "active_version": active,
    })))
}

async fn set_shadow(State(s): State<ApiState>, body: Bytes) -> Result<Json<Value>> {
    if !s.caller.admin || !crate::rsi::is_enabled() || !crate::rsi::allow_admin_hot_swap() {
        return Err(Error::Forbidden);
    }
    let req: ShadowRequest =
        serde_json::from_slice(&body).map_err(|_| Error::Invalid("invalid_rsi_shadow_request"))?;
    if req.clear || req.profile.is_none() {
        tokio::task::spawn_blocking(|| crate::rsi::set_shadow_profile(None))
            .await
            .map_err(|_| Error::Storage)??;
        return Ok(Json(json!({
            "shadow_enabled": false,
            "shadow_version": Value::Null,
        })));
    }
    let mut profile = req.profile.ok_or(Error::Invalid("invalid_rsi_profile"))?;
    profile.normalize_and_validate()?;
    let ver = profile.version.clone();
    tokio::task::spawn_blocking(move || crate::rsi::set_shadow_profile(Some(profile)))
        .await
        .map_err(|_| Error::Storage)??;
    Ok(Json(json!({
        "shadow_enabled": true,
        "shadow_version": ver,
    })))
}

async fn rollback(State(s): State<ApiState>, body: Bytes) -> Result<Json<Value>> {
    if !s.caller.admin || !crate::rsi::is_enabled() || !crate::rsi::allow_admin_hot_swap() {
        return Err(Error::Forbidden);
    }
    let req: RollbackRequest = if body.iter().all(u8::is_ascii_whitespace) {
        RollbackRequest::default()
    } else {
        serde_json::from_slice(&body).map_err(|_| Error::Invalid("invalid_rsi_rollback_request"))?
    };
    let to_baseline = req.to_baseline;
    let (prev, active) =
        tokio::task::spawn_blocking(move || crate::rsi::rollback_active_profile(to_baseline))
            .await
            .map_err(|_| Error::Storage)??;
    Ok(Json(json!({
        "rolled_back": true,
        "previous_version": prev,
        "active_version": active,
    })))
}
