//! Shared state and authenticated caller context for the Bridge MCP server.

use std::collections::BTreeSet;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use bridge_core::{
    ActingSession, AgentRole, BridgeResult, BridgeStore, MemberRole, Message, MessageSource,
    PermissionProfile, PostMessage,
};
use uuid::Uuid;

use crate::hooks::{BridgeHooks, FlowRuntimeHooks, NoopBridgeHooks, NoopFlowRuntimeHooks};
use crate::member::MemberScope;
use crate::reach::ProjectReach;
use crate::throttle::MemoryThrottler;
use crate::tools::WAIT_PRESENCE_HEARTBEAT_INTERVAL;

/// The one call and project a call session's credential opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallScope {
    /// The voice call being served.
    pub call_id: String,
    /// The call's project, the only one the session may reach.
    pub project_slug: String,
    /// Whether [`bridge_core::Call::agent_may_act`] held when this request arrived.
    pub may_act: bool,
}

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
    /// `true` when the request comes from a session that the dispatcher started.
    pub dispatched: bool,
    /// Server-side permission profile enforced when `dispatched == true`.
    /// Missing or unrecognized headers fail closed to [`PermissionProfile::ReadReviewReply`].
    pub dispatched_profile: Option<PermissionProfile>,
    /// The run a dispatched session says it is serving. The Hub only honors the caller's own.
    pub dispatched_run_id: Option<String>,
    /// Server-issued `Mcp-Session-Id` verified open by the MCP transport, if present.
    pub mcp_session_id: Option<String>,
    /// Admin-bound model from the caller's API token, if any. When set, the hub records this
    /// model for the caller's own reviews, items, and presence instead of self-reported values.
    pub model: Option<String>,
    /// Set when the token belongs to a member rather than the hub owner; limits the caller to
    /// what the member access rules open.
    pub member: Option<Arc<MemberScope>>,
    /// Set for a dispatched session serving a turn the hub owner didn't start: the only projects
    /// it may reach.
    pub held_to: Option<Arc<BTreeSet<String>>>,
    /// Set for an agent's session in a voice call, which is held to the call's project.
    pub call: Option<Arc<CallScope>>,
}

impl McpCaller {
    /// Creates a new [`McpCaller`] with explicit handle and role.
    #[must_use]
    pub fn new(agent_id: impl Into<String>, role: AgentRole) -> Self {
        Self {
            agent_id: agent_id.into(),
            role,
            dispatched: false,
            dispatched_profile: None,
            dispatched_run_id: None,
            mcp_session_id: None,
            model: None,
            member: None,
            held_to: None,
            call: None,
        }
    }

    /// An agent's session in a voice call: held to the call's project, and read-only with the tools
    /// in [`crate::tools::CALL_SESSION_TOOLS`]. While `scope.may_act` it may also use
    /// [`crate::tools::CALL_ACTION_TOOLS`]. Nothing the request says widens it.
    #[must_use]
    pub fn call_session(agent_id: impl Into<String>, scope: CallScope) -> Self {
        let role = if scope.may_act {
            AgentRole::Agent
        } else {
            AgentRole::ReadOnly
        };
        Self {
            dispatched: true,
            dispatched_profile: Some(PermissionProfile::ReadReviewReply),
            call: Some(Arc::new(scope)),
            ..Self::new(agent_id, role)
        }
    }

    /// Limits this caller to what `member` may use.
    #[must_use]
    pub fn with_member(mut self, member: MemberScope) -> Self {
        self.member = Some(Arc::new(member));
        self
    }

    /// The session behind this call, for the hub to work out whom it is acting for.
    #[must_use]
    pub fn session(&self) -> ActingSession {
        ActingSession {
            agent_id: self.agent_id.clone(),
            dispatched: self.dispatched,
            run_id: self.dispatched_run_id.clone(),
            in_call: self.call.is_some(),
        }
    }

    /// The projects this caller's lists and streams may draw from, asking for at least `needed`
    /// of a member.
    #[must_use]
    pub fn reach(&self, needed: MemberRole) -> ProjectReach {
        let reach = self
            .member
            .as_ref()
            .map_or(ProjectReach::All, |member| member.reach(needed));
        match &self.held_to {
            Some(projects) => reach.held_to(projects),
            None => reach,
        }
    }

    /// Whether this caller may see private daily report activity (agent runs and goal turns) for
    /// `project_slug`. Only `MemberRole::Contributor` and higher (or the hub owner) may see it.
    #[must_use]
    pub fn can_see_private_activity(&self, project_slug: &str) -> bool {
        self.reach(MemberRole::Contributor).includes(project_slug)
    }

    /// The transport to record on a message this caller causes.
    #[must_use]
    pub const fn message_source(&self) -> MessageSource {
        if self.dispatched {
            MessageSource::Dispatched
        } else {
            MessageSource::Mcp
        }
    }

