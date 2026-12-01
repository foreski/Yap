use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Serialize;

#[derive(Debug)]
pub enum ApiError {
    BadRequest(&'static str),
    Unauthorized,
    Forbidden,
    /// Forbidden, with an explanation worth showing to the caller.
    ForbiddenMsg(&'static str),
    NotFound,
    Conflict(&'static str),
    RateLimited,
    Internal(anyhow::Error),
}

#[derive(Serialize)]
struct Body {
    error: &'static str,
    message: String,
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, error, message) = match self {
            ApiError::BadRequest(m) => (StatusCode::BAD_REQUEST, "invalid", m.to_string()),
            ApiError::Unauthorized => (StatusCode::UNAUTHORIZED, "unauthorized", "Log in again.".into()),
            ApiError::Forbidden => (StatusCode::FORBIDDEN, "forbidden", "Not allowed.".into()),
            ApiError::ForbiddenMsg(m) => (StatusCode::FORBIDDEN, "forbidden", m.to_string()),
            ApiError::NotFound => (StatusCode::NOT_FOUND, "not_found", "Not found.".into()),
            ApiError::Conflict(m) => (StatusCode::CONFLICT, "conflict", m.to_string()),
            ApiError::RateLimited => (StatusCode::TOO_MANY_REQUESTS, "rate_limited", "Slow down a bit.".into()),
            ApiError::Internal(e) => {
                tracing::error!("internal error: {e:#}");
                (StatusCode::INTERNAL_SERVER_ERROR, "internal", "Something broke on our side.".into())
            }
        };
        (status, Json(Body { error, message })).into_response()
    }
}

impl From<sqlx::Error> for ApiError {
    fn from(e: sqlx::Error) -> Self {
        ApiError::Internal(e.into())
    }
}

impl From<anyhow::Error> for ApiError {
    fn from(e: anyhow::Error) -> Self {
        ApiError::Internal(e)
    }
}

pub type ApiResult<T> = Result<T, ApiError>;
