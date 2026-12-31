//! Generic Context Lifecycle Hook interfaces, DTOs, validation helpers, and deterministic
//! prompt assembly for Bridge.
//!
//! Built-in and future context hooks (memory recall, checkpoints/auto-capture, skill triggers)
//! implement [`ContextHook`] cleanly behind strict Single Responsibility boundaries without
//! coupling `bridge-core` to concrete storage, vector caches, or HTTP/dispatch adapters.

use std::fmt;
use std::str::FromStr;
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{BridgeError, BridgeResult};
use crate::skill::SkillMode;

/// Default execution/injection ordering priority for a [`ContextHook`] (lower injects earlier).
pub const DEFAULT_HOOK_PRIORITY: u16 = 100;

/// Default wall-clock execution timeout for a single hook invocation in milliseconds.
pub const DEFAULT_HOOK_TIMEOUT_MS: u64 = 2_500;

/// Minimum allowed per-project hook timeout override in milliseconds.
pub const MIN_HOOK_TIMEOUT_MS: u64 = 100;

/// Maximum allowed per-project hook timeout override in milliseconds.
pub const MAX_HOOK_TIMEOUT_MS: u64 = 15_000;

/// Default pre-turn character budget allocated to a single [`ContextHook`].
pub const DEFAULT_HOOK_CHAR_BUDGET: usize = 8_000;

/// Maximum allowed pre-turn character budget for a single [`ContextHook`].
pub const MAX_HOOK_CHAR_BUDGET: usize = 32_000;

/// Default combined pre-turn character budget across all hooks in one turn.
pub const DEFAULT_TOTAL_CONTEXT_CHAR_BUDGET: usize = 16_000;

/// Hard upper bound on combined pre-turn context characters across all hooks in one turn.
pub const MAX_TOTAL_CONTEXT_CHAR_BUDGET: usize = 48_000;

/// Maximum allowed ASCII length of a hook identifier (`[a-z0-9._-]`).
pub const MAX_HOOK_ID_CHARS: usize = 64;

/// Maximum number of [`HookTraceItem`] records persisted per hook execution trace.
pub const MAX_HOOK_TRACE_ITEMS: usize = 64;

/// Maximum retained rows in `run_hook_traces` per project.
pub const MAX_RUN_HOOK_TRACES_PER_PROJECT: usize = 5_000;

const TRUNCATION_MARKER: &str = "\n...[context truncated]";

/// Lifecycle phase in which a [`ContextHook`] runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookPhase {
    /// Executed before an agent turn starts to assemble prompt context injections.
    PreTurn,
    /// Executed asynchronously after an agent turn finishes to observe or stage updates.
    PostTurn,
    /// Invoked on session lifecycle transitions (`started`, `resumed`, `rotated`, etc.).
    SessionEvent,
}

impl HookPhase {
    /// All hook phases in canonical order.
    pub const ALL: [Self; 3] = [Self::PreTurn, Self::PostTurn, Self::SessionEvent];

    /// Canonical `snake_case` identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PreTurn => "pre_turn",
            Self::PostTurn => "post_turn",
            Self::SessionEvent => "session_event",
        }
    }
}

impl fmt::Display for HookPhase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for HookPhase {
    type Err = BridgeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "pre_turn" | "pre-turn" => Ok(Self::PreTurn),
            "post_turn" | "post-turn" => Ok(Self::PostTurn),
            "session_event" | "session-event" => Ok(Self::SessionEvent),
            other => Err(BridgeError::InvalidInput(format!(
                "invalid hook phase '{other}' (expected pre_turn, post_turn, or session_event)"
            ))),
        }
    }
}

/// Terminal execution status of a single [`ContextHook`] invocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookRunStatus {
    /// Hook executed successfully and produced output (or completed cleanly).
    Ok,
    /// Hook ran cleanly and elected not to inject or emit anything for this turn.
    Skipped,
    /// Hook exceeded its wall-clock timeout and failed open.
    TimedOut,
    /// Hook returned an error and failed open.
    Error,
    /// Hook was disabled via per-project settings and was not invoked.
    Disabled,
}

impl HookRunStatus {
    /// All hook run statuses in canonical order.
    pub const ALL: [Self; 5] = [
        Self::Ok,
        Self::Skipped,
        Self::TimedOut,
        Self::Error,
        Self::Disabled,
    ];

    /// Canonical `snake_case` identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Skipped => "skipped",
            Self::TimedOut => "timed_out",
            Self::Error => "error",
            Self::Disabled => "disabled",
        }
    }
}

impl fmt::Display for HookRunStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for HookRunStatus {
    type Err = BridgeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "ok" => Ok(Self::Ok),
            "skipped" => Ok(Self::Skipped),
            "timed_out" | "timed-out" => Ok(Self::TimedOut),
            "error" => Ok(Self::Error),
            "disabled" => Ok(Self::Disabled),
            other => Err(BridgeError::InvalidInput(format!(
                "invalid hook run status '{other}' (expected ok, skipped, timed_out, error, or disabled)"
            ))),
        }
    }
}

