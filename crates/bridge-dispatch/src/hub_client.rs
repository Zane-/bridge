//! Authenticated HTTP + SSE client used by the dispatcher to communicate with Bridge Hub.

use std::collections::BTreeSet;
use std::time::Duration;

use anyhow::{Context, Result};
use bridge_core::{
    ActiveWaiter, AgentDispatchSettings, ApprovalKind, ApprovalOptionInput, ApprovalRequest, Call,
    CallAgentState, CallLine, CallProposal, ClaimDispatch, ClaimDispatchOutcome,
    CompleteDispatchRun, DISPATCHED_PROFILE_HEADER, DISPATCHED_RUN_HEADER,
    DISPATCHED_SESSION_HEADER, DispatchControl, DispatchRun, DispatchRunState, ForumThread,
    HubEvent, MemoryRecallResponse, Message, MessageSource, ModelSelection, NotStartedReason,
    PermissionProfile, PostTurnContext, PostTurnHookResponse, PreTurnContext, PreTurnHookResponse,
    Project, ProjectDispatchSettings, ProjectSkill, ProjectSkillsResponse, ProposalKind,
    RunEventInput, SessionLifecycleEvent, SessionRoute, SessionState, SkillMode, SubagentTask,
    TypingIndicator, UpdateDispatchRunWorkspace,
};
use jiff::Timestamp;
use reqwest::header::HeaderValue;
use reqwest::{Client, RequestBuilder, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tracing::{debug, warn};

/// What an agent's runner takes to start its session in a call.
#[derive(Deserialize)]
pub struct CallCredential {
    /// The call credential the session opens `/mcp` with.
    pub token: String,
    /// What the agent is told about the project as it joins.
    #[serde(default)]
    pub briefing: String,
    /// The model the hub owner picked for this agent's calls.
    #[serde(default)]
    pub model: Option<ModelSelection>,
}

impl std::fmt::Debug for CallCredential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CallCredential")
            .field("model", &self.model)
            .finish_non_exhaustive()
    }
}

/// Authenticated HTTP client targeting one Bridge Hub instance.
#[derive(Debug, Clone)]
pub struct HubClient {
    base_url: String,
    token: String,
    http: Client,
}

#[derive(Debug, Deserialize)]
struct ThreadDetailResponse {
    thread: ForumThread,
}

#[derive(Debug, Deserialize)]
struct SubagentDetailResponse {
    subagent: SubagentTask,
}

#[derive(Debug, Deserialize)]
struct CompleteRunResponse {
    run: DispatchRun,
    route: SessionRoute,
}

#[derive(Debug, Deserialize)]
struct DailyCountResponse {
    count: u64,
}

#[derive(Debug, Deserialize)]
struct RetireStaleResponse {
    retired: usize,
}

#[derive(Debug, Deserialize)]
struct DispatchStatusResponse {
    control: DispatchControl,
    waiters: Vec<ActiveWaiter>,
    routes: Vec<SessionRoute>,
    #[serde(default)]
    agent_settings: Vec<AgentDispatchSettings>,
    #[serde(default)]
    project_settings: Vec<ProjectDispatchSettings>,
    #[serde(default)]
    teammates: BTreeSet<String>,
}

/// Snapshot returned by `GET /api/dispatch/status`.
#[derive(Debug, Clone)]
pub struct DispatchSnapshot {
    /// Global pause/resume state.
    pub control: DispatchControl,
    /// Active interactive `bridge_wait` listeners (including grace windows).
    pub waiters: Vec<ActiveWaiter>,
    /// Persisted routed sessions.
    pub routes: Vec<SessionRoute>,
    /// Live runtime-tunable per-agent overrides stored on the Hub.
    pub agent_settings: Vec<AgentDispatchSettings>,
    /// Live runtime-tunable per-project overrides stored on the Hub (narrow `dispatch.toml`).
    pub project_settings: Vec<ProjectDispatchSettings>,
    /// Lowercased sign-in handles of the members whose web messages are a person's to this
    /// dispatcher: all of them for the hub owner's, those given a work grant for a member's.
    pub teammates: BTreeSet<String>,
}

/// Request payload sent to `POST /api/projects/{slug}/memories/recall`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecallProjectMemoriesRequest {
    /// Query text derived from the turn's triggering message(s), title, and recent context.
    pub query: String,
    /// Target agent handle used for `MemoryScope::agents` filtering and telemetry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    /// Turn skill mode (`build`, `review`, `plan`, `health_check`) for `MemoryScope::modes` filtering.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<SkillMode>,
    /// Repo-relative file paths touched or referenced by this turn for trigger-glob boosting.
    #[serde(default)]
    pub touched_paths: Vec<String>,
    /// Last `pinned_revision` already injected into a resumed session (`None` on fresh sessions).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub known_pinned_revision: Option<String>,
    /// Ambient memory IDs recently injected into the same resumed session (empty on fresh sessions).
    #[serde(default)]
    pub recently_injected_ids: Vec<String>,
    /// Claimed dispatch run ID used to link `memory_recall_log` telemetry rows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    /// When `true` and `run_id` is set, the Hub persists injected memories in `memory_recall_log`.
    #[serde(default)]
    pub record_telemetry: bool,
}

/// Default timeout for best-effort project memory recall requests so slow hubs never stall turns.
const MEMORY_RECALL_TIMEOUT: Duration = Duration::from_secs(5);
/// Default timeout for M2 pre-turn context hook execution so slow hubs never stall turns.
const CONTEXT_PRE_TURN_TIMEOUT: Duration = Duration::from_secs(5);
/// Short timeout for best-effort async-accept post-turn context hook notifications.
///
/// Awaited before `report_completion` so the Hub validates `trusted_origin` while the run is
/// still active (`Claimed | Running`), while bounding worst-case turn-completion overhead.
const CONTEXT_POST_TURN_TIMEOUT: Duration = Duration::from_millis(1_500);
/// Short timeout for best-effort session lifecycle notifications.
const SESSION_LIFECYCLE_EVENT_TIMEOUT: Duration = Duration::from_secs(2);

/// Dispatched-session metadata attached as `X-Bridge-Dispatched*` HTTP headers when the
/// dispatcher posts turn-scoped context requests on behalf of an active dispatch run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DispatchedHeaders<'a> {
    /// Active [`PermissionProfile`] enforced for the dispatched turn.
    pub profile: PermissionProfile,
    /// Active dispatch run ID whose server-side origin governs `trusted_origin`.
    pub run_id: &'a str,
}

/// Structured outcome of `POST /api/projects/{slug}/context/pre-turn` distinguishing a `404 Not
/// Found` (pre-M2 Hub eligible for legacy `/memories/recall` fallback) from transient failures.
#[derive(Debug, Clone, PartialEq)]
pub enum PreTurnContextOutcome {
    /// M2 Hub returned a valid [`PreTurnHookResponse`].
    Resolved(PreTurnHookResponse),
    /// Hub returned `404 Not Found` (older Hub predating M2 context hooks or unknown project).
    NotFound,
    /// Invalid slug, timeout, transport error, non-2xx status other than `404`, or malformed JSON.
    FailedOpen,
}

#[derive(Debug, Deserialize)]
struct SessionLifecycleEventResponse {
    #[serde(default = "default_true")]
    accepted: bool,
    #[serde(default)]
    dispatched_hooks: usize,
}

const fn default_true() -> bool {
    true
}

fn is_valid_project_path_slug(slug: &str) -> bool {
    !slug.is_empty()
        && slug != "."
        && slug != ".."
        && !slug.contains("..")
        && !slug
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, '/' | '?' | '#'))
}

impl HubClient {
    /// Constructs a new `HubClient` for `base_url` and `token`.
    ///
    /// # Errors
    /// Returns an error if the HTTP client fails to initialize.
    pub fn new(base_url: impl Into<String>, token: impl Into<String>) -> Result<Self> {
        let http = Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .build()
            .context("build reqwest client for bridge-dispatch")?;
        Ok(Self {
            base_url: base_url.into().trim().trim_end_matches('/').to_string(),
            token: token.into().trim().to_string(),
            http,
        })
    }

    /// Returns a clone of this client authenticated with a different bearer token (e.g. per-agent).
    #[must_use]
    pub fn with_token(&self, token: impl Into<String>) -> Self {
        Self {
            base_url: self.base_url.clone(),
            token: token.into().trim().to_string(),
            http: self.http.clone(),
        }
    }

