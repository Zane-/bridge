//! HTTP error adapter mapping [`bridge_core::BridgeError`] into structured JSON responses.

use axum::Json;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use bridge_core::BridgeError;
use serde_json::{Value, json};
use tracing::error;

/// Axum-compatible REST error wrapper around [`BridgeError`].
#[derive(Debug)]
pub struct ApiError(pub BridgeError);

impl From<BridgeError> for ApiError {
    fn from(err: BridgeError) -> Self {
        Self(err)
    }
}

/// Convenience result alias for REST route handlers.
pub type ApiResult<T> = Result<T, ApiError>;

impl ApiError {
    /// Creates an `InvalidInput` (`400 Bad Request`) API error.
    #[must_use]
    pub fn bad_request(msg: impl Into<String>) -> Self {
        Self(BridgeError::InvalidInput(msg.into()))
    }

    /// Creates a `NotFound` (`404 Not Found`) API error.
    #[must_use]
    pub fn not_found(msg: impl Into<String>) -> Self {
        Self(BridgeError::NotFound(msg.into()))
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, body) = error_status_and_body(&self.0);
        let mut resp = (status, Json(body)).into_response();
        if status == StatusCode::UNAUTHORIZED {
            resp.headers_mut().insert(
                header::WWW_AUTHENTICATE,
                HeaderValue::from_static("Bearer realm=\"bridge\""),
            );
        }
        resp
    }
}

fn error_status_and_body(err: &BridgeError) -> (StatusCode, Value) {
    match err {
        BridgeError::NotFound(msg) => (
            StatusCode::NOT_FOUND,
            json!({
                "error": msg,
                "code": "not_found",
            }),
        ),
        BridgeError::Conflict(msg) => (
            StatusCode::CONFLICT,
            json!({
                "error": msg,
                "code": "conflict",
            }),
        ),
        BridgeError::AlreadyClaimed {
            holder,
            expires_at,
            holder_scope,
        } => {
            let mut body = json!({
                "error": err.to_string(),
                "code": "already_claimed",
                "holder": holder,
                "expires_at": expires_at,
            });
            if let (Some(scope), Some(obj)) = (holder_scope, body.as_object_mut()) {
                obj.insert("holder_scope".to_string(), json!(scope));
            }
            (StatusCode::CONFLICT, body)
        }
        BridgeError::LockHeld {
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
        BridgeError::Unauthorized => (
            StatusCode::UNAUTHORIZED,
            json!({
                "error": "unauthorized",
                "code": "unauthorized",
            }),
        ),
        BridgeError::Forbidden => (
            StatusCode::FORBIDDEN,
            json!({
                "error": "forbidden",
                "code": "forbidden",
            }),
        ),
        BridgeError::InvalidInput(msg) => (
            StatusCode::BAD_REQUEST,
            json!({
                "error": msg,
                "code": "invalid_input",
            }),
        ),
        BridgeError::Storage(msg) => {
            error!(error = %msg, "storage error while handling HTTP request");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                json!({
                    "error": msg,
                    "code": "storage_error",
                }),
            )
        }
        BridgeError::Connector(msg) => (
            StatusCode::BAD_GATEWAY,
            json!({
                "error": msg,
                "code": "connector_error",
            }),
        ),
    }
}