/// Kind of session lifecycle transition broadcast to subscribed [`ContextHook`]s.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionLifecycleKind {
    /// Fresh CLI session started for a routing scope.
    Started,
    /// Existing CLI session resumed for a follow-up turn.
    Resumed,
    /// Existing CLI session rotated to a fresh session ID.
    Rotated,
    /// Session context is being compacted.
    Compacting,
    /// Session workstream is being handed off to another session or agent.
    Handoff,
    /// Dispatcher or Hub is shutting down gracefully.
    Shutdown,
}

impl SessionLifecycleKind {
    /// All session lifecycle kinds in canonical order.
    pub const ALL: [Self; 6] = [
        Self::Started,
        Self::Resumed,
        Self::Rotated,
        Self::Compacting,
        Self::Handoff,
        Self::Shutdown,
    ];

    /// Canonical `snake_case` identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Started => "started",
            Self::Resumed => "resumed",
            Self::Rotated => "rotated",
            Self::Compacting => "compacting",
            Self::Handoff => "handoff",
            Self::Shutdown => "shutdown",
        }
    }
}

impl fmt::Display for SessionLifecycleKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for SessionLifecycleKind {
    type Err = BridgeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "started" => Ok(Self::Started),
            "resumed" => Ok(Self::Resumed),
            "rotated" => Ok(Self::Rotated),
            "compacting" => Ok(Self::Compacting),
            "handoff" => Ok(Self::Handoff),
            "shutdown" => Ok(Self::Shutdown),
            other => Err(BridgeError::InvalidInput(format!(
                "invalid session lifecycle kind '{other}' (expected started, resumed, rotated, compacting, handoff, or shutdown)"
            ))),
        }
    }
}

/// Input context delivered to [`ContextHook::pre_turn`] before a turn executes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreTurnContext {
    /// Owning project slug (populated from URL path on REST endpoints when omitted).
    #[serde(default)]
    pub project_slug: String,
    /// Associated dispatch run ID, when invoked for a tracked run.
    #[serde(default)]
    pub run_id: Option<String>,
    /// Underlying CLI session ID, when known.
    #[serde(default)]
    pub session_id: Option<String>,
    /// Target agent handle receiving the prompt context.
    #[serde(default)]
    pub agent_id: Option<String>,
    /// Turn execution mode (`build`, `review`, `plan`, `health_check`), if applicable.
    #[serde(default)]
    pub mode: Option<SkillMode>,
    /// Trigger message or query text driving context retrieval.
    #[serde(default)]
    pub query: String,
    /// Repository-relative paths touched or referenced by the current turn.
    #[serde(default)]
    pub touched_paths: Vec<String>,
    /// Last pinned memory revision hash already injected into this session (for resume skip).
    #[serde(default)]
    pub known_pinned_revision: Option<String>,
    /// Item IDs recently injected into this session to avoid redundant repeats.
    #[serde(default)]
    pub recently_injected_ids: Vec<String>,
    /// When `true` and `run_id` is present, persist hook execution traces to storage.
    #[serde(default)]
    pub record_telemetry: bool,
    /// Optional caller-supplied total character cap (clamped to [`MAX_TOTAL_CONTEXT_CHAR_BUDGET`]).
    #[serde(default)]
    pub total_char_budget: Option<usize>,
}

/// Input context delivered to [`ContextHook::post_turn`] after a turn completes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PostTurnContext {
    /// Owning project slug (populated from URL path on REST endpoints when omitted).
    #[serde(default)]
    pub project_slug: String,
    /// Associated dispatch run ID, when available.
    #[serde(default)]
    pub run_id: Option<String>,
    /// Underlying CLI session ID, when available.
    #[serde(default)]
    pub session_id: Option<String>,
    /// Agent handle that executed the turn.
    #[serde(default)]
    pub agent_id: Option<String>,
    /// Turn execution mode, if applicable.
    #[serde(default)]
    pub mode: Option<SkillMode>,
    /// Concise summary of the triggering message or task.
    #[serde(default)]
    pub trigger_summary: String,
    /// Concise summary of the agent's final response or outcome.
    #[serde(default)]
    pub response_summary: String,
    /// Repository-relative paths touched during the turn.
    #[serde(default)]
    pub touched_paths: Vec<String>,
    /// Whether the turn completed successfully.
    #[serde(default)]
    pub success: bool,
    /// Whether the turn originated from a trusted principal/channel (fail-closed default `false`).
    #[serde(default)]
    pub trusted_origin: bool,
}

/// Lifecycle transition event delivered to [`ContextHook::on_session_event`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionLifecycleEvent {
    /// Specific lifecycle event kind.
    pub kind: SessionLifecycleKind,
    /// Owning project slug.
    #[serde(default)]
    pub project_slug: String,
    /// Affected CLI session ID, when applicable.
    #[serde(default)]
    pub session_id: Option<String>,
    /// Affected agent handle, when applicable.
    #[serde(default)]
    pub agent_id: Option<String>,
    /// Associated dispatch run ID, when applicable.
    #[serde(default)]
    pub run_id: Option<String>,
    /// Optional human-readable reason or transition detail.
    #[serde(default)]
    pub reason: Option<String>,
    /// Whether the lifecycle event originated from a trusted principal/channel (fail-closed default `false`).
    #[serde(default)]
    pub trusted_origin: bool,
}

