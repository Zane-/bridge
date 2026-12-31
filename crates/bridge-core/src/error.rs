//! Error types for Bridge.

use thiserror::Error;

/// Unified error type across Bridge core, storage, MCP, connectors, and server layers.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum BridgeError {
    /// Requested entity was not found.
    #[error("not found: {0}")]
    NotFound(String),

    /// Work item is already claimed by another agent or session with an active lease.
    #[error("{}", already_claimed_message(holder, expires_at, holder_scope.as_deref()))]
    AlreadyClaimed {
        /// Agent ID currently holding the item lease.
        holder: String,
        /// RFC 3339 UTC timestamp when the current lease expires.
        expires_at: String,
        /// Claiming scope (e.g. `item:<id>`, `thread:<id>`) or safe label for the holding session.
        holder_scope: Option<String>,
    },

    /// Exclusive resource lock is currently held by another agent.
    #[error("resource lock held by {holder} until {expires_at}")]
    LockHeld {
        /// Agent ID currently holding the lock.
        holder: String,
        /// RFC 3339 UTC timestamp when the lock expires.
        expires_at: String,
        /// Optional human-readable reason for holding the lock.
        reason: Option<String>,
    },

    /// Request lacked valid authentication credentials.
    #[error("unauthorized")]
    Unauthorized,

    /// Authenticated principal lacks permission for this action.
    #[error("forbidden")]
    Forbidden,

    /// State transition conflicted with the current entity state (e.g. already decided or expired).
    #[error("conflict: {0}")]
    Conflict(String),

    /// Caller supplied invalid input or violated a domain invariant.
    #[error("invalid input: {0}")]
    InvalidInput(String),

    /// Underlying persistence failure.
    #[error("storage error: {0}")]
    Storage(String),

    /// External connector communication failure.
    #[error("connector error: {0}")]
    Connector(String),
}

/// Convenience result alias using [`BridgeError`].
pub type BridgeResult<T> = Result<T, BridgeError>;

fn already_claimed_message(holder: &str, expires_at: &str, holder_scope: Option<&str>) -> String {
    match holder_scope {
        Some(scope) if !scope.trim().is_empty() => {
            format!("item already claimed by {holder} (session {scope}) until {expires_at}")
        }
        _ => format!("item already claimed by {holder} until {expires_at}"),
    }
}