    /// Normalized Hub base URL.
    #[must_use]
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// The handles of the member this client's token belongs to (their own and their agents'),
    /// lowercased, or `None` for the hub owner's tokens.
    ///
    /// # Errors
    /// Returns an error on HTTP failure or non-2xx status other than `404`.
    pub async fn member_handles(&self) -> Result<Option<BTreeSet<String>>> {
        #[derive(Deserialize)]
        struct Token {
            agent_id: String,
        }
        #[derive(Deserialize)]
        struct Member {
            tokens: Vec<Token>,
        }
        #[derive(Deserialize)]
        struct Me {
            member: Option<Member>,
        }
        let resp = self
            .http
            .get(format!("{}/api/me", self.base_url))
            .bearer_auth(&self.token)
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .context("GET /api/me")?;
        // A hub from before members has no such route, and no member tokens either.
        if resp.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let me: Me = ensure_ok(resp, "GET /api/me")
            .await?
            .json()
            .await
            .context("decode /api/me")?;
        Ok(me.member.map(|member| {
            member
                .tokens
                .into_iter()
                .map(|t| t.agent_id.to_ascii_lowercase())
                .collect()
        }))
    }

    /// Lists all configured Bridge projects.
    ///
    /// # Errors
    /// Returns an error on HTTP failure or non-2xx status.
    pub async fn list_projects(&self) -> Result<Vec<Project>> {
        let resp = self
            .http
            .get(format!("{}/api/projects", self.base_url))
            .bearer_auth(&self.token)
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .context("GET /api/projects")?;
        ensure_ok(resp, "GET /api/projects")
            .await?
            .json()
            .await
            .context("decode /api/projects")
    }

    /// Fetches one cross-model [`SubagentTask`] by ID (`GET /api/subagents/{id}`).
    ///
    /// Returns `Ok(None)` when `subagent_id` is empty/malformed or the Hub responds `404 Not Found`.
    ///
    /// # Errors
    /// Returns an error on HTTP failure or non-2xx status other than `404`.
    pub async fn get_subagent(&self, subagent_id: &str) -> Result<Option<SubagentTask>> {
        let trimmed = subagent_id.trim();
        if trimmed.is_empty()
            || trimmed
                .chars()
                .any(|c| c.is_whitespace() || matches!(c, '/' | '?' | '#'))
        {
            return Ok(None);
        }
        let resp = self
            .http
            .get(format!("{}/api/subagents/{trimmed}", self.base_url))
            .bearer_auth(&self.token)
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .context("GET /api/subagents/{id}")?;
        if resp.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let parsed: SubagentDetailResponse = ensure_ok(resp, "GET /api/subagents/{id}")
            .await?
            .json()
            .await
            .context("decode GET /api/subagents/{id}")?;
        Ok(Some(parsed.subagent))
    }

    /// Acknowledges one or more message sequence numbers on behalf of `reader_id`
    /// (`POST /api/messages/ack`).
    ///
    /// # Errors
    /// Returns an error on HTTP failure or non-2xx status.
    pub async fn ack_messages(&self, reader_id: &str, seqs: &[i64]) -> Result<()> {
        if seqs.is_empty() {
            return Ok(());
        }
        let resp = self
            .http
            .post(format!("{}/api/messages/ack", self.base_url))
            .bearer_auth(&self.token)
            .json(&json!({
                "reader_id": reader_id,
                "seqs": seqs,
            }))
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .context("POST /api/messages/ack")?;
        ensure_ok(resp, "POST /api/messages/ack").await?;
        Ok(())
    }

    /// Fetches a forum thread's metadata and opening post body (`GET /api/threads/{id}`).
    ///
    /// # Errors
    /// Returns an error on HTTP failure or non-2xx status.
    pub async fn get_thread(&self, thread_id: &str) -> Result<ForumThread> {
        let resp = self
            .http
            .get(format!(
                "{}/api/threads/{}",
                self.base_url,
                thread_id.trim()
            ))
            .bearer_auth(&self.token)
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .context("GET /api/threads/{id}")?;
        let detail: ThreadDetailResponse = ensure_ok(resp, "GET /api/threads/{id}")
            .await?
            .json()
            .await
            .context("decode /api/threads/{id}")?;
        Ok(detail.thread)
    }

    /// Lists every forum thread this token can see.
    ///
    /// # Errors
    /// Returns an error on HTTP failure or non-2xx status.
    pub async fn list_threads(&self) -> Result<Vec<ForumThread>> {
        let resp = self
            .http
            .get(format!("{}/api/threads", self.base_url))
            .bearer_auth(&self.token)
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .context("GET /api/threads")?;
        ensure_ok(resp, "GET /api/threads")
            .await?
            .json()
            .await
            .context("decode /api/threads")
    }

    /// Reads messages matching optional project, channel, `since` seq, and limit.
    ///
    /// # Errors
    /// Returns an error on HTTP failure or non-2xx status.
    pub async fn read_messages(
        &self,
        project: Option<&str>,
        channel: Option<&str>,
        since_seq: Option<i64>,
        limit: usize,
    ) -> Result<Vec<Message>> {
        let mut params: Vec<(&str, String)> = vec![("limit", limit.to_string())];
        if let Some(p) = project {
            params.push(("project", p.to_string()));
        }
        if let Some(c) = channel {
            params.push(("channel", c.to_string()));
        }
        if let Some(seq) = since_seq {
            params.push(("since_seq", seq.to_string()));
        }
        let resp = self
            .http
            .get(format!("{}/api/messages", self.base_url))
            .bearer_auth(&self.token)
            .query(&params)
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .context("GET /api/messages")?;
        ensure_ok(resp, "GET /api/messages")
            .await?
            .json()
            .await
            .context("decode /api/messages")
    }

    /// Fetches trusted skills (admin DB + default-branch `.bridge/skills/`) for `project_slug`.
    ///
    /// Returns an empty list on `404` so newer dispatchers stay compatible with older hubs.
    ///
    /// # Errors
    /// Returns an error on HTTP failure or unexpected non-2xx status.
    pub async fn list_project_skills(&self, project_slug: &str) -> Result<Vec<ProjectSkill>> {
        let resp = self
            .http
            .get(format!(
                "{}/api/projects/{}/skills",
                self.base_url, project_slug
            ))
            .bearer_auth(&self.token)
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .context("GET /api/projects/{slug}/skills")?;
        if resp.status() == StatusCode::NOT_FOUND {
            return Ok(Vec::new());
        }
        let parsed: ProjectSkillsResponse = ensure_ok(resp, "GET /api/projects/{slug}/skills")
            .await?
            .json()
            .await
            .context("decode /api/projects/{slug}/skills")?;
        Ok(parsed.skills)
    }

    /// Recalls scoped project memories (`[PINNED MEMORIES]`, `[RECALLED MEMORIES]`, and
    /// `[MEMORY INDEX]`) for one turn via `POST /api/projects/{slug}/memories/recall`.
    ///
    /// Always fails open: returns `Ok(None)` (with a `tracing::warn!`) on `404 Not Found` (older
    /// hubs), timeouts, transient network errors, non-2xx statuses, or malformed payloads so agent
    /// turns never fail due to memory recall unavailability.
    ///
    /// # Errors
    /// Currently infallible (always degrades to `Ok(None)` on recall failure).
    pub async fn recall_project_memories(
        &self,
        project_slug: &str,
        request: &RecallProjectMemoriesRequest,
    ) -> Result<Option<MemoryRecallResponse>> {
        self.recall_project_memories_with_timeout(project_slug, request, MEMORY_RECALL_TIMEOUT)
            .await
    }

    pub(crate) async fn recall_project_memories_with_timeout(
        &self,
        project_slug: &str,
        request: &RecallProjectMemoriesRequest,
        timeout: Duration,
    ) -> Result<Option<MemoryRecallResponse>> {
        let slug = project_slug.trim();
        if !is_valid_project_path_slug(slug) {
            warn!(
                project = %project_slug,
                "skipping project memory recall for invalid project slug"
            );
            return Ok(None);
        }

        let resp = match self
            .http
            .post(format!(
                "{}/api/projects/{slug}/memories/recall",
                self.base_url
            ))
            .bearer_auth(&self.token)
            .json(request)
            .timeout(timeout)
            .send()
            .await
        {
            Ok(resp) => resp,
            Err(err) => {
                warn!(
                    project = %slug,
                    error = %err,
                    "project memory recall request failed; continuing without project memories"
                );
                return Ok(None);
            }
        };

        let status = resp.status();
        if status == StatusCode::NOT_FOUND {
            warn!(
                project = %slug,
                "project memory recall returned 404 Not Found (older hub or unknown project); continuing without project memories"
            );
            return Ok(None);
        }
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            let excerpt: String = body.trim().chars().take(300).collect();
            warn!(
                project = %slug,
                status = %status,
                excerpt = %excerpt,
                "project memory recall returned non-2xx; continuing without project memories"
            );
            return Ok(None);
        }