/// Single traceable item emitted by a hook (e.g. a recalled memory or triggered skill).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HookTraceItem {
    /// Stable identifier for the injected item (e.g. memory ID or skill slug).
    pub item_id: String,
    /// Human-readable title (secret-redacted before persistence).
    pub title: String,
    /// Domain kind/category pill (e.g. `"pinned"`, `"ambient"`, `"skill"`).
    pub kind: String,
    /// Optional relevance/match score.
    #[serde(default)]
    pub score: Option<f64>,
    /// Concise explanation of why the item was selected (secret-redacted before persistence).
    #[serde(default)]
    pub reason: String,
}

/// Pre-turn prompt section contributed by one [`ContextHook`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContextInjection {
    /// Identifier of the hook that produced this injection.
    pub hook_id: String,
    /// Section header tag (e.g. `"PROJECT MEMORY"`, `"ACTIVE SKILLS"`).
    pub section_tag: String,
    /// Effective ordering priority (lower injects earlier).
    pub priority: u16,
    /// Effective character budget cap for this injection.
    pub char_budget: usize,
    /// Rendered prompt body to inject.
    pub content: String,
    /// Individual items included in this injection for run observability.
    #[serde(default)]
    pub trace_items: Vec<HookTraceItem>,
    /// Whether this injection was satisfied from cache.
    #[serde(default)]
    pub cache_hit: bool,
    /// Optional hook-specific metadata (e.g. `pinned_revision`, `retrieval_mode`).
    #[serde(default)]
    pub meta: Value,
}

/// Persisted observability trace for one hook execution within a run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HookExecutionTrace {
    /// Unique trace row UUID.
    pub id: String,
    /// Owning project slug (normalized lowercase).
    pub project_slug: String,
    /// Associated dispatch run ID.
    pub run_id: String,
    /// Hook identifier (normalized lowercase).
    pub hook_id: String,
    /// Lifecycle phase executed.
    pub phase: HookPhase,
    /// Terminal status of the execution.
    pub status: HookRunStatus,
    /// Wall-clock duration in milliseconds.
    pub duration_ms: u64,
    /// Whether the hook hit a cache during execution.
    #[serde(default)]
    pub cache_hit: bool,
    /// Number of Unicode characters contributed to the turn prompt.
    #[serde(default)]
    pub chars_injected: usize,
    /// Traced items emitted by the hook (capped at [`MAX_HOOK_TRACE_ITEMS`]).
    #[serde(default)]
    pub items: Vec<HookTraceItem>,
    /// Optional diagnostic or failure note (secret-redacted before persistence).
    #[serde(default)]
    pub note: Option<String>,
    /// RFC 3339 UTC timestamp when this trace was recorded or last updated.
    pub created_at: String,
}

/// Input payload for persisting a hook execution trace via [`crate::BridgeStore::record_hook_traces`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecordHookTrace {
    /// Owning project slug.
    pub project_slug: String,
    /// Associated dispatch run ID.
    pub run_id: String,
    /// Hook identifier.
    pub hook_id: String,
    /// Lifecycle phase executed.
    pub phase: HookPhase,
    /// Terminal status of the execution.
    pub status: HookRunStatus,
    /// Wall-clock duration in milliseconds.
    pub duration_ms: u64,
    /// Whether the hook hit a cache during execution.
    #[serde(default)]
    pub cache_hit: bool,
    /// Number of Unicode characters contributed to the turn prompt.
    #[serde(default)]
    pub chars_injected: usize,
    /// Traced items emitted by the hook.
    #[serde(default)]
    pub items: Vec<HookTraceItem>,
    /// Optional diagnostic or failure note.
    #[serde(default)]
    pub note: Option<String>,
}

/// Structured summary returned by a single [`ContextHook::post_turn`] invocation.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PostTurnReport {
    /// Hook identifier that produced this report.
    #[serde(default)]
    pub hook_id: String,
    /// Number of auto-capture candidates staged during post-turn processing.
    #[serde(default)]
    pub captures_staged: usize,
    /// Number of workstream checkpoints created or compacted during post-turn processing.
    #[serde(default)]
    pub checkpoints_updated: usize,
    /// Optional diagnostic notes emitted by the hook.
    #[serde(default)]
    pub notes: Vec<String>,
}

/// Aggregated response returned by `POST /api/projects/{slug}/context/pre-turn`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PreTurnHookResponse {
    /// Owning project slug.
    pub project_slug: String,
    /// Assembled, budget-bounded prompt context ready to inject into the turn.
    pub prompt_section: String,
    /// Exact Unicode character count of `prompt_section`.
    pub total_chars: usize,
    /// Effective total character cap applied across all injections.
    pub total_char_budget: usize,
    /// `true` if any injection was truncated or dropped to fit its or the total budget.
    pub truncated: bool,
    /// Individual hook injections in deterministic `(priority, hook_id)` order.
    #[serde(default)]
    pub injections: Vec<ContextInjection>,
    /// Per-hook execution traces recorded for this turn.
    #[serde(default)]
    pub traces: Vec<HookExecutionTrace>,
}

/// Aggregated response returned by `POST /api/projects/{slug}/context/post-turn`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PostTurnHookResponse {
    /// Owning project slug.
    pub project_slug: String,
    /// Whether the post-turn hook dispatch was accepted.
    pub accepted: bool,
    /// Reports from hooks executed synchronously (may be empty when run asynchronously).
    #[serde(default)]
    pub reports: Vec<PostTurnReport>,
    /// Execution traces produced synchronously (may be empty when run asynchronously).
    #[serde(default)]
    pub traces: Vec<HookExecutionTrace>,
}

