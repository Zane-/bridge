//! Shared Axum application state for `bridge-server`.

use std::sync::Arc;

use bridge_core::BridgeStore;
use bridge_mcp::{BridgeHooks, McpState};
use tokio::sync::watch;

use crate::auth::AuthConfig;
use crate::hooks::BridgeRuntimeStatus;
use crate::push::PushService;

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
    /// Direct APNs push notification service.
    pub push: Arc<PushService>,
    /// Public or local base URL used when generating client configuration snippets.
    pub hub_public_url: String,
    /// Graceful server shutdown signal used to close open SSE streams immediately on exit.
    pub shutdown_rx: watch::Receiver<bool>,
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
        let (_tx, shutdown_rx) = watch::channel(false);
        Self {
            store,
            hooks,
            auth,
            bridges,
            push: Arc::new(PushService::disabled()),
            hub_public_url: hub_public_url.into(),
            shutdown_rx,
        }
    }

    /// Attaches a configured [`PushService`] for direct APNs delivery.
    #[must_use]
    pub fn with_push(mut self, push: Arc<PushService>) -> Self {
        self.push = push;
        self
    }

    /// Attaches a live shutdown signal receiver so open SSE streams terminate on server exit.
    #[must_use]
    pub fn with_shutdown(mut self, shutdown_rx: watch::Receiver<bool>) -> Self {
        self.shutdown_rx = shutdown_rx;
        self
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