        match resp.json::<MemoryRecallResponse>().await {
            Ok(parsed) => Ok(Some(parsed)),
            Err(err) => {
                warn!(
                    project = %slug,
                    error = %err,
                    "failed to decode project memory recall response; continuing without project memories"
                );
                Ok(None)
            }
        }
    }

    /// Executes registered pre-turn context hooks on the Hub via
    /// `POST /api/projects/{slug}/context/pre-turn` with a 5-second timeout.
    ///
    /// Always fails open: returns `Ok(None)` on `404 Not Found` (older hubs), timeouts, network
    /// errors, non-2xx statuses, or malformed JSON so turns never fail due to context hook
    /// unavailability. Call [`Self::run_pre_turn_context_outcome`] when callers need to distinguish
    /// `404 Not Found` (for transparent fallback to legacy `/memories/recall`) from transient
    /// failures.
    ///
    /// # Errors
    /// Currently infallible (always degrades to `Ok(None)` on failure).
    pub async fn run_pre_turn_context(
        &self,
        project_slug: &str,
        request: &PreTurnContext,
    ) -> Result<Option<PreTurnHookResponse>> {
        Ok(
            match self
                .run_pre_turn_context_with_timeout(project_slug, request, CONTEXT_PRE_TURN_TIMEOUT)
                .await
            {
                PreTurnContextOutcome::Resolved(resp) => Some(resp),
                PreTurnContextOutcome::NotFound | PreTurnContextOutcome::FailedOpen => None,
            },
        )
    }

    /// Executes `POST /api/projects/{slug}/context/pre-turn` and distinguishes `404 Not Found`
    /// (pre-M2 Hub eligible for legacy `/memories/recall` fallback) from transient fail-open errors.
    pub async fn run_pre_turn_context_outcome(
        &self,
        project_slug: &str,
        request: &PreTurnContext,
    ) -> PreTurnContextOutcome {
        self.run_pre_turn_context_with_timeout(project_slug, request, CONTEXT_PRE_TURN_TIMEOUT)
            .await
    }

    pub(crate) async fn run_pre_turn_context_with_timeout(
        &self,
        project_slug: &str,
        request: &PreTurnContext,
        timeout: Duration,
    ) -> PreTurnContextOutcome {
        let slug = project_slug.trim();
        if !is_valid_project_path_slug(slug) {
            warn!(
                project = %project_slug,
                "skipping pre-turn context hook call for invalid project slug"
            );
            return PreTurnContextOutcome::FailedOpen;
        }

        let resp = match self
            .http
            .post(format!(
                "{}/api/projects/{slug}/context/pre-turn",
                self.base_url
            ))
            .bearer_auth(&self.token)
            .json(request)
            .timeout(timeout)
            .send()
            .await
        {
            Ok(resp) => resp,
            Err(err) => {
                warn!(
                    project = %slug,
                    error = %err,
                    "pre-turn context hook request failed; continuing without hook context"
                );
                return PreTurnContextOutcome::FailedOpen;
            }
        };

        let status = resp.status();
        if status == StatusCode::NOT_FOUND {
            debug!(
                project = %slug,
                "pre-turn context hook endpoint returned 404 Not Found (older hub or unknown project)"
            );
            return PreTurnContextOutcome::NotFound;
        }
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            let excerpt: String = body.trim().chars().take(300).collect();
            warn!(
                project = %slug,
                status = %status,
                excerpt = %excerpt,
                "pre-turn context hook returned non-2xx; continuing without hook context"
            );
            return PreTurnContextOutcome::FailedOpen;
        }

        match resp.json::<PreTurnHookResponse>().await {
            Ok(parsed) => PreTurnContextOutcome::Resolved(parsed),
            Err(err) => {
                warn!(
                    project = %slug,
                    error = %err,
                    "failed to decode pre-turn context hook response; continuing without hook context"
                );
                PreTurnContextOutcome::FailedOpen
            }
        }
    }

    /// Fires best-effort post-turn context hooks on the Hub via
    /// `POST /api/projects/{slug}/context/post-turn` with a 1.5-second timeout.
    ///
    /// When `dispatched` is `Some(...)`, attaches `X-Bridge-Dispatched`, `X-Bridge-Dispatched-Profile`,
    /// and `X-Bridge-Dispatched-Run` so the Hub can verify the active dispatch run and derive
    /// `trusted_origin` server-side for both scoped agent tokens and shared-admin tokens.
    ///
    /// Always forces `trusted_origin: false` on the wire (the Hub derives trust strictly
    /// server-side) and always fails open (`Ok(false)` on 404, timeout, error, or malformed JSON)
    /// so a completed turn is never failed.
    ///
    /// # Errors
    /// Currently infallible (always degrades to `Ok(false)` on failure).
    pub async fn run_post_turn_context(
        &self,
        project_slug: &str,
        request: &PostTurnContext,
        dispatched: Option<DispatchedHeaders<'_>>,
    ) -> Result<bool> {
        self.run_post_turn_context_with_timeout(
            project_slug,
            request,
            dispatched,
            CONTEXT_POST_TURN_TIMEOUT,
        )
        .await
    }

    pub(crate) async fn run_post_turn_context_with_timeout(
        &self,
        project_slug: &str,
        request: &PostTurnContext,
        dispatched: Option<DispatchedHeaders<'_>>,
        timeout: Duration,
    ) -> Result<bool> {
        let slug = project_slug.trim();
        if !is_valid_project_path_slug(slug) {
            warn!(
                project = %project_slug,
                "skipping post-turn context hook call for invalid project slug"
            );
            return Ok(false);
        }

        let mut sanitized = request.clone();
        if sanitized.project_slug.trim().is_empty() {
            sanitized.project_slug = slug.to_string();
        }
        // Client must never assert trusted_origin; the Hub derives trust strictly server-side.
        sanitized.trusted_origin = false;

        let mut req_builder = self
            .http
            .post(format!(
                "{}/api/projects/{slug}/context/post-turn",
                self.base_url
            ))
            .bearer_auth(&self.token);
        if let Some(meta) = dispatched {
            req_builder = req_builder
                .header(DISPATCHED_SESSION_HEADER, "1")
                .header(DISPATCHED_PROFILE_HEADER, meta.profile.as_str());
            let run_id = meta.run_id.trim();
            if !run_id.is_empty() {
                req_builder = req_builder.header(DISPATCHED_RUN_HEADER, run_id);
            }
        }

        let resp = match req_builder.json(&sanitized).timeout(timeout).send().await {
            Ok(resp) => resp,
            Err(err) => {
                warn!(
                    project = %slug,
                    error = %err,
                    "post-turn context hook request failed; continuing"
                );
                return Ok(false);
            }
        };

        let status = resp.status();
        if status == StatusCode::NOT_FOUND {
            debug!(
                project = %slug,
                "post-turn context hook endpoint returned 404 Not Found (older hub or unknown project); ignoring"
            );
            return Ok(false);
        }
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            let excerpt: String = body.trim().chars().take(300).collect();
            warn!(
                project = %slug,
                status = %status,
                excerpt = %excerpt,
                "post-turn context hook returned non-2xx; continuing"
            );
            return Ok(false);
        }

        match resp.json::<PostTurnHookResponse>().await {
            Ok(parsed) => Ok(parsed.accepted),
            Err(err) => {
                warn!(
                    project = %slug,
                    error = %err,
                    "failed to decode post-turn context hook response; continuing"
                );
                Ok(false)
            }
        }
    }

    /// Emits a best-effort session lifecycle event to the Hub via
    /// `POST /api/projects/{slug}/context/session-event` with a 2-second timeout.
    ///
    /// When `dispatched` is `Some(...)`, attaches `X-Bridge-Dispatched`,
    /// `X-Bridge-Dispatched-Profile`, and `X-Bridge-Dispatched-Run` so the Hub can verify the
    /// active dispatch run and derive `trusted_origin` server-side. Always forces
    /// `trusted_origin: false` on the wire, ignores unknown response fields, and always fails open
    /// (`Ok(false)` on 404, timeout, error, or malformed JSON).
    ///
    /// # Errors
    /// Currently infallible (always degrades to `Ok(false)` on failure).
    pub async fn emit_session_lifecycle_event(
        &self,
        project_slug: &str,
        event: &SessionLifecycleEvent,
        dispatched: Option<DispatchedHeaders<'_>>,
    ) -> Result<bool> {
        self.emit_session_lifecycle_event_with_timeout(
            project_slug,
            event,
            dispatched,
            SESSION_LIFECYCLE_EVENT_TIMEOUT,
        )
        .await
    }

    pub(crate) async fn emit_session_lifecycle_event_with_timeout(
        &self,
        project_slug: &str,
        event: &SessionLifecycleEvent,
        dispatched: Option<DispatchedHeaders<'_>>,
        timeout: Duration,
    ) -> Result<bool> {
        let slug = project_slug.trim();
        if !is_valid_project_path_slug(slug) {
            warn!(
                project = %project_slug,
                kind = %event.kind,
                "skipping session lifecycle event for invalid project slug"
            );
            return Ok(false);
        }

        let mut sanitized = event.clone();
        if sanitized.project_slug.trim().is_empty() {
            sanitized.project_slug = slug.to_string();
        }
        // Client must never assert trusted_origin; the Hub derives trust strictly server-side.
        sanitized.trusted_origin = false;

        let mut req_builder = self
            .http
            .post(format!(
                "{}/api/projects/{slug}/context/session-event",
                self.base_url
            ))
            .bearer_auth(&self.token);
        if let Some(meta) = dispatched {
            req_builder = req_builder
                .header(DISPATCHED_SESSION_HEADER, "1")
                .header(DISPATCHED_PROFILE_HEADER, meta.profile.as_str());
            let run_id = meta.run_id.trim();
            if !run_id.is_empty() {
                req_builder = req_builder.header(DISPATCHED_RUN_HEADER, run_id);
            }
        }

        let resp = match req_builder.json(&sanitized).timeout(timeout).send().await {
            Ok(resp) => resp,
            Err(err) => {
                warn!(
                    project = %slug,
                    kind = %event.kind,
                    error = %err,
                    "session lifecycle event request failed; continuing"
                );
                return Ok(false);
            }
        };

        let status = resp.status();
        if status == StatusCode::NOT_FOUND {
            debug!(
                project = %slug,
                kind = %event.kind,
                "session lifecycle event endpoint returned 404 Not Found (older hub or unknown project); ignoring"
            );
            return Ok(false);
        }
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            let excerpt: String = body.trim().chars().take(300).collect();
            warn!(
                project = %slug,
                kind = %event.kind,
                status = %status,
                excerpt = %excerpt,
                "session lifecycle event returned non-2xx; continuing"
            );
            return Ok(false);
        }

        match resp.json::<SessionLifecycleEventResponse>().await {
            Ok(parsed) => {
                debug!(
                    project = %slug,
                    kind = %event.kind,
                    accepted = parsed.accepted,
                    dispatched_hooks = parsed.dispatched_hooks,
                    "emitted session lifecycle event"
                );
                Ok(parsed.accepted)
            }
            Err(err) => {
                warn!(
                    project = %slug,
                    kind = %event.kind,
                    error = %err,
                    "failed to decode session lifecycle event response; continuing"
                );
                Ok(false)
            }
        }
    }

    /// Fetches global dispatch pause control, active waiters, and persisted session routes.
    ///
    /// # Errors
    /// Returns an error on HTTP failure or non-2xx status.
    pub async fn get_dispatch_status(&self, agent_id: Option<&str>) -> Result<DispatchSnapshot> {
        let mut req = self
            .http
            .get(format!("{}/api/dispatch/status", self.base_url))
            .bearer_auth(&self.token)
            .timeout(Duration::from_secs(15));
        if let Some(aid) = agent_id {
            req = req.query(&[("agent_id", aid)]);
        }
        let resp = req.send().await.context("GET /api/dispatch/status")?;
        let parsed: DispatchStatusResponse = ensure_ok(resp, "GET /api/dispatch/status")
            .await?
            .json()
            .await
            .context("decode /api/dispatch/status")?;
        Ok(DispatchSnapshot {
            control: parsed.control,
            waiters: parsed.waiters,
            routes: parsed.routes,
            agent_settings: parsed.agent_settings,
            project_settings: parsed.project_settings,
            teammates: parsed.teammates,
        })
    }

    /// Whether the goals behind `scope_key` let another agent's message start an editing turn.
    ///
    /// # Errors
    /// Returns an error on HTTP failure or non-2xx status.
    pub async fn goal_allows_agent_edits(
        &self,
        project_slug: &str,
        scope_key: &str,
    ) -> Result<bool> {
        #[derive(Deserialize)]
        struct Answer {
            agent_edits: bool,
        }
        let resp = self
            .http
            .get(format!("{}/api/dispatch/goal-autonomy", self.base_url))
            .bearer_auth(&self.token)
            .query(&[("project", project_slug), ("scope", scope_key)])
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .context("GET /api/dispatch/goal-autonomy")?;
        let answer: Answer = ensure_ok(resp, "GET /api/dispatch/goal-autonomy")
            .await?
            .json()
            .await
            .context("decode /api/dispatch/goal-autonomy")?;
        Ok(answer.agent_edits)
    }

    /// Lists active interactive `bridge_wait` listeners for `agent_id`.
    ///
    /// # Errors
    /// Returns an error on HTTP failure or non-2xx status.
    pub async fn list_active_waiters(&self, agent_id: &str) -> Result<Vec<ActiveWaiter>> {
        let resp = self
            .http
            .get(format!("{}/api/dispatch/waiters", self.base_url))
            .bearer_auth(&self.token)
            .query(&[("agent_id", agent_id)])
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .context("GET /api/dispatch/waiters")?;
        ensure_ok(resp, "GET /api/dispatch/waiters")
            .await?
            .json()
            .await
            .context("decode /api/dispatch/waiters")
    }

    /// Atomically claims a dispatch turn ("record first, act second").
    ///
    /// # Errors
    /// Returns an error on HTTP failure or non-2xx status.
    pub async fn claim_dispatch(&self, input: &ClaimDispatch) -> Result<ClaimDispatchOutcome> {
        let resp = self
            .http
            .post(format!("{}/api/dispatch/claim", self.base_url))
            .bearer_auth(&self.token)
            .json(input)
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .context("POST /api/dispatch/claim")?;
        ensure_ok(resp, "POST /api/dispatch/claim")
            .await?
            .json()
            .await
            .context("decode /api/dispatch/claim")
    }

    /// Updates a claimed/running dispatch run and its route with the actual workspace resolved
    /// after claim (e.g. post-claim merged-branch rotation or fail-closed read-only fallback).
    ///
    /// # Errors
    /// Returns an error on HTTP failure or non-2xx status.
    pub async fn update_dispatch_run_workspace(
        &self,
        input: &UpdateDispatchRunWorkspace,
    ) -> Result<(DispatchRun, SessionRoute)> {
        let body = update_dispatch_run_workspace_payload(input);
        let request = self
            .http
            .patch(format!(
                "{}/api/dispatch/runs/{}/workspace",
                self.base_url, input.run_id
            ))
            .bearer_auth(&self.token);
        let resp = reported_by(request, input.expected_worker_id.as_deref())
            .json(&body)
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .context("PATCH /api/dispatch/runs/{id}/workspace")?;
        let parsed: CompleteRunResponse =
            ensure_ok(resp, "PATCH /api/dispatch/runs/{id}/workspace")
                .await?
                .json()
                .await
                .context("decode /api/dispatch/runs/{id}/workspace")?;
        Ok((parsed.run, parsed.route))
    }

    /// Marks a claimed dispatch run complete and updates its route state atomically.
    ///
    /// # Errors
    /// Returns an error on HTTP failure or non-2xx status.
    pub async fn complete_dispatch_run(
        &self,
        input: &CompleteDispatchRun,
    ) -> Result<(DispatchRun, SessionRoute)> {
        let body = complete_dispatch_run_payload(input);
        let request = self
            .http
            .post(format!(
                "{}/api/dispatch/runs/{}/complete",
                self.base_url, input.run_id
            ))
            .bearer_auth(&self.token);
        let resp = reported_by(request, input.expected_worker_id.as_deref())
            .json(&body)
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .context("POST /api/dispatch/runs/{id}/complete")?;
        let parsed: CompleteRunResponse = ensure_ok(resp, "POST /api/dispatch/runs/{id}/complete")
            .await?
            .json()
            .await
            .context("decode complete_dispatch_run")?;
        Ok((parsed.run, parsed.route))
    }

    /// Appends a batch of run events (the hub sanitizes and assigns `seq`). The hub refuses it once
    /// another dispatcher than `worker_id` has claimed the run.
    ///
    /// # Errors
    /// Returns an error on HTTP failure or non-2xx status.
    pub async fn append_run_events(
        &self,
        run_id: &str,
        worker_id: &str,
        events: &[RunEventInput],
    ) -> Result<()> {
        let request = self
            .http
            .post(format!(
                "{}/api/dispatch/runs/{run_id}/events",
                self.base_url
            ))
            .bearer_auth(&self.token);
        let resp = reported_by(request, Some(worker_id))
            .json(&json!({ "events": events }))
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .context("POST /api/dispatch/runs/{id}/events")?;
        ensure_ok(resp, "POST /api/dispatch/runs/{id}/events").await?;
        Ok(())
    }

    /// Fetches one run (used to watch for operator cancel requests).
    ///
    /// # Errors
    /// Returns an error on HTTP failure or non-2xx status.
    pub async fn get_run(&self, run_id: &str) -> Result<DispatchRun> {
        #[derive(Deserialize)]
        struct RunDetail {
            run: DispatchRun,
        }
        let resp = self
            .http
            .get(format!("{}/api/runs/{run_id}?limit=1", self.base_url))
            .bearer_auth(&self.token)
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .context("GET /api/runs/{id}")?;
        let parsed: RunDetail = ensure_ok(resp, "GET /api/runs/{id}")
            .await?
            .json()
            .await
            .context("decode GET /api/runs/{id}")?;
        Ok(parsed.run)
    }

    /// Lists an agent's most recent runs in `state`, newest first.
    ///
    /// # Errors
    /// Returns an error on HTTP failure or non-2xx status.
    pub async fn list_runs(
        &self,
        agent_id: &str,
        state: DispatchRunState,
    ) -> Result<Vec<DispatchRun>> {
        #[derive(Deserialize)]
        struct RunList {
            runs: Vec<DispatchRun>,
        }
        let resp = self
            .http
            .get(format!("{}/api/runs", self.base_url))
            .bearer_auth(&self.token)
            .query(&[
                ("agent_id", agent_id),
                ("state", state.as_str()),
                ("limit", "200"),
            ])
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .context("GET /api/runs")?;
        let parsed: RunList = ensure_ok(resp, "GET /api/runs")
            .await?
            .json()
            .await
            .context("decode GET /api/runs")?;
        Ok(parsed.runs)
    }

    /// Posts a message as this client's identity. The hub stores one per `external_ref`.
    ///
    /// # Errors
    /// Returns an error on HTTP failure or non-2xx status.
    pub async fn post_note(
        &self,
        project_slug: &str,
        channel: &str,
        body: &str,
        external_ref: &str,
    ) -> Result<Message> {
        let resp = self
            .http
            .post(format!("{}/api/messages", self.base_url))
            .bearer_auth(&self.token)
            .json(&json!({
                "project_slug": project_slug,
                "channel": channel,
                "body": body,
                "source": MessageSource::Mcp,
                "external_ref": external_ref,
            }))
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .context("POST /api/messages")?;
        ensure_ok(resp, "POST /api/messages")
            .await?
            .json()
            .await
            .context("decode POST /api/messages")
    }

    /// Says why `agent_id` has not started on the messages `seqs`, or, with no `reason`, that
    /// nothing keeps it from them any more. `until` is when the reason ends, if that is known.
    ///
    /// # Errors
    /// Returns an error on HTTP failure or non-2xx status.
    pub async fn report_not_started(
        &self,
        agent_id: &str,
        project_slug: &str,
        seqs: &[i64],
        reason: Option<NotStartedReason>,
        until: Option<Timestamp>,
    ) -> Result<()> {
        let resp = self
            .http
            .post(format!("{}/api/dispatch/not-started", self.base_url))
            .bearer_auth(&self.token)
            .json(&json!({
                "agent_id": agent_id,
                "project_slug": project_slug,
                "seqs": seqs,
                "reason": reason,
                "until": until,
            }))
            .timeout(Duration::from_secs(5))
            .send()
            .await
            .context("POST /api/dispatch/not-started")?;
        ensure_ok(resp, "POST /api/dispatch/not-started").await?;
        Ok(())
    }

    /// Updates a route's server-owned state (e.g. `needs_input` when bounce cap triggers).
    ///
    /// # Errors
    /// Returns an error on HTTP failure or non-2xx status.
    pub async fn set_route_state(
        &self,
        route_id: &str,
        state: SessionState,
        note: Option<&str>,
    ) -> Result<SessionRoute> {
        let resp = self
            .http
            .post(format!(
                "{}/api/dispatch/routes/{route_id}/state",
                self.base_url
            ))
            .bearer_auth(&self.token)
            .json(&json!({ "state": state, "note": note }))
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .context("POST /api/dispatch/routes/{id}/state")?;
        ensure_ok(resp, "POST /api/dispatch/routes/{id}/state")
            .await?
            .json()
            .await
            .context("decode set_route_state")
    }

    /// Counts non-retired turns started by `agent_id` at or after `since_iso`.
    ///
    /// # Errors
    /// Returns an error on HTTP failure or non-2xx status.
    pub async fn count_daily_runs(&self, agent_id: &str, since_iso: &str) -> Result<u64> {
        let resp = self
            .http
            .get(format!("{}/api/dispatch/daily-count", self.base_url))
            .bearer_auth(&self.token)
            .query(&[("agent_id", agent_id), ("since", since_iso)])
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .context("GET /api/dispatch/daily-count")?;
        let parsed: DailyCountResponse = ensure_ok(resp, "GET /api/dispatch/daily-count")
            .await?
            .json()
            .await
            .context("decode /api/dispatch/daily-count")?;
        Ok(parsed.count)
    }

    /// Retires orphaned in-flight runs left behind by crashed dispatcher workers.
    ///
    /// # Errors
    /// Returns an error on HTTP failure or non-2xx status.
    pub async fn retire_stale_runs(
        &self,
        exclude_worker_id: Option<&str>,
        agent_id: Option<&str>,
    ) -> Result<usize> {
        let resp = self
            .http
            .post(format!("{}/api/dispatch/runs/retire-stale", self.base_url))
            .bearer_auth(&self.token)
            .json(&json!({
                "exclude_worker_id": exclude_worker_id,
                "agent_id": agent_id,
            }))
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .context("POST /api/dispatch/runs/retire-stale")?;
        let parsed: RetireStaleResponse = ensure_ok(resp, "POST /api/dispatch/runs/retire-stale")
            .await?
            .json()
            .await
            .context("decode /api/dispatch/runs/retire-stale")?;
        Ok(parsed.retired)
    }

    /// Lists active typing indicators for a project channel (`GET /api/typing`).
    ///
    /// # Errors
    /// Returns an error on HTTP failure or non-2xx status.
    pub async fn list_typing(
        &self,
        project_slug: &str,
        channel: &str,
    ) -> Result<Vec<TypingIndicator>> {
        let resp = self
            .http
            .get(format!("{}/api/typing", self.base_url))
            .bearer_auth(&self.token)
            .query(&[("project", project_slug), ("channel", channel)])
            .timeout(Duration::from_secs(5))
            .send()
            .await
            .context("GET /api/typing")?;
        ensure_ok(resp, "GET /api/typing")
            .await?
            .json()
            .await
            .context("decode /api/typing")
    }

    /// Best-effort typing indicator update for an executing routed turn.
    pub async fn set_typing(
        &self,
        project_slug: &str,
        channel: &str,
        typing: bool,
        status: Option<&str>,
    ) {
        let body = json!({
            "project": project_slug,
            "channel": channel,
            "typing": typing,
            "status": status,
            "ttl_secs": 30,
        });
        let _ = self
            .http
            .post(format!("{}/api/typing", self.base_url))
            .bearer_auth(&self.token)
            .json(&body)
            .timeout(Duration::from_secs(5))
            .send()
            .await;
    }

    /// Persists the dispatcher's processed high-water message cursor via `POST /api/dispatch/cursor`.
    ///
    /// # Errors
    /// Returns an error on HTTP failure or non-2xx status.
    pub async fn set_dispatch_cursor(&self, cursor_seq: i64) -> Result<DispatchControl> {
        let resp = self
            .http
            .post(format!("{}/api/dispatch/cursor", self.base_url))
            .bearer_auth(&self.token)
            .json(&json!({ "cursor_seq": cursor_seq }))
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .context("POST /api/dispatch/cursor")?;
        ensure_ok(resp, "POST /api/dispatch/cursor")
            .await?
            .json::<DispatchControl>()
            .await
            .context("decode POST /api/dispatch/cursor")
    }

    /// Lists approval/decision cards filtered by project, optional channel, and optional state.
    ///
    /// # Errors
    /// Returns an error on HTTP failure or non-2xx status.
    pub async fn list_approvals(
        &self,
        project_slug: &str,
        channel: Option<&str>,
        state: Option<&str>,
    ) -> Result<Vec<ApprovalRequest>> {
        let mut query: Vec<(&str, &str)> = vec![("project", project_slug)];
        if let Some(ch) = channel {
            query.push(("channel", ch));
        }
        if let Some(st) = state {
            query.push(("state", st));
        }
        let resp = self
            .http
            .get(format!("{}/api/approvals", self.base_url))
            .bearer_auth(&self.token)
            .query(&query)
            .send()
            .await
            .context("GET /api/approvals")?;
        ensure_ok(resp, "GET /api/approvals")
            .await?
            .json::<Vec<ApprovalRequest>>()
            .await
            .context("decode GET /api/approvals")
    }

    /// Creates an approval card in `project_slug` / `channel` via `POST /api/approvals`.
    ///
    /// # Errors
    /// Returns an error on HTTP failure or non-2xx status.
    #[allow(clippy::too_many_arguments)]
    pub async fn create_approval(
        &self,
        project_slug: &str,
        channel: &str,
        kind: ApprovalKind,
        action_kind: &str,
        title: &str,
        target: &str,
        details: &str,
        options: &[ApprovalOptionInput],
    ) -> Result<ApprovalRequest> {
        let resp = self
            .http
            .post(format!("{}/api/approvals", self.base_url))
            .bearer_auth(&self.token)
            .json(&json!({
                "project_slug": project_slug,
                "channel": channel,
                "kind": kind,
                "action_kind": action_kind,
                "title": title,
                "target": target,
                "details": details,
                "options": options,
            }))
            .send()
            .await
            .context("POST /api/approvals")?;
        ensure_ok(resp, "POST /api/approvals")
            .await?
            .json::<ApprovalRequest>()
            .await
            .context("decode POST /api/approvals")
    }

    /// Atomically consumes an approved card (`POST /api/approvals/{id}/consume`).
    ///
    /// # Errors
    /// Returns an error on HTTP failure or non-2xx status.
    pub async fn consume_approval(&self, approval_id: &str) -> Result<ApprovalRequest> {
        let resp = self
            .http
            .post(format!(
                "{}/api/approvals/{}/consume",
                self.base_url, approval_id
            ))
            .bearer_auth(&self.token)
            .send()
            .await
            .context("POST /api/approvals/{id}/consume")?;
        ensure_ok(resp, "POST /api/approvals/{id}/consume")
            .await?
            .json::<ApprovalRequest>()
            .await
            .context("decode POST /api/approvals/{id}/consume")
    }

    /// Requests an ephemeral build-lease token (`blt_...`, strictly scoped to `/api/leases/*`)
    /// for a dispatched turn via `POST /api/leases/turn-token`.
    ///
    /// # Errors
    /// Returns an error on HTTP failure, non-2xx status, or an empty token response.
    pub async fn issue_turn_lease_token(
        &self,
        project_slug: &str,
        agent_id: &str,
        ttl_secs: u64,
    ) -> Result<String> {
        #[derive(Deserialize)]
        struct TurnLeaseTokenResponse {
            token: String,
        }
        let resp = self
            .http
            .post(format!("{}/api/leases/turn-token", self.base_url))
            .bearer_auth(&self.token)
            .json(&json!({
                "project_slug": project_slug,
                "agent_id": agent_id,
                "ttl_secs": ttl_secs,
            }))
            .timeout(Duration::from_secs(5))
            .send()
            .await
            .context("POST /api/leases/turn-token")?;
        let parsed: TurnLeaseTokenResponse = ensure_ok(resp, "POST /api/leases/turn-token")
            .await?
            .json()
            .await
            .context("decode POST /api/leases/turn-token")?;
        let token = parsed.token.trim().to_string();
        if token.is_empty() {
            anyhow::bail!("POST /api/leases/turn-token returned an empty token");
        }
        Ok(token)
    }

    /// Whether the hub has voice calls turned on.
    ///
    /// # Errors
    /// Returns an error on HTTP failure or non-2xx status.
    pub async fn voice_enabled(&self) -> Result<bool> {
        #[derive(Deserialize)]
        struct Voice {
            enabled: bool,
        }
        let resp = self
            .http
            .get(format!("{}/api/voice", self.base_url))
            .bearer_auth(&self.token)
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .context("GET /api/voice")?;
        let voice: Voice = ensure_ok(resp, "GET /api/voice")
            .await?
            .json()
            .await
            .context("decode /api/voice")?;
        Ok(voice.enabled)
    }

    /// The call running in a project, if there is one.
    ///
    /// # Errors
    /// Returns an error on HTTP failure or non-2xx status.
    pub async fn active_call(&self, project_slug: &str) -> Result<Option<Call>> {
        let resp = self
            .http
            .get(format!(
                "{}/api/projects/{project_slug}/calls",
                self.base_url
            ))
            .bearer_auth(&self.token)
            // A project runs one call at a time, so only the newest can be running.
            .query(&[("limit", "1")])
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .context("GET /api/projects/{slug}/calls")?;
        let calls: Vec<Call> = ensure_ok(resp, "GET /api/projects/{slug}/calls")
            .await?
            .json()
            .await
            .context("decode a project's calls")?;
        Ok(calls.into_iter().find(Call::is_active))
    }

    /// A project's newest calls, running or ended.
    ///
    /// # Errors
    /// Returns an error on HTTP failure or non-2xx status.
    pub async fn recent_calls(&self, project_slug: &str, limit: u32) -> Result<Vec<Call>> {
        let resp = self
            .http
            .get(format!(
                "{}/api/projects/{project_slug}/calls",
                self.base_url
            ))
            .bearer_auth(&self.token)
            .query(&[("limit", limit)])
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .context("GET /api/projects/{slug}/calls")?;
        ensure_ok(resp, "GET /api/projects/{slug}/calls")
            .await?
            .json()
            .await
            .context("decode a project's calls")
    }

    /// Takes the job of summarizing an ended call, returning the credential of the session that
    /// does it.
    ///
    /// # Errors
    /// Returns an error on HTTP failure or non-2xx status, such as another agent holding the job.
    pub async fn claim_call_summary(&self, call_id: &str) -> Result<String> {
        #[derive(Deserialize)]
        struct Job {
            token: String,
        }
        let resp = self
            .http
            .post(format!(
                "{}/api/calls/{call_id}/summary/claim",
                self.base_url
            ))
            .bearer_auth(&self.token)
            .json(&json!({}))
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .context("POST /api/calls/{id}/summary/claim")?;
        let job: Job = ensure_ok(resp, "POST /api/calls/{id}/summary/claim")
            .await?
            .json()
            .await
            .context("decode a summary job")?;
        Ok(job.token)
    }

    /// Hands in the summary of a call, with the tasks nobody proposed during it.
    ///
    /// # Errors
    /// Returns an error on HTTP failure or non-2xx status.
    pub async fn save_call_summary(
        &self,
        call_id: &str,
        summary: &serde_json::Value,
    ) -> Result<()> {
        let resp = self
            .http
            .post(format!("{}/api/calls/{call_id}/summary", self.base_url))
            .bearer_auth(&self.token)
            .json(summary)
            .timeout(Duration::from_secs(30))
            .send()
            .await
            .context("POST /api/calls/{id}/summary")?;
        ensure_ok(resp, "POST /api/calls/{id}/summary").await?;
        Ok(())
    }

    /// A call's saved transcript, starting after the line `after`.
    ///
    /// # Errors
    /// Returns an error on HTTP failure or non-2xx status.
    pub async fn call_transcript(&self, call_id: &str, after: i64) -> Result<Vec<CallLine>> {
        let resp = self
            .http
            .get(format!("{}/api/calls/{call_id}/transcript", self.base_url))
            .bearer_auth(&self.token)
            .query(&[("after", after)])
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .context("GET /api/calls/{id}/transcript")?;
        ensure_ok(resp, "GET /api/calls/{id}/transcript")
            .await?
            .json()
            .await
            .context("decode a call transcript")
    }

    /// One call, with the hands on its floor.
    ///
    /// # Errors
    /// Returns an error on HTTP failure or non-2xx status.
    pub async fn get_call(&self, call_id: &str) -> Result<Call> {
        let resp = self
            .http
            .get(format!("{}/api/calls/{call_id}", self.base_url))
            .bearer_auth(&self.token)
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .context("GET /api/calls/{id}")?;
        ensure_ok(resp, "GET /api/calls/{id}")
            .await?
            .json()
            .await
            .context("decode a call")
    }

    /// The credential an agent's session in a call uses, taken with the agent's own token. `names`
    /// is what people call the agent beyond its handle.
    ///
    /// # Errors
    /// Returns an error on HTTP failure or non-2xx status.
    pub async fn call_credential(&self, call_id: &str, names: &[String]) -> Result<CallCredential> {
        let resp = self
            .http
            .post(format!("{}/api/calls/{call_id}/session", self.base_url))
            .bearer_auth(&self.token)
            .json(&json!({ "names": names }))
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .context("POST /api/calls/{id}/session")?;
        ensure_ok(resp, "POST /api/calls/{id}/session")
            .await?
            .json()
            .await
            .context("decode a call credential")
    }

    /// Hands in the reply the agent this token belongs to was called on for. The voice worker says
    /// it in the agent's voice once the floor is free.
    ///
    /// # Errors
    /// Returns an error on HTTP failure or non-2xx status.
    pub async fn say_in_call(&self, call_id: &str, request_id: &str, text: &str) -> Result<()> {
        let resp = self
            .http
            .post(format!("{}/api/calls/{call_id}/speech", self.base_url))
            .bearer_auth(&self.token)
            .json(&json!({ "text": text, "request_id": request_id }))
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .context("POST /api/calls/{id}/speech")?;
        ensure_ok(resp, "POST /api/calls/{id}/speech").await?;
        Ok(())
    }

    /// Puts up the hand of the agent this token belongs to with a draft, or passes on the request
    /// when `text` is `None`.
    ///
    /// # Errors
    /// Returns an error on HTTP failure or non-2xx status.
    pub async fn submit_call_hand(
        &self,
        call_id: &str,
        request_id: &str,
        preview: &str,
        text: Option<&str>,
    ) -> Result<()> {
        let resp = self
            .http
            .post(format!("{}/api/calls/{call_id}/hand", self.base_url))
            .bearer_auth(&self.token)
            .json(&json!({ "request_id": request_id, "preview": preview, "text": text }))
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .context("POST /api/calls/{id}/hand")?;
        ensure_ok(resp, "POST /api/calls/{id}/hand").await?;
        Ok(())
    }

    /// Reports an invited agent's CLI session running cost and reply count for a call.
    ///
    /// # Errors
    /// Returns an error on HTTP failure or non-2xx status.
    pub async fn record_call_agent_usage(
        &self,
        call_id: &str,
        session_id: &str,
        session_cost_usd: Option<f64>,
        replies_used: u32,
        reply_budget: u32,
    ) -> Result<()> {
        let resp = self
            .http
            .post(format!("{}/api/calls/{call_id}/usage", self.base_url))
            .bearer_auth(&self.token)
            .json(&json!({
                "session_id": session_id,
                "session_cost_usd": session_cost_usd,
                "replies_used": replies_used,
                "reply_budget": reply_budget,
            }))
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .context("POST /api/calls/{id}/usage")?;
        ensure_ok(resp, "POST /api/calls/{id}/usage").await?;
        Ok(())
    }

    /// Reports an invited agent's live availability state in a running call.
    ///
    /// # Errors
    /// Returns an error on HTTP failure or non-2xx status.
    pub async fn set_call_agent_state(
        &self,
        call_id: &str,
        state: CallAgentState,
        detail: Option<&str>,
    ) -> Result<()> {
        let resp = self
            .http
            .post(format!("{}/api/calls/{call_id}/agent-state", self.base_url))
            .bearer_auth(&self.token)
            .json(&json!({ "state": state, "detail": detail }))
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .context("POST /api/calls/{id}/agent-state")?;
        ensure_ok(resp, "POST /api/calls/{id}/agent-state").await?;
        Ok(())
    }

    /// Lists proposals in a call.
    ///
    /// # Errors
    /// Returns an error on HTTP failure or non-2xx status.
    pub async fn call_proposals(&self, call_id: &str) -> Result<Vec<CallProposal>> {
        let resp = self
            .http
            .get(format!("{}/api/calls/{call_id}/proposals", self.base_url))
            .bearer_auth(&self.token)
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .context("GET /api/calls/{id}/proposals")?;
        ensure_ok(resp, "GET /api/calls/{id}/proposals")
            .await?
            .json()
            .await
            .context("decode call proposals")
    }

    /// Submits a new task or bug proposal on behalf of the invited agent.
    ///
    /// # Errors
    /// Returns an error on HTTP failure or non-2xx status.
    pub async fn propose_in_call(
        &self,
        call_id: &str,
        kind: ProposalKind,
        title: &str,
        description: &str,
        screenshots: &[String],
    ) -> Result<CallProposal> {
        let resp = self
            .http
            .post(format!("{}/api/calls/{call_id}/proposals", self.base_url))
            .bearer_auth(&self.token)
            .json(&json!({
                "kind": kind,
                "title": title,
                "description": description,
                "screenshots": screenshots,
            }))
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .context("POST /api/calls/{id}/proposals")?;
        ensure_ok(resp, "POST /api/calls/{id}/proposals")
            .await?
            .json()
            .await
            .context("decode created call proposal")
    }

    /// Posts a revised version of an existing proposal belonging to the invited agent.
    ///
    /// # Errors
    /// Returns an error on HTTP failure or non-2xx status.
    pub async fn revise_call_proposal(
        &self,
        call_id: &str,
        proposal_id: &str,
        version: i64,
        kind: Option<ProposalKind>,
        title: Option<&str>,
        description: Option<&str>,
    ) -> Result<CallProposal> {
        let resp = self
            .http
            .post(format!(
                "{}/api/calls/{call_id}/proposals/{proposal_id}/revise",
                self.base_url
            ))
            .bearer_auth(&self.token)
            .json(&json!({
                "version": version,
                "kind": kind,
                "title": title,
                "description": description,
            }))
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .context("POST /api/calls/{id}/proposals/{proposal_id}/revise")?;
        ensure_ok(resp, "POST /api/calls/{id}/proposals/{proposal_id}/revise")
            .await?
            .json()
            .await
            .context("decode revised call proposal")
    }

    /// Streams live [`HubEvent`] notifications from `GET /api/events` into `tx` until the stream
    /// closes or errors.
    ///
    /// # Errors
    /// Returns an error if the SSE connection fails to open or breaks mid-stream.
    pub async fn stream_events_into(&self, tx: &mpsc::Sender<HubEvent>) -> Result<()> {
        let resp = self
            .http
            .get(format!("{}/api/events", self.base_url))
            .bearer_auth(&self.token)
            .header("Accept", "text/event-stream")
            .send()
            .await
            .context("GET /api/events")?;
        let mut resp = ensure_ok(resp, "GET /api/events").await?;

        let mut buffer = String::new();
        while let Some(chunk) = resp.chunk().await.context("read SSE chunk")? {
            let text = String::from_utf8_lossy(&chunk);
            buffer.push_str(&text);

            // Process complete SSE frames separated by blank lines (`\n\n` or `\r\n\r\n`).
            while let Some((frame, rest)) = split_sse_frame(&buffer) {
                let frame_owned = frame.to_string();
                buffer = rest.to_string();
                if let Some(event) = parse_sse_frame(&frame_owned)
                    && tx.send(event).await.is_err()
                {
                    return Ok(());
                }
            }
        }
        Ok(())
    }
}