/// Per-project persisted override configuration for a single [`ContextHook`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectHookSetting {
    /// Owning project slug (normalized lowercase).
    pub project_slug: String,
    /// Target hook identifier (normalized lowercase).
    pub hook_id: String,
    /// Whether this hook is enabled for the project (default `true`).
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Optional priority override (`None` inherits the hook's `default_priority`).
    #[serde(default)]
    pub priority_override: Option<u16>,
    /// Optional timeout override in milliseconds (`None` inherits the hook's `default_timeout`).
    #[serde(default)]
    pub timeout_ms_override: Option<u64>,
    /// Optional character budget override (`None` inherits the hook's `default_char_budget`).
    #[serde(default)]
    pub char_budget_override: Option<usize>,
    /// RFC 3339 UTC timestamp of the last update (empty when using unpersisted defaults).
    #[serde(default)]
    pub updated_at: String,
}

impl ProjectHookSetting {
    /// Constructs a default enabled setting with no overrides for `(project_slug, hook_id)`.
    #[must_use]
    pub fn default_enabled(project_slug: impl Into<String>, hook_id: impl Into<String>) -> Self {
        Self {
            project_slug: project_slug.into().trim().to_ascii_lowercase(),
            hook_id: hook_id.into().trim().to_ascii_lowercase(),
            enabled: true,
            priority_override: None,
            timeout_ms_override: None,
            char_budget_override: None,
            updated_at: String::new(),
        }
    }
}

/// Partial tri-state merge-patch for [`ProjectHookSetting`].
///
/// For `*_override` fields:
/// - Omitted (`None`) leaves the stored value unchanged.
/// - Explicit JSON `null` (`Some(None)`) clears the override back to the hook's default.
/// - Explicit value (`Some(Some(v))`) sets the override after bounds validation.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[allow(clippy::option_option)] // Standard serde idiom for JSON merge-patch tri-state fields.
pub struct UpdateProjectHookSetting {
    /// Updated enabled/disabled toggle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// Updated priority override (`Some(None)` clears back to default).
    #[serde(
        default,
        deserialize_with = "crate::store::tri_state",
        skip_serializing_if = "Option::is_none"
    )]
    pub priority_override: Option<Option<u16>>,
    /// Updated timeout override in milliseconds (`Some(None)` clears back to default).
    #[serde(
        default,
        deserialize_with = "crate::store::tri_state",
        skip_serializing_if = "Option::is_none"
    )]
    pub timeout_ms_override: Option<Option<u64>>,
    /// Updated character budget override (`Some(None)` clears back to default).
    #[serde(
        default,
        deserialize_with = "crate::store::tri_state",
        skip_serializing_if = "Option::is_none"
    )]
    pub char_budget_override: Option<Option<usize>>,
}

/// Registered hook metadata paired with its active per-project [`ProjectHookSetting`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectHookDescriptor {
    /// Stable lowercase hook identifier.
    pub hook_id: String,
    /// Human-readable display label.
    pub display_name: String,
    /// Concise description of the hook's purpose.
    pub description: String,
    /// Lifecycle phases the hook participates in.
    #[serde(default)]
    pub phases: Vec<HookPhase>,
    /// Hook's built-in default ordering priority.
    pub default_priority: u16,
    /// Hook's built-in default execution timeout in milliseconds.
    pub default_timeout_ms: u64,
    /// Hook's built-in default pre-turn character budget.
    pub default_char_budget: usize,
    /// Active per-project setting (persisted override or default enabled).
    pub setting: ProjectHookSetting,
}

/// Response returned by `GET /api/projects/{slug}/hooks/settings`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectHooksSettingsResponse {
    /// Owning project slug.
    pub project_slug: String,
    /// Registered hooks and their effective per-project settings.
    #[serde(default)]
    pub hooks: Vec<ProjectHookDescriptor>,
}

/// Response returned by `GET /api/runs/{id}/context-trace`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunContextTraceResponse {
    /// Target dispatch run ID.
    pub run_id: String,
    /// Owning project slug.
    pub project_slug: String,
    /// Hook execution traces recorded for this run in chronological order.
    #[serde(default)]
    pub traces: Vec<HookExecutionTrace>,
}

/// Contract implemented by every pluggable context lifecycle hook in Bridge.
#[async_trait]
pub trait ContextHook: Send + Sync {
    /// Stable lowercase identifier (e.g. `"memory.recall"`, `"skills.trigger"`).
    fn id(&self) -> &'static str;

    /// Human-readable label shown in Settings and trace views.
    fn display_name(&self) -> &'static str;

    /// Short description explaining what this hook injects or tracks.
    fn description(&self) -> &'static str;

    /// Lifecycle phases this hook subscribes to.
    fn phases(&self) -> &'static [HookPhase];

    /// Default ordering priority (lower executes/injects earlier).
    fn default_priority(&self) -> u16 {
        DEFAULT_HOOK_PRIORITY
    }

    /// Default wall-clock execution timeout.
    fn default_timeout(&self) -> Duration {
        Duration::from_millis(DEFAULT_HOOK_TIMEOUT_MS)
    }

