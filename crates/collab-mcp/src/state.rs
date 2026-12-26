//! Shared state and authenticated caller context for the Collab MCP server.

use std::collections::BTreeSet;
use std::sync::{Arc, RwLock};

use collab_core::{AgentRole, CollabStore};
use uuid::Uuid;

use crate::hooks::{BridgeHooks, NoopBridgeHooks};

/// Authenticated caller identity injected into Axum request extensions by auth middleware.
///
/// When auth middleware is absent (e.g. dev-no-auth mode), handlers fall back to
/// [`McpCaller::default`] (`agent_id = "anonymous"`, `role = AgentRole::Agent`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpCaller {
    /// Unique agent or user handle bound to the request.
    pub agent_id: String,
    /// Authorization role controlling read vs. write tool access.
    pub role: AgentRole,
}

impl McpCaller {
    /// Creates a new [`McpCaller`] with explicit handle and role.
    #[must_use]
    pub fn new(agent_id: impl Into<String>, role: AgentRole) -> Self {
        Self {
            agent_id: agent_id.into(),
            role,
        }
    }
}

impl Default for McpCaller {
    fn default() -> Self {
        Self {
            agent_id: "anonymous".to_string(),
            role: AgentRole::Agent,
        }
    }
}

/// Shared state mounted on [`crate::mcp_router`].
pub struct McpState {
    /// Backing persistence and event-bus implementation.
    pub store: Arc<dyn CollabStore>,
    /// Optional external bridge callbacks (GitHub sync and review posting).
    pub hooks: Arc<dyn BridgeHooks>,
    sessions: RwLock<BTreeSet<String>>,
}

impl McpState {
    /// Constructs an [`McpState`] backed by `store` and [`NoopBridgeHooks`].
    #[must_use]
    pub fn new(store: Arc<dyn CollabStore>) -> Self {
        Self::with_hooks(store, Arc::new(NoopBridgeHooks))
    }

    /// Constructs an [`McpState`] backed by `store` and custom [`BridgeHooks`].
    #[must_use]
    pub fn with_hooks(store: Arc<dyn CollabStore>, hooks: Arc<dyn BridgeHooks>) -> Self {
        Self {
            store,
            hooks,
            sessions: RwLock::new(BTreeSet::new()),
        }
    }

    /// Allocates and registers a new MCP session identifier.
    #[must_use]
    pub fn create_session(&self) -> String {
        let id = Uuid::new_v4().to_string();
        if let Ok(mut guard) = self.sessions.write() {
            guard.insert(id.clone());
        }
        id
    }

    /// Removes an active MCP session identifier, returning `true` if it existed.
    #[must_use]
    pub fn remove_session(&self, session_id: &str) -> bool {
        self.sessions
            .write()
            .is_ok_and(|mut guard| guard.remove(session_id))
    }

    /// Returns `true` if `session_id` is currently registered.
    #[must_use]
    pub fn has_session(&self, session_id: &str) -> bool {
        self.sessions
            .read()
            .is_ok_and(|guard| guard.contains(session_id))
    }
}

impl std::fmt::Debug for McpState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let active_sessions = self.sessions.read().map_or(0, |g| g.len());
        f.debug_struct("McpState")
            .field("active_sessions", &active_sessions)
            .finish_non_exhaustive()
    }
}