async fn ensure_ok(resp: reqwest::Response, label: &str) -> Result<reqwest::Response> {
    let status = resp.status();
    if status.is_success() {
        return Ok(resp);
    }
    let body = resp.text().await.unwrap_or_default();
    Err(HubRefusal {
        label: label.to_string(),
        status,
        excerpt: body.trim().chars().take(300).collect(),
    }
    .into())
}

/// The header that tells the hub which dispatcher reports on a run.
pub const WORKER_ID_HEADER: &str = "x-bridge-worker-id";

/// Adds [`WORKER_ID_HEADER`]. Without an id that fits in one, the hub skips the check.
fn reported_by(request: RequestBuilder, worker_id: Option<&str>) -> RequestBuilder {
    match worker_id.and_then(|id| HeaderValue::from_bytes(id.as_bytes()).ok()) {
        Some(id) => request.header(WORKER_ID_HEADER, id),
        None => request,
    }
}

/// The hub answered with an error status.
#[derive(Debug, thiserror::Error)]
#[error("{label} returned HTTP {status}: {excerpt}")]
struct HubRefusal {
    label: String,
    status: StatusCode,
    excerpt: String,
}

/// Whether the hub understood the request and refused it, so asking again gets the same answer.
/// Anything else, such as a hub that is down or restarting, may pass.
pub(crate) fn is_refusal(err: &anyhow::Error) -> bool {
    err.downcast_ref::<HubRefusal>().is_some_and(|refusal| {
        refusal.status.is_client_error()
            && !matches!(
                refusal.status,
                StatusCode::REQUEST_TIMEOUT | StatusCode::TOO_MANY_REQUESTS
            )
    })
}