    /// Default pre-turn character budget.
    fn default_char_budget(&self) -> usize {
        DEFAULT_HOOK_CHAR_BUDGET
    }

    /// Optionally produces a pre-turn [`ContextInjection`]. Returning `Ok(None)` skips cleanly.
    async fn pre_turn(&self, _ctx: &PreTurnContext) -> BridgeResult<Option<ContextInjection>> {
        Ok(None)
    }

    /// Optionally observes a completed turn asynchronously after reply delivery.
    async fn post_turn(&self, _ctx: &PostTurnContext) -> BridgeResult<PostTurnReport> {
        Ok(PostTurnReport::default())
    }

    /// Optionally reacts to session lifecycle transitions (`started`, `resumed`, `rotated`, etc.).
    async fn on_session_event(&self, _event: &SessionLifecycleEvent) -> BridgeResult<()> {
        Ok(())
    }
}

const fn default_true() -> bool {
    true
}

/// Validates and normalizes a hook identifier to canonical lowercase ASCII (`[a-z0-9._-]`,
/// non-empty, `<= MAX_HOOK_ID_CHARS`, and free of path-segment dot hazards).
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] if `raw` is empty, exceeds [`MAX_HOOK_ID_CHARS`],
/// contains disallowed characters, starts/ends with `.`, or contains `..`.
pub fn validate_hook_id(raw: &str) -> BridgeResult<String> {
    if raw.chars().any(char::is_control) {
        return Err(BridgeError::InvalidInput(
            "hook_id must not contain control characters".to_string(),
        ));
    }
    let id = raw.trim().to_ascii_lowercase();
    if id.is_empty() {
        return Err(BridgeError::InvalidInput(
            "hook_id must not be empty".to_string(),
        ));
    }
    if id.len() > MAX_HOOK_ID_CHARS {
        return Err(BridgeError::InvalidInput(format!(
            "hook_id must be at most {MAX_HOOK_ID_CHARS} characters"
        )));
    }
    if !id
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(BridgeError::InvalidInput(format!(
            "hook_id '{id}' may contain only lowercase ASCII letters, digits, '.', '_', and '-'"
        )));
    }
    if id.starts_with('.') || id.ends_with('.') || id.contains("..") {
        return Err(BridgeError::InvalidInput(format!(
            "hook_id '{id}' must not start or end with '.' or contain '..'"
        )));
    }
    Ok(id)
}

/// Validates numeric override bounds on an [`UpdateProjectHookSetting`] patch.
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] if `timeout_ms_override` is outside
/// `MIN_HOOK_TIMEOUT_MS..=MAX_HOOK_TIMEOUT_MS` or `char_budget_override` is outside
/// `1..=MAX_HOOK_CHAR_BUDGET`.
pub fn validate_hook_setting_patch(patch: &UpdateProjectHookSetting) -> BridgeResult<()> {
    if let Some(Some(timeout_ms)) = patch.timeout_ms_override
        && !(MIN_HOOK_TIMEOUT_MS..=MAX_HOOK_TIMEOUT_MS).contains(&timeout_ms)
    {
        return Err(BridgeError::InvalidInput(format!(
            "timeout_ms_override must be between {MIN_HOOK_TIMEOUT_MS} and {MAX_HOOK_TIMEOUT_MS}"
        )));
    }
    if let Some(Some(char_budget)) = patch.char_budget_override
        && (char_budget == 0 || char_budget > MAX_HOOK_CHAR_BUDGET)
    {
        return Err(BridgeError::InvalidInput(format!(
            "char_budget_override must be between 1 and {MAX_HOOK_CHAR_BUDGET}"
        )));
    }
    Ok(())
}

/// Validates and applies a partial [`UpdateProjectHookSetting`] patch onto `current`.
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] if any override falls outside allowed bounds.
pub fn apply_hook_setting_patch(
    mut current: ProjectHookSetting,
    patch: &UpdateProjectHookSetting,
) -> BridgeResult<ProjectHookSetting> {
    validate_hook_setting_patch(patch)?;
    if let Some(enabled) = patch.enabled {
        current.enabled = enabled;
    }
    if let Some(priority_override) = patch.priority_override {
        current.priority_override = priority_override;
    }
    if let Some(timeout_ms_override) = patch.timeout_ms_override {
        current.timeout_ms_override = timeout_ms_override;
    }
    if let Some(char_budget_override) = patch.char_budget_override {
        current.char_budget_override = char_budget_override;
    }
    Ok(current)
}

fn truncate_utf8_chars(text: &str, max_chars: usize) -> (String, bool) {
    if text.chars().count() <= max_chars {
        return (text.to_string(), false);
    }
    if max_chars == 0 {
        return (String::new(), true);
    }
    let marker_chars = TRUNCATION_MARKER.chars().count();
    if max_chars > marker_chars + 16 {
        let keep = max_chars - marker_chars;
        let mut prefix: String = text.chars().take(keep).collect();
        while prefix.ends_with('\n') && prefix.len() > 1 {
            prefix.pop();
        }
        prefix.push_str(TRUNCATION_MARKER);
        return (prefix, true);
    }
    if max_chars > 1 {
        let mut prefix: String = text.chars().take(max_chars - 1).collect();
        prefix.push('…');
        return (prefix, true);
    }
    (text.chars().take(max_chars).collect(), true)
}

