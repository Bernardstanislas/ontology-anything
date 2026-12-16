use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use thiserror::Error;

pub type Result<T> = std::result::Result<T, EngineError>;

#[derive(Debug, Error)]
pub enum EngineError {
    #[error("bad request: {0}")]
    BadRequest(String),

    #[error("invalid media: {0}")]
    InvalidMedia(String),

    #[error("invalid schema: {0}")]
    InvalidSchema(String),

    #[error("payload too large: {0}")]
    PayloadTooLarge(String),

    #[error("unprocessable entity: {0}")]
    UnprocessableEntity(String),

    /// The engine panicked on this input: an engine bug, answered as a 422 so the
    /// client can tell it from a server outage and move on to its next file.
    #[error("engine bug: {0}")]
    EnginePanic(String),

    #[error("too many requests: {0}")]
    TooManyRequests(String),

    #[error("not found: {0}")]
    NotFound(String),

    #[error("provider error: {0}")]
    Provider(String),

    #[error("validation failed after retries: {0}")]
    ValidationFailed(String),

    #[error("configuration error: {0}")]
    Config(String),

    #[error("internal error: {0}")]
    Internal(String),
}

impl EngineError {
    pub fn status_code(&self) -> StatusCode {
        match self {
            EngineError::BadRequest(_)
            | EngineError::InvalidMedia(_)
            | EngineError::InvalidSchema(_) => StatusCode::BAD_REQUEST,
            EngineError::PayloadTooLarge(_) => StatusCode::PAYLOAD_TOO_LARGE,
            EngineError::UnprocessableEntity(_)
            | EngineError::ValidationFailed(_)
            | EngineError::EnginePanic(_) => StatusCode::UNPROCESSABLE_ENTITY,
            EngineError::TooManyRequests(_) => StatusCode::TOO_MANY_REQUESTS,
            EngineError::NotFound(_) => StatusCode::NOT_FOUND,
            EngineError::Provider(_) => StatusCode::BAD_GATEWAY,
            EngineError::Config(_) | EngineError::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    pub fn error_code(&self) -> &'static str {
        match self {
            EngineError::BadRequest(_) => "BAD_REQUEST",
            EngineError::InvalidMedia(_) => "INVALID_MEDIA",
            EngineError::InvalidSchema(_) => "INVALID_SCHEMA",
            EngineError::PayloadTooLarge(_) => "PAYLOAD_TOO_LARGE",
            EngineError::UnprocessableEntity(_) => "UNPROCESSABLE_ENTITY",
            EngineError::EnginePanic(_) => "ENGINE_PANIC",
            EngineError::TooManyRequests(_) => "TOO_MANY_REQUESTS",
            EngineError::NotFound(_) => "NOT_FOUND",
            EngineError::Provider(_) => "PROVIDER_ERROR",
            EngineError::ValidationFailed(_) => "VALIDATION_FAILED",
            EngineError::Config(_) => "CONFIG_ERROR",
            EngineError::Internal(_) => "INTERNAL_ERROR",
        }
    }
}

#[derive(Debug, Serialize)]
struct ErrorBody {
    error: ErrorDetail,
}

#[derive(Debug, Serialize)]
struct ErrorDetail {
    code: &'static str,
    message: String,
}

impl IntoResponse for EngineError {
    fn into_response(self) -> Response {
        let status = self.status_code();
        let body = ErrorBody {
            error: ErrorDetail {
                code: self.error_code(),
                message: self.to_string(),
            },
        };
        (status, axum::Json(body)).into_response()
    }
}

impl From<EngineError> for tonic::Status {
    fn from(err: EngineError) -> Self {
        match err {
            EngineError::BadRequest(m)
            | EngineError::InvalidMedia(m)
            | EngineError::InvalidSchema(m) => tonic::Status::invalid_argument(m),
            EngineError::PayloadTooLarge(m) => tonic::Status::resource_exhausted(m),
            EngineError::UnprocessableEntity(m)
            | EngineError::ValidationFailed(m)
            | EngineError::EnginePanic(m) => tonic::Status::failed_precondition(m),
            EngineError::TooManyRequests(m) => tonic::Status::resource_exhausted(m),
            EngineError::NotFound(m) => tonic::Status::not_found(m),
            EngineError::Provider(m) => tonic::Status::unavailable(m),
            EngineError::Config(m) | EngineError::Internal(m) => tonic::Status::internal(m),
        }
    }
}
