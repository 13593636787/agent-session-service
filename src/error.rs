use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde_json::json;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Invalid(&'static str),
    #[error("forbidden")]
    Forbidden,
    #[error("not_found")]
    NotFound,
    #[error("{0}")]
    Conflict(&'static str),
    #[error("capacity_exceeded")]
    Capacity,
    #[error("storage_unavailable")]
    Storage,
    #[error("model_unavailable")]
    Model,
    #[error("model_circuit_open")]
    CircuitOpen,
    #[error("deadline_exceeded")]
    Deadline,
    #[error("invalid_model_output")]
    ModelOutput,
    #[error("dependency_unavailable")]
    DependencyUnavailable,
}
pub type Result<T> = std::result::Result<T, Error>;
impl From<rusqlite::Error> for Error {
    fn from(_: rusqlite::Error) -> Self {
        Self::Storage
    }
}
impl From<serde_json::Error> for Error {
    fn from(_: serde_json::Error) -> Self {
        Self::ModelOutput
    }
}
impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let status = match self {
            Self::Invalid(_) => StatusCode::BAD_REQUEST,
            Self::Forbidden => StatusCode::FORBIDDEN,
            Self::NotFound => StatusCode::NOT_FOUND,
            Self::Conflict(_) => StatusCode::CONFLICT,
            Self::Capacity => StatusCode::TOO_MANY_REQUESTS,
            Self::Deadline => StatusCode::GATEWAY_TIMEOUT,
            Self::Model | Self::ModelOutput => StatusCode::BAD_GATEWAY,
            Self::Storage | Self::DependencyUnavailable | Self::CircuitOpen => {
                StatusCode::SERVICE_UNAVAILABLE
            }
        };
        (status, Json(json!({"error":{"code":self.to_string()}}))).into_response()
    }
}
