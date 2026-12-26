//! HTTP error adapter mapping [`collab_core::CollabError`] into structured JSON responses.

use axum::Json;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use collab_core::CollabError;
use serde_json::{Value, json};
use tracing::error;

/// Axum-compatible REST error wrapper around [`CollabError`].
#[derive(Debug)]
pub struct ApiError(pub CollabError);

impl From<CollabError> for ApiError {
    fn from(err: CollabError) -> Self {
        Self(err)
    }
}

/// Convenience result alias for REST route handlers.
pub type ApiResult<T> = Result<T, ApiError>;

impl ApiError {
    /// Creates an `InvalidInput` (`400 Bad Request`) API error.
    #[must_use]
    pub fn bad_request(msg: impl Into<String>) -> Self {
        Self(CollabError::InvalidInput(msg.into()))
    }

    /// Creates a `NotFound` (`404 Not Found`) API error.
    #[must_use]
    pub fn not_found(msg: impl Into<String>) -> Self {
        Self(CollabError::NotFound(msg.into()))
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, body) = error_status_and_body(&self.0);
        let mut resp = (status, Json(body)).into_response();
        if status == StatusCode::UNAUTHORIZED {
            resp.headers_mut().insert(
                header::WWW_AUTHENTICATE,
                HeaderValue::from_static("Bearer realm=\"collab\""),
            );
        }
        resp
    }
}

fn error_status_and_body(err: &CollabError) -> (StatusCode, Value) {
    match err {
        CollabError::NotFound(msg) => (
            StatusCode::NOT_FOUND,
            json!({
                "error": msg,
                "code": "not_found",
            }),
        ),
        CollabError::AlreadyClaimed { holder, expires_at } => (
            StatusCode::CONFLICT,
            json!({
                "error": err.to_string(),
                "code": "already_claimed",
                "holder": holder,
                "expires_at": expires_at,
            }),
        ),
        CollabError::LockHeld {
            holder,
            expires_at,
            reason,
        } => (
            StatusCode::CONFLICT,
            json!({
                "error": err.to_string(),
                "code": "lock_held",
                "holder": holder,
                "expires_at": expires_at,
                "reason": reason,
            }),
        ),
        CollabError::Unauthorized => (
            StatusCode::UNAUTHORIZED,
            json!({
                "error": "unauthorized",
                "code": "unauthorized",
            }),
        ),
        CollabError::Forbidden => (
            StatusCode::FORBIDDEN,
            json!({
                "error": "forbidden",
                "code": "forbidden",
            }),
        ),
        CollabError::InvalidInput(msg) => (
            StatusCode::BAD_REQUEST,
            json!({
                "error": msg,
                "code": "invalid_input",
            }),
        ),
        CollabError::Storage(msg) => {
            error!(error = %msg, "storage error while handling HTTP request");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                json!({
                    "error": msg,
                    "code": "storage_error",
                }),
            )
        }
        CollabError::Bridge(msg) => (
            StatusCode::BAD_GATEWAY,
            json!({
                "error": msg,
                "code": "bridge_error",
            }),
        ),
    }
}