fn render_injection_block(injection: &ContextInjection) -> String {
    let body = injection.content.trim();
    if body.is_empty() {
        return String::new();
    }
    let tag = injection.section_tag.trim();
    if tag.is_empty() {
        return body.to_string();
    }
    let header = format!("[{tag}]");
    if body.starts_with(&header) {
        body.to_string()
    } else {
        format!("{header}\n{body}")
    }
}

/// Deterministically assembles hook [`ContextInjection`] blocks in `(priority ASC, hook_id ASC)`
/// order while strictly enforcing each injection's `char_budget` and `total_char_budget`
/// (clamped to [`MAX_TOTAL_CONTEXT_CHAR_BUDGET`]) on `UTF-8` Unicode scalar boundaries.
///
/// Returns `(formatted_prompt_section, total_chars, truncated)` where `total_chars` always equals
/// `formatted_prompt_section.chars().count()` and `truncated` is `true` whenever any non-empty
/// injection was shortened or omitted due to per-hook or total budget constraints.
#[must_use]
pub fn format_context_injections(
    injections: &[ContextInjection],
    total_char_budget: usize,
) -> (String, usize, bool) {
    let mut ordered: Vec<&ContextInjection> = injections.iter().collect();
    ordered.sort_by(|a, b| {
        a.priority
            .cmp(&b.priority)
            .then_with(|| a.hook_id.cmp(&b.hook_id))
    });

    let total_budget = total_char_budget.min(MAX_TOTAL_CONTEXT_CHAR_BUDGET);
    let mut out = String::new();
    let mut used_chars = 0_usize;
    let mut truncated = false;

    for injection in ordered {
        let raw_block = render_injection_block(injection);
        if raw_block.is_empty() {
            continue;
        }

        let hook_budget = injection.char_budget.min(MAX_HOOK_CHAR_BUDGET);
        let (block, hook_truncated) = truncate_utf8_chars(&raw_block, hook_budget);
        if hook_truncated {
            truncated = true;
        }
        if block.is_empty() {
            continue;
        }

        let sep = if out.is_empty() { "" } else { "\n\n" };
        let sep_chars = sep.chars().count();
        let remaining = total_budget.saturating_sub(used_chars);
        if remaining <= sep_chars {
            truncated = true;
            break;
        }

        let block_chars = block.chars().count();
        let avail = remaining - sep_chars;
        if block_chars <= avail {
            out.push_str(sep);
            out.push_str(&block);
            used_chars += sep_chars + block_chars;
        } else {
            let (clipped, _) = truncate_utf8_chars(&block, avail);
            if !clipped.is_empty() {
                out.push_str(sep);
                used_chars += sep_chars + clipped.chars().count();
                out.push_str(&clipped);
            }
            truncated = true;
            break;
        }
    }

    (out, used_chars, truncated)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use serde_json::json;

    use super::*;

    fn mk_injection(
        hook_id: &str,
        section_tag: &str,
        priority: u16,
        char_budget: usize,
        content: &str,
    ) -> ContextInjection {
        ContextInjection {
            hook_id: hook_id.to_string(),
            section_tag: section_tag.to_string(),
            priority,
            char_budget,
            content: content.to_string(),
            trace_items: Vec::new(),
            cache_hit: false,
            meta: Value::Null,
        }
    }

    #[test]
    fn enum_round_trips_display_from_str_and_serde() {
        for phase in HookPhase::ALL {
            let s = phase.to_string();
            assert_eq!(s, phase.as_str());
            assert_eq!(HookPhase::from_str(&s).unwrap(), phase);
            let encoded = serde_json::to_string(&phase).unwrap();
            assert_eq!(encoded, format!("\"{s}\""));
            let decoded: HookPhase = serde_json::from_str(&encoded).unwrap();
            assert_eq!(decoded, phase);
        }
        assert_eq!(HookPhase::from_str("pre-turn").unwrap(), HookPhase::PreTurn);
        assert!(HookPhase::from_str("unknown").is_err());

        for status in HookRunStatus::ALL {
            let s = status.to_string();
            assert_eq!(s, status.as_str());
            assert_eq!(HookRunStatus::from_str(&s).unwrap(), status);
            let encoded = serde_json::to_string(&status).unwrap();
            assert_eq!(encoded, format!("\"{s}\""));
            let decoded: HookRunStatus = serde_json::from_str(&encoded).unwrap();
            assert_eq!(decoded, status);
        }
        assert_eq!(
            HookRunStatus::from_str("timed-out").unwrap(),
            HookRunStatus::TimedOut
        );
        assert!(HookRunStatus::from_str("bogus").is_err());

        for kind in SessionLifecycleKind::ALL {
            let s = kind.to_string();
            assert_eq!(s, kind.as_str());
            assert_eq!(SessionLifecycleKind::from_str(&s).unwrap(), kind);
            let encoded = serde_json::to_string(&kind).unwrap();
            assert_eq!(encoded, format!("\"{s}\""));
            let decoded: SessionLifecycleKind = serde_json::from_str(&encoded).unwrap();
            assert_eq!(decoded, kind);
        }
        assert!(SessionLifecycleKind::from_str("crash").is_err());
    }

    #[test]
    fn post_turn_context_defaults_trusted_origin_to_false() {
        let ctx: PostTurnContext = serde_json::from_str(r#"{"project_slug":"alpha"}"#).unwrap();
        assert_eq!(ctx.project_slug, "alpha");
        assert!(!ctx.trusted_origin);
        assert!(!ctx.success);
        assert_eq!(ctx.touched_paths, Vec::<String>::new());

        let event: SessionLifecycleEvent =
            serde_json::from_str(r#"{"kind":"handoff","project_slug":"alpha"}"#).unwrap();
        assert_eq!(event.kind, SessionLifecycleKind::Handoff);
        assert_eq!(event.project_slug, "alpha");
        assert!(!event.trusted_origin);
    }

    #[test]
    fn validate_hook_id_enforces_charset_length_and_dot_safety() {
        assert_eq!(validate_hook_id("memory.recall").unwrap(), "memory.recall");
        assert_eq!(
            validate_hook_id("  Skills.Trigger_v2-beta  ").unwrap(),
            "skills.trigger_v2-beta"
        );
        assert_eq!(
            validate_hook_id(&"a".repeat(MAX_HOOK_ID_CHARS)).unwrap(),
            "a".repeat(MAX_HOOK_ID_CHARS)
        );

        for invalid in [
            "",
            "   ",
            &"a".repeat(MAX_HOOK_ID_CHARS + 1),
            "bad/hook",
            "bad hook",
            "bad:hook",
            "hook$1",
            "hook\n",
            ".leading",
            "trailing.",
            "a..b",
            "..",
            ".",
        ] {
            assert!(
                matches!(validate_hook_id(invalid), Err(BridgeError::InvalidInput(_))),
                "expected InvalidInput for '{invalid}'"
            );
        }
    }

    #[test]
    fn update_project_hook_setting_tri_state_serde_distinguishes_absent_null_and_value() {
        // Absent fields deserialize as None.
        let absent: UpdateProjectHookSetting = serde_json::from_str("{}").unwrap();
        assert_eq!(absent.enabled, None);
        assert_eq!(absent.priority_override, None);
        assert_eq!(absent.timeout_ms_override, None);
        assert_eq!(absent.char_budget_override, None);
        assert_eq!(serde_json::to_string(&absent).unwrap(), "{}");

        // Explicit nulls deserialize as Some(None) (clear override).
        let cleared: UpdateProjectHookSetting = serde_json::from_str(
            r#"{"priority_override":null,"timeout_ms_override":null,"char_budget_override":null}"#,
        )
        .unwrap();
        assert_eq!(cleared.priority_override, Some(None));
        assert_eq!(cleared.timeout_ms_override, Some(None));
        assert_eq!(cleared.char_budget_override, Some(None));
        let reencoded = serde_json::to_value(&cleared).unwrap();
        assert_eq!(
            reencoded,
            json!({
                "priority_override": null,
                "timeout_ms_override": null,
                "char_budget_override": null
            })
        );

        // Explicit values deserialize as Some(Some(v)).
        let set: UpdateProjectHookSetting = serde_json::from_str(
            r#"{"enabled":false,"priority_override":50,"timeout_ms_override":1200,"char_budget_override":4096}"#,
        )
        .unwrap();
        assert_eq!(set.enabled, Some(false));
        assert_eq!(set.priority_override, Some(Some(50)));
        assert_eq!(set.timeout_ms_override, Some(Some(1_200)));
        assert_eq!(set.char_budget_override, Some(Some(4_096)));

        // Applying set -> clear -> absent preserves tri-state semantics.
        let base = ProjectHookSetting::default_enabled("Alpha", "Memory.Recall");
        assert_eq!(base.project_slug, "alpha");
        assert_eq!(base.hook_id, "memory.recall");
        assert!(base.enabled);

        let after_set = apply_hook_setting_patch(base, &set).unwrap();
        assert!(!after_set.enabled);
        assert_eq!(after_set.priority_override, Some(50));
        assert_eq!(after_set.timeout_ms_override, Some(1_200));
        assert_eq!(after_set.char_budget_override, Some(4_096));

        let after_absent = apply_hook_setting_patch(after_set.clone(), &absent).unwrap();
        assert_eq!(after_absent, after_set);

        let after_clear = apply_hook_setting_patch(after_set, &cleared).unwrap();
        assert!(!after_clear.enabled);
        assert_eq!(after_clear.priority_override, None);
        assert_eq!(after_clear.timeout_ms_override, None);
        assert_eq!(after_clear.char_budget_override, None);
    }

    #[test]
    fn validate_hook_setting_patch_checks_timeout_and_budget_bounds() {
        assert!(
            validate_hook_setting_patch(&UpdateProjectHookSetting {
                enabled: Some(true),
                priority_override: Some(Some(0)),
                timeout_ms_override: Some(Some(MIN_HOOK_TIMEOUT_MS)),
                char_budget_override: Some(Some(1)),
            })
            .is_ok()
        );
        assert!(
            validate_hook_setting_patch(&UpdateProjectHookSetting {
                enabled: None,
                priority_override: Some(None),
                timeout_ms_override: Some(Some(MAX_HOOK_TIMEOUT_MS)),
                char_budget_override: Some(Some(MAX_HOOK_CHAR_BUDGET)),
            })
            .is_ok()
        );

        let low_timeout = UpdateProjectHookSetting {
            timeout_ms_override: Some(Some(MIN_HOOK_TIMEOUT_MS - 1)),
            ..Default::default()
        };
        assert!(matches!(
            validate_hook_setting_patch(&low_timeout),
            Err(BridgeError::InvalidInput(_))
        ));

        let high_timeout = UpdateProjectHookSetting {
            timeout_ms_override: Some(Some(MAX_HOOK_TIMEOUT_MS + 1)),
            ..Default::default()
        };
        assert!(matches!(
            validate_hook_setting_patch(&high_timeout),
            Err(BridgeError::InvalidInput(_))
        ));

        let zero_budget = UpdateProjectHookSetting {
            char_budget_override: Some(Some(0)),
            ..Default::default()
        };
        assert!(matches!(
            validate_hook_setting_patch(&zero_budget),
            Err(BridgeError::InvalidInput(_))
        ));

        let high_budget = UpdateProjectHookSetting {
            char_budget_override: Some(Some(MAX_HOOK_CHAR_BUDGET + 1)),
            ..Default::default()
        };
        assert!(matches!(
            validate_hook_setting_patch(&high_budget),
            Err(BridgeError::InvalidInput(_))
        ));
    }

    #[test]
    fn format_context_injections_orders_deterministically_by_priority_then_hook_id() {
        let hook_z = mk_injection("z.hook", "Z", 50, 500, "from z");
        let hook_a = mk_injection("a.hook", "A", 50, 500, "from a");
        let hook_m = mk_injection("m.hook", "M", 10, 500, "from m");
        let hook_empty = mk_injection("empty.hook", "EMPTY", 1, 500, "   \n  ");
        let hook_pretagged =
            mk_injection("pretagged.hook", "ALREADY", 90, 500, "[ALREADY]\nkept once");

        let forward = format_context_injections(
            &[
                hook_z.clone(),
                hook_a.clone(),
                hook_m.clone(),
                hook_empty.clone(),
                hook_pretagged.clone(),
            ],
            DEFAULT_TOTAL_CONTEXT_CHAR_BUDGET,
        );
        let reverse = format_context_injections(
            &[hook_pretagged, hook_empty, hook_m, hook_a, hook_z],
            DEFAULT_TOTAL_CONTEXT_CHAR_BUDGET,
        );
        assert_eq!(forward, reverse);

        let (text, chars, truncated) = forward;
        assert!(!truncated);
        assert_eq!(text.chars().count(), chars);
        assert_eq!(
            text,
            "[M]\nfrom m\n\n[A]\nfrom a\n\n[Z]\nfrom z\n\n[ALREADY]\nkept once"
        );
    }

    #[test]
    fn format_context_injections_truncates_utf8_safely_for_per_hook_and_total_budgets() {
        // Multi-byte UTF-8 emojis + CJK characters must never panic or split scalar boundaries.
        let multi = "🚀日本語テスト✨".repeat(20);
        let first = mk_injection("hook.first", "FIRST", 10, 45, &multi);
        let second = mk_injection("hook.second", "SECOND", 20, 500, "second hook payload");

        // Per-hook truncation only: total budget is ample, first is capped at 45 chars.
        let (text, chars, truncated) =
            format_context_injections(&[first.clone(), second.clone()], 500);
        assert!(truncated);
        assert_eq!(text.chars().count(), chars);
        assert!(text.contains("[SECOND]\nsecond hook payload"));
        let first_part = text.split("\n\n[SECOND]").next().unwrap();
        assert!(first_part.chars().count() <= 45);

        // Total budget truncation across multi-byte content.
        for cap in [0_usize, 1, 2, 5, 12, 30, 60] {
            let (out, count, was_truncated) =
                format_context_injections(&[first.clone(), second.clone()], cap);
            assert!(was_truncated, "expected truncated for cap={cap}");
            assert_eq!(out.chars().count(), count);
            assert!(count <= cap, "count {count} exceeded cap {cap}");
            if cap == 0 {
                assert_eq!(out, "");
            } else {
                assert_ne!(out, "");
            }
        }
    }

    #[test]
    fn format_context_injections_respects_zero_hook_budget_and_hard_total_cap() {
        let blocked = mk_injection("hook.zero", "ZERO", 10, 0, "cannot fit");
        let ok = mk_injection("hook.ok", "OK", 20, 200, "fits fine");
        let (out, count, truncated) = format_context_injections(&[blocked, ok], 500);
        assert!(truncated);
        assert_eq!(out, "[OK]\nfits fine");
        assert_eq!(count, out.chars().count());

        // Huge total_char_budget is clamped to MAX_TOTAL_CONTEXT_CHAR_BUDGET.
        let big_a = mk_injection("hook.a", "A", 10, MAX_HOOK_CHAR_BUDGET, &"a".repeat(30_000));
        let big_b = mk_injection("hook.b", "B", 20, MAX_HOOK_CHAR_BUDGET, &"b".repeat(30_000));
        let (capped, capped_chars, capped_trunc) =
            format_context_injections(&[big_a, big_b], MAX_TOTAL_CONTEXT_CHAR_BUDGET * 2);
        assert!(capped_trunc);
        assert_eq!(capped.chars().count(), capped_chars);
        assert!(capped_chars <= MAX_TOTAL_CONTEXT_CHAR_BUDGET);
    }
}
