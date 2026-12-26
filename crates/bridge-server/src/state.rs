//! Shared Axum application state for `bridge-server`.

use std::sync::Arc;

use bridge_core::BridgeStore;
use bridge_mcp::{BridgeHooks, McpState};

use crate::auth::AuthConfig;
use crate::hooks::BridgeRuntimeStatus;

/// Shared state cloned across all REST, SSE, and auth middleware handlers.
#[derive(Clone)]
pub struct AppState {
    /// Persistent store and live `HubEvent` broadcast bus.
    pub store: Arc<dyn BridgeStore>,
    /// External bridge hooks (GitHub PR sync & cross-review commenting).
    pub hooks: Arc<dyn BridgeHooks>,
    /// Bearer authentication mode (fail-closed by default).
    pub auth: AuthConfig,
    /// Runtime health status for GitHub and Discord bridges.
    pub bridges: BridgeRuntimeStatus,
    /// Public or local base URL used when generating client configuration snippets.
    pub hub_public_url: String,
}

impl AppState {
    /// Creates a new [`AppState`] ready to mount with [`crate::build_router`].
    #[must_use]
    pub fn new(
        store: Arc<dyn BridgeStore>,
        hooks: Arc<dyn BridgeHooks>,
        auth: AuthConfig,
        bridges: BridgeRuntimeStatus,
        hub_public_url: impl Into<String>,
    ) -> Self {
        Self {
            store,
            hooks,
            auth,
            bridges,
            hub_public_url: hub_public_url.into(),
        }
    }

    /// Builds the [`McpState`] sharing this server's `store` and `hooks`.
    #[must_use]
    pub fn mcp_state(&self) -> Arc<McpState> {
        Arc::new(McpState::with_hooks(
            Arc::clone(&self.store),
            Arc::clone(&self.hooks),
        ))
    }
}

impl std::fmt::Debug for AppState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppState")
            .field("auth", &self.auth)
            .field("hub_public_url", &self.hub_public_url)
            .finish_non_exhaustive()
    }
}