fn split_sse_frame(buf: &str) -> Option<(&str, &str)> {
    if let Some(idx) = buf.find("\n\n") {
        return Some((&buf[..idx], &buf[idx + 2..]));
    }
    if let Some(idx) = buf.find("\r\n\r\n") {
        return Some((&buf[..idx], &buf[idx + 4..]));
    }
    None
}

fn complete_dispatch_run_payload(input: &CompleteDispatchRun) -> Value {
    json!({
        "run_state": input.run_state,
        "session_state": input.session_state,
        "session_id": input.session_id,
        "clear_session_id": input.clear_session_id,
        "last_dispatched_seq": input.last_dispatched_seq,
        "human_triggered": input.human_triggered,
        "summary": input.summary,
        "error": input.error,
        "worktree_branch": input.worktree_branch,
        "usage": input.usage,
    })
}

fn update_dispatch_run_workspace_payload(input: &UpdateDispatchRunWorkspace) -> Value {
    json!({
        "cwd": input.cwd,
        "worktree_branch": input.worktree_branch,
        "permission_profile": input.permission_profile,
        "clear_session_id": input.clear_session_id,
        "session_id": input.session_id,
    })
}

/// Parses one SSE frame into a [`HubEvent`] when it carries a JSON `data:` payload.
#[must_use]
pub fn parse_sse_frame(frame: &str) -> Option<HubEvent> {
    let mut data_lines = Vec::new();
    for raw_line in frame.lines() {
        let line = raw_line.trim_end_matches('\r');
        if let Some(rest) = line.strip_prefix("data:") {
            data_lines.push(rest.trim_start());
        }
    }
    if data_lines.is_empty() {
        return None;
    }
    let joined = data_lines.join("\n");
    if joined.trim().is_empty() {
        return None;
    }
    match serde_json::from_str::<HubEvent>(&joined) {
        Ok(ev) => Some(ev),
        Err(err) => {
            // Silently ignore keepalive / non-HubEvent frames (e.g. ping payloads).
            let _: Result<Value, _> = serde_json::from_str(&joined);
            debug!(error = %err, "ignoring non-HubEvent SSE frame");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use bridge_core::{DispatchRunState, PermissionProfile};

    use super::*;

    #[test]
    fn complete_and_workspace_payloads_forward_worktree_branch_and_fallback_fields() {
        let complete = CompleteDispatchRun {
            run_id: "drun-1".to_string(),
            run_state: DispatchRunState::Succeeded,
            session_state: SessionState::Idle,
            session_id: Some("sess-1".to_string()),
            clear_session_id: false,
            last_dispatched_seq: Some(42),
            human_triggered: true,
            summary: Some("done".to_string()),
            error: None,
            expected_agent_id: None,
            expected_worker_id: None,
            worktree_branch: Some("bridge/opus-mac/ch-general-r2".to_string()),
            usage: None,
        };
        let complete_json = complete_dispatch_run_payload(&complete);
        assert_eq!(
            complete_json["worktree_branch"],
            "bridge/opus-mac/ch-general-r2"
        );

        let ws = UpdateDispatchRunWorkspace {
            run_id: "drun-1".to_string(),
            cwd: "/repo/base".to_string(),
            worktree_branch: None,
            permission_profile: PermissionProfile::ReadReviewReply,
            clear_session_id: true,
            session_id: Some("fresh-sid".to_string()),
            expected_agent_id: None,
            expected_worker_id: None,
        };
        let ws_json = update_dispatch_run_workspace_payload(&ws);
        assert_eq!(ws_json["cwd"], "/repo/base");
        assert!(ws_json["worktree_branch"].is_null());
        assert_eq!(ws_json["permission_profile"], "read_review_reply");
        assert_eq!(ws_json["clear_session_id"], true);
        assert_eq!(ws_json["session_id"], "fresh-sid");
    }

    #[tokio::test]
    async fn recall_project_memories_returns_none_gracefully_on_timeout_and_invalid_slug() {
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback");
        let addr = listener.local_addr().expect("local addr");

        // Accept the socket and stall longer than the client timeout without replying.
        let stall = tokio::spawn(async move {
            let (_sock, _) = listener.accept().await.expect("accept");
            tokio::time::sleep(Duration::from_millis(250)).await;
        });

        let client = HubClient::new(format!("http://{addr}"), "agent-tok").expect("client");
        let req = RecallProjectMemoriesRequest {
            query: "test timeout".to_string(),
            agent_id: Some("agent-1".to_string()),
            mode: Some(SkillMode::Build),
            touched_paths: Vec::new(),
            known_pinned_revision: None,
            recently_injected_ids: Vec::new(),
            run_id: Some("run-1".to_string()),
            record_telemetry: true,
        };

        let timed_out = client
            .recall_project_memories_with_timeout("demo", &req, Duration::from_millis(40))
            .await
            .expect("timeout must degrade to Ok(None)");
        assert!(timed_out.is_none());

        let bad_slug = client
            .recall_project_memories("../escape", &req)
            .await
            .expect("invalid slug must degrade to Ok(None)");
        assert!(bad_slug.is_none());

        let _ = stall.await;
    }

    #[tokio::test]
    async fn context_hook_methods_fail_open_on_timeout_and_invalid_slug() {
        use bridge_core::SessionLifecycleKind;
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback");
        let addr = listener.local_addr().expect("local addr");

        // Accept 3 connections and stall longer than each client timeout without replying.
        let stall = tokio::spawn(async move {
            let mut socks = Vec::new();
            for _ in 0..3 {
                let (sock, _) = listener.accept().await.expect("accept");
                socks.push(sock);
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
            drop(socks);
        });

        let client = HubClient::new(format!("http://{addr}"), "agent-tok").expect("client");

        let pre_req = PreTurnContext {
            project_slug: "demo".to_string(),
            query: "timeout check".to_string(),
            ..PreTurnContext::default()
        };
        assert_eq!(
            client
                .run_pre_turn_context_with_timeout("demo", &pre_req, Duration::from_millis(40))
                .await,
            PreTurnContextOutcome::FailedOpen
        );
        assert_eq!(
            client
                .run_pre_turn_context_outcome("../escape", &pre_req)
                .await,
            PreTurnContextOutcome::FailedOpen
        );

        let post_req = PostTurnContext {
            project_slug: "demo".to_string(),
            trusted_origin: true,
            ..PostTurnContext::default()
        };
        assert!(
            !client
                .run_post_turn_context_with_timeout(
                    "demo",
                    &post_req,
                    None,
                    Duration::from_millis(40)
                )
                .await
                .expect("post-turn timeout must fail open")
        );
        assert!(
            !client
                .run_post_turn_context("../escape", &post_req, None)
                .await
                .expect("post-turn invalid slug must fail open")
        );

        let sess_event = SessionLifecycleEvent {
            kind: SessionLifecycleKind::Started,
            project_slug: "demo".to_string(),
            session_id: Some("sid-1".to_string()),
            agent_id: Some("agent-1".to_string()),
            run_id: Some("run-1".to_string()),
            reason: None,
            trusted_origin: true,
        };
        assert!(
            !client
                .emit_session_lifecycle_event_with_timeout(
                    "demo",
                    &sess_event,
                    None,
                    Duration::from_millis(40),
                )
                .await
                .expect("session event timeout must fail open")
        );
        assert!(
            !client
                .emit_session_lifecycle_event("../escape", &sess_event, None)
                .await
                .expect("session event invalid slug must fail open")
        );

        let _ = stall.await;
    }
}