    /// Binds an admin-assigned token model to this caller (blank values are ignored).
    #[must_use]
    pub fn with_model(mut self, model: Option<String>) -> Self {
        self.model = model
            .map(|m| m.trim().to_string())
            .filter(|m| !m.is_empty());
        self
    }

    /// Returns the model to record for `actor_id`: the caller's token-bound model when the
    /// caller is acting as itself, otherwise the self-reported `supplied` value.
    #[must_use]
    pub fn effective_model(&self, actor_id: &str, supplied: Option<String>) -> Option<String> {
        match &self.model {
            Some(bound) if actor_id.trim().eq_ignore_ascii_case(self.agent_id.trim()) => {
                Some(bound.clone())
            }
            _ => supplied,
        }
    }
}

impl Default for McpCaller {
    fn default() -> Self {
        Self {
            agent_id: "anonymous".to_string(),
            role: AgentRole::Agent,
            dispatched: false,
            dispatched_profile: None,
            dispatched_run_id: None,
            mcp_session_id: None,
            model: None,
            member: None,
            held_to: None,
            call: None,
        }
    }
}

/// Shared state mounted on [`crate::mcp_router`].
pub struct McpState {
    /// Backing persistence and event-bus implementation.
    pub store: Arc<dyn BridgeStore>,
    /// Optional external bridge callbacks (GitHub sync and review posting).
    pub hooks: Arc<dyn BridgeHooks>,
    flow_hooks: Arc<dyn FlowRuntimeHooks>,
    throttler: Arc<MemoryThrottler>,
    wait_presence_heartbeat_interval: Duration,
    sessions: RwLock<BTreeSet<String>>,
}

impl McpState {
    /// Constructs an [`McpState`] backed by `store` and [`NoopBridgeHooks`].
    #[must_use]
    pub fn new(store: Arc<dyn BridgeStore>) -> Self {
        Self::with_hooks(store, Arc::new(NoopBridgeHooks))
    }

    /// Constructs an [`McpState`] backed by `store` and custom [`BridgeHooks`].
    #[must_use]
    pub fn with_hooks(store: Arc<dyn BridgeStore>, hooks: Arc<dyn BridgeHooks>) -> Self {
        Self {
            store,
            hooks,
            flow_hooks: Arc::new(NoopFlowRuntimeHooks),
            throttler: Arc::new(MemoryThrottler::disabled()),
            wait_presence_heartbeat_interval: WAIT_PRESENCE_HEARTBEAT_INTERVAL,
            sessions: RwLock::new(BTreeSet::new()),
        }
    }

    /// Attaches a [`FlowRuntimeHooks`] implementation backed by the Hub's Flow execution engine.
    #[must_use]
    pub fn with_flow_hooks(mut self, flow_hooks: Arc<dyn FlowRuntimeHooks>) -> Self {
        self.flow_hooks = flow_hooks;
        self
    }

    /// Returns the attached [`FlowRuntimeHooks`] implementation.
    #[must_use]
    pub fn flow_hooks(&self) -> &dyn FlowRuntimeHooks {
        self.flow_hooks.as_ref()
    }

    /// Attaches a host memory-pressure [`MemoryThrottler`] for MCP `tools/call` admission control.
    #[must_use]
    pub fn with_throttler(mut self, throttler: Arc<MemoryThrottler>) -> Self {
        self.throttler = throttler;
        self
    }

    /// Returns the active [`MemoryThrottler`].
    #[must_use]
    pub fn throttler(&self) -> &MemoryThrottler {
        &self.throttler
    }

    /// Posts a message caused by `caller`, naming the run its session is serving, if any.
    pub(crate) async fn post_as(
        &self,
        caller: &McpCaller,
        input: PostMessage,
    ) -> BridgeResult<Message> {
        if caller.call.is_some() {
            return self.store.post_call_message(input, true).await;
        }
        match &caller.dispatched_run_id {
            Some(run_id) => self.store.post_session_message(input, run_id).await,
            None => self.store.post_message(input).await,
        }
    }

    /// [`McpState::post_as`] for a message that mentions nobody.
    pub(crate) async fn post_quietly_as(
        &self,
        caller: &McpCaller,
        input: PostMessage,
    ) -> BridgeResult<Message> {
        if caller.call.is_some() {
            return self.store.post_call_message(input, false).await;
        }
        self.store
            .post_quiet_message(input, caller.dispatched_run_id.as_deref())
            .await
    }

    /// Overrides the periodic presence heartbeat interval used while `bridge_wait` is parked.
    ///
    /// Durations are clamped to `1ms..=24h` so timer creation and deadline arithmetic never panic.
    #[must_use]
    pub fn with_wait_presence_heartbeat_interval(mut self, interval: Duration) -> Self {
        self.wait_presence_heartbeat_interval =
            interval.clamp(Duration::from_millis(1), Duration::from_hours(24));
        self
    }

    /// Returns the periodic presence heartbeat interval used while `bridge_wait` is parked.
    #[must_use]
    pub const fn wait_presence_heartbeat_interval(&self) -> Duration {
        self.wait_presence_heartbeat_interval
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
