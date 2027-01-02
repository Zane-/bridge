//! Core strongly-typed Workflow IR, Block definitions, Draft sessions, Runs,
//! Step Events, Mutation Plans, and Debug Context DTOs for Bridge Flows.

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{BridgeError, ToolchainPreset};

/// Canonical schema identifier for `bridge-flow/v1` workflow definitions.
pub const FLOW_SCHEMA_V1: &str = "bridge-flow/v1";
/// Canonical schema identifier for `bridge-flow-trigger/v1` trigger blocks.
pub const FLOW_TRIGGER_SCHEMA_V1: &str = "bridge-flow-trigger/v1";
/// Canonical schema identifier for `bridge-flow-action/v1` action blocks.
pub const FLOW_ACTION_SCHEMA_V1: &str = "bridge-flow-action/v1";
/// Hub-controlled `external_ref` prefix for Flow-generated Bridge messages.
pub const FLOW_EXTERNAL_REF_PREFIX: &str = "flow:";
/// Hub-controlled `external_ref` prefix for manual canvas edit sync notes in draft threads.
pub const FLOW_DRAFT_EDIT_EXTERNAL_REF_PREFIX: &str = "flow-draft-edit:";
/// Hub-controlled `external_ref` prefix for "Debug with Agent" diagnostic thread posts.
pub const FLOW_DEBUG_EXTERNAL_REF_PREFIX: &str = "flow-debug:";
/// HTML comment prefix embedding a structured [`FlowFixProposal`] inside a Bridge thread message.
pub const FLOW_FIX_PROPOSAL_MARKER_PREFIX: &str = "<!-- bridge-flow-proposal:";
/// HTML comment suffix closing an embedded [`FlowFixProposal`] marker.
pub const FLOW_FIX_PROPOSAL_MARKER_SUFFIX: &str = " -->";
/// Default max executed step transitions per run (loop guard).
pub const DEFAULT_MAX_STEPS_EXECUTED: usize = 100;
/// Hard ceiling on executed step transitions per run.
pub const MAX_STEPS_EXECUTED_LIMIT: usize = 500;
/// Default max wall-clock run duration in seconds.
pub const DEFAULT_MAX_DURATION_SECS: u64 = 1_800;
/// Default max nested subflow call depth.
pub const DEFAULT_MAX_SUBFLOW_DEPTH: u32 = 3;
/// Default cooldown in seconds between automatic fires.
pub const DEFAULT_FLOW_COOLDOWN_SECS: u64 = 60;
/// Default max active concurrent runs for a single concurrency key.
pub const DEFAULT_FLOW_MAX_ACTIVE: u32 = 4;

fn deserialize_null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    T: Default + Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    let opt = Option::deserialize(deserializer)?;
    Ok(opt.unwrap_or_default())
}

const fn default_true() -> bool {
    true
}

fn default_flow_schema() -> String {
    FLOW_SCHEMA_V1.to_string()
}

fn default_version() -> String {
    "1.0.0".to_string()
}

const fn default_max_steps_executed() -> usize {
    DEFAULT_MAX_STEPS_EXECUTED
}

const fn default_max_duration_secs() -> u64 {
    DEFAULT_MAX_DURATION_SECS
}

const fn default_max_subflow_depth() -> u32 {
    DEFAULT_MAX_SUBFLOW_DEPTH
}

const fn default_cooldown_secs() -> u64 {
    DEFAULT_FLOW_COOLDOWN_SECS
}

const fn default_max_active() -> u32 {
    DEFAULT_FLOW_MAX_ACTIVE
}

const fn default_attempt() -> u32 {
    1
}

/// Origin / ownership classification of a Flow definition.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlowSource {
    /// Embedded built-in workflow (flagship dev Flows + all ported Autopilot recipes).
    Builtin,
    /// User- or agent-authored Flow saved to a project.
    #[default]
    #[serde(alias = "native", alias = "template")]
    User,
    /// Dynamically projected legacy `AutopilotRule` row.
    LegacyAutopilot,
}

impl FlowSource {
    /// Canonical lowercase storage/wire identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Builtin => "builtin",
            Self::User => "user",
            Self::LegacyAutopilot => "legacy_autopilot",
        }
    }
}

impl fmt::Display for FlowSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for FlowSource {
    type Err = BridgeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "builtin" => Ok(Self::Builtin),
            "user" | "native" | "template" => Ok(Self::User),
            "legacy_autopilot" => Ok(Self::LegacyAutopilot),
            other => Err(BridgeError::InvalidInput(format!(
                "invalid flow source '{other}' (expected builtin, user, or legacy_autopilot)"
            ))),
        }
    }
}

/// Top-level filter pill in the Flows tab (`All | My Flows | Built-ins`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlowListFilter {
    /// Both user flows and built-in flows.
    #[default]
    All,
    /// User-authored (and cloned) flows only.
    #[serde(alias = "my_flows")]
    User,
    /// Embedded built-in flows (and projected legacy autopilots).
    #[serde(alias = "builtins")]
    Builtin,
}

impl FlowListFilter {
    /// Canonical lowercase query string representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::User => "user",
            Self::Builtin => "builtin",
        }
    }
}

impl FromStr for FlowListFilter {
    type Err = BridgeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "" | "all" => Ok(Self::All),
            "user" | "my_flows" | "mine" => Ok(Self::User),
            "builtin" | "builtins" | "built-ins" => Ok(Self::Builtin),
            other => Err(BridgeError::InvalidInput(format!(
                "invalid flow filter '{other}' (expected all, user, or builtin)"
            ))),
        }
    }
}

/// Whether a catalog block is a Trigger or an Action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockKind {
    /// Initiates a Flow run on an event, schedule, webhook, manual launch, or semantic condition.
    Trigger,
    /// Executes one typed step inside a Flow DAG.
    Action,
}

impl BlockKind {
    /// Canonical lowercase identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Trigger => "trigger",
            Self::Action => "action",
        }
    }
}

impl fmt::Display for BlockKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for BlockKind {
    type Err = BridgeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "trigger" => Ok(Self::Trigger),
            "action" => Ok(Self::Action),
            other => Err(BridgeError::InvalidInput(format!(
                "invalid block kind '{other}' (expected trigger or action)"
            ))),
        }
    }
}

/// Canonical block category matching Bridge's theme palette.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockCategory {
    /// Core triggers (manual, cron, webhook, subflow).
    Core,
    /// Deterministic control-flow blocks (`logic.*`).
    Logic,
    /// Git and GitHub blocks (`git.*`, `github.*`).
    Github,
    /// Dev & sandbox execution (`shell.*`, `tests.*`, `http.*`).
    Dev,
    /// Bridge-native blocks (`bridge.*`).
    Bridge,
    /// Agentic & hybrid AI blocks (`agent.*`).
    Agent,
    /// Workspace, project-DB, plugin, or draft custom blocks.
    #[default]
    Custom,
}

impl BlockCategory {
    /// Canonical lowercase identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Core => "core",
            Self::Logic => "logic",
            Self::Github => "github",
            Self::Dev => "dev",
            Self::Bridge => "bridge",
            Self::Agent => "agent",
            Self::Custom => "custom",
        }
    }

    /// Default icon key for this category.
    #[must_use]
    pub const fn default_icon(self) -> &'static str {
        match self {
            Self::Core => "zap",
            Self::Logic => "git-branch",
            Self::Github => "git-pull-request",
            Self::Dev => "terminal",
            Self::Bridge => "layers",
            Self::Agent => "sparkles",
            Self::Custom => "puzzle",
        }
    }

    /// Default dark-mode accent hex for this category.
    #[must_use]
    pub const fn default_color(self) -> &'static str {
        match self {
            Self::Core | Self::Dev | Self::Custom => "#38bdf8",
            Self::Logic => "#64748b",
            Self::Github => "#a78bfa",
            Self::Bridge => "#2dd4bf",
            Self::Agent => "#f59e0b",
        }
    }
}

impl fmt::Display for BlockCategory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Execution runtime tier in the deterministic-first ladder.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockRuntime {
    /// Zero-LLM native Rust, MCP tool, sandboxed shell, or typed HTTP.
    #[default]
    Deterministic,
    /// Deterministic pre/post stages wrapping a bounded LLM reasoning step.
    Hybrid,
    /// YAML+Markdown prompt executed with strict JSON Schema output validation.
    Agentic,
}

impl BlockRuntime {
    /// Canonical lowercase identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Deterministic => "deterministic",
            Self::Hybrid => "hybrid",
            Self::Agentic => "agentic",
        }
    }
}

impl fmt::Display for BlockRuntime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Highest side-effect class performed by a block.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SideEffects {
    /// Pure in-memory computation.
    #[default]
    None,
    /// Reads Git, GitHub, SQLite, local tests, or read-only LLM analysis.
    ReadOnly,
    /// Modifies local git branches, worktrees, or files.
    WorkspaceWrite,
    /// Mutates Bridge Hub state (items, threads, findings, memory, notifications).
    BridgeWrite,
    /// Mutates external systems (GitHub reviews/PRs/merges, non-GET HTTP).
    ExternalWrite,
    /// Pauses execution for an authenticated human operator decision.
    HumanGate,
}

impl SideEffects {
    /// Canonical lowercase identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::ReadOnly => "read_only",
            Self::WorkspaceWrite => "workspace_write",
            Self::BridgeWrite => "bridge_write",
            Self::ExternalWrite => "external_write",
            Self::HumanGate => "human_gate",
        }
    }

    /// Returns `true` when this side-effect level is safe to execute live during Dry Run.
    #[must_use]
    pub const fn is_readonly_safe(self) -> bool {
        matches!(self, Self::None | Self::ReadOnly)
    }
}

impl fmt::Display for SideEffects {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Dry-run interception behavior for a block.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DryRunMode {
    /// Execute read-only logic live so downstream branches use real data.
    #[default]
    ExecuteReadonly,
    /// Intercept write, record Mutation Plan entry, and synthesize schema-valid output.
    Simulate,
    /// Return declared `dry_run.mock_output` fixture immediately (zero external calls/tokens).
    MockOutput,
    /// Record high-impact intent in Mutation Plan and emit minimal stub output.
    PlanOnly,
}

impl DryRunMode {
    /// Canonical lowercase identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ExecuteReadonly => "execute_readonly",
            Self::Simulate => "simulate",
            Self::MockOutput => "mock_output",
            Self::PlanOnly => "plan_only",
        }
    }
}

impl fmt::Display for DryRunMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Lifecycle state of a single step execution node.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepState {
    /// Enqueued and waiting for dominating upstream steps.
    #[default]
    Queued,
    /// Currently executing.
    Running,
    /// Paused awaiting an authenticated human Bridge approval card.
    WaitingApproval,
    /// Paused awaiting a correlated external or hub event.
    WaitingEvent,
    /// Completed successfully in live mode (or read-only step in dry run).
    Succeeded,
    /// Failed with an unrecoverable error or exhausted retries.
    Failed,
    /// Not taken (untaken branch or false guard condition).
    Skipped,
    /// Cancelled before completion.
    Cancelled,
    /// Intercepted in Dry Run (`simulate`, `mock_output`, or `plan_only`).
    Simulated,
}

impl StepState {
    /// Canonical lowercase identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::WaitingApproval => "waiting_approval",
            Self::WaitingEvent => "waiting_event",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Skipped => "skipped",
            Self::Cancelled => "cancelled",
            Self::Simulated => "simulated",
        }
    }

    /// Returns `true` for immutable terminal step states.
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Succeeded | Self::Failed | Self::Skipped | Self::Cancelled | Self::Simulated
        )
    }
}

impl fmt::Display for StepState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for StepState {
    type Err = BridgeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "queued" => Ok(Self::Queued),
            "running" => Ok(Self::Running),
            "waiting_approval" => Ok(Self::WaitingApproval),
            "waiting_event" => Ok(Self::WaitingEvent),
            "succeeded" => Ok(Self::Succeeded),
            "failed" => Ok(Self::Failed),
            "skipped" => Ok(Self::Skipped),
            "cancelled" | "canceled" => Ok(Self::Cancelled),
            "simulated" => Ok(Self::Simulated),
            other => Err(BridgeError::InvalidInput(format!(
                "invalid step state '{other}'"
            ))),
        }
    }
}

/// Lifecycle state of an overall Flow run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlowRunState {
    /// Scheduled and waiting to start.
    #[default]
    Queued,
    /// Actively executing steps.
    Running,
    /// Paused at a `logic.approval_gate` step.
    WaitingApproval,
    /// Paused at a `logic.wait_event` step.
    WaitingEvent,
    /// Finished live execution cleanly.
    Succeeded,
    /// Terminated with an error.
    Failed,
    /// Cancelled by an operator or `cancel_previous` concurrency policy.
    Cancelled,
    /// Dry Run finished without errors.
    Simulated,
}

impl FlowRunState {
    /// Canonical lowercase identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::WaitingApproval => "waiting_approval",
            Self::WaitingEvent => "waiting_event",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Simulated => "simulated",
        }
    }

    /// Returns `true` when the run has reached a terminal state.
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Succeeded | Self::Failed | Self::Cancelled | Self::Simulated
        )
    }

    /// Returns `true` when the run is queued, running, or waiting on an approval/event.
    #[must_use]
    pub const fn is_active(self) -> bool {
        !self.is_terminal()
    }
}

impl fmt::Display for FlowRunState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for FlowRunState {
    type Err = BridgeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "queued" => Ok(Self::Queued),
            "running" => Ok(Self::Running),
            "waiting_approval" => Ok(Self::WaitingApproval),
            "waiting_event" => Ok(Self::WaitingEvent),
            "succeeded" => Ok(Self::Succeeded),
            "failed" => Ok(Self::Failed),
            "cancelled" | "canceled" => Ok(Self::Cancelled),
            "simulated" => Ok(Self::Simulated),
            other => Err(BridgeError::InvalidInput(format!(
                "invalid flow run state '{other}'"
            ))),
        }
    }
}

/// Concurrency control policy for overlapping runs sharing a `concurrency.key`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConcurrencyPolicy {
    /// Allow concurrent runs up to `max_active`.
    #[default]
    Allow,
    /// Queue overlapping runs FIFO behind the active run.
    Queue,
    /// Cancel any older active run sharing the same concurrency key.
    CancelPrevious,
    /// Skip launching a new run when another run with the same key is active.
    SkipIfRunning,
}

/// Discovery layer of a Trigger or Action block (higher precedence overrides lower unless sealed).
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum BlockLayer {
    /// Compiled-in `builtin://` manifest embedded in `bridge-core`.
    #[default]
    Builtin,
    /// Installed external plugin pack (`plugin://`).
    Plugin,
    /// User / Hub-global `~/.bridge/flows/`.
    User,
    /// Default-branch repo workspace `.bridge/flows/`.
    Workspace,
    /// Admin-managed project DB block (`db://project/<slug>`).
    ProjectDb,
    /// Ephemeral draft-scoped block (`draft://<draft_id>`).
    Draft,
}

impl BlockLayer {
    /// Numeric precedence rank (higher wins).
    #[must_use]
    pub const fn precedence(self) -> u8 {
        match self {
            Self::Builtin => 0,
            Self::Plugin => 1,
            Self::User => 2,
            Self::Workspace => 3,
            Self::ProjectDb => 4,
            Self::Draft => 5,
        }
    }

    /// Canonical lowercase storage/wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Builtin => "builtin",
            Self::Plugin => "plugin",
            Self::User => "user",
            Self::Workspace => "workspace",
            Self::ProjectDb => "project_db",
            Self::Draft => "draft",
        }
    }
}

impl fmt::Display for BlockLayer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for BlockLayer {
    type Err = BridgeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "builtin" => Ok(Self::Builtin),
            "plugin" => Ok(Self::Plugin),
            "user" => Ok(Self::User),
            "workspace" => Ok(Self::Workspace),
            "project_db" | "db" => Ok(Self::ProjectDb),
            "draft" => Ok(Self::Draft),
            other => Err(BridgeError::InvalidInput(format!(
                "invalid block layer '{other}'"
            ))),
        }
    }
}

/// Lifecycle status of a conversational [`FlowDraft`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlowDraftStatus {
    /// Draft is actively being authored and refined.
    #[default]
    Active,
    /// Draft is being validated and committed to a published Flow.
    Publishing,
    /// Draft was published cleanly.
    Published,
    /// Draft was discarded without publishing.
    Discarded,
}

impl FlowDraftStatus {
    /// Canonical lowercase string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Publishing => "publishing",
            Self::Published => "published",
            Self::Discarded => "discarded",
        }
    }
}

impl fmt::Display for FlowDraftStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for FlowDraftStatus {
    type Err = BridgeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "active" => Ok(Self::Active),
            "publishing" => Ok(Self::Publishing),
            "published" => Ok(Self::Published),
            "discarded" => Ok(Self::Discarded),
            other => Err(BridgeError::InvalidInput(format!(
                "invalid flow draft status '{other}'"
            ))),
        }
    }
}

/// Promotion destination for a draft-scoped custom block on Publish.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DraftBlockPromoteTarget {
    /// Promote into the project's `.bridge/flows/` workspace directory.
    WorkspaceRepo,
    /// Persist into `flow_blocks` (`db://project/<slug>`).
    #[default]
    ProjectDb,
    /// Keep embedded inside the Flow without registering globally.
    KeepInline,
}

/// Who initiated a [`FlowDraft`] patch revision.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DraftActorKind {
    /// Manual visual canvas edit by a human operator.
    #[default]
    #[serde(alias = "canvas")]
    Human,
    /// Conversational patch from an assigned authoring agent via MCP.
    Agent,
    /// System-initiated migration or revert.
    System,
}

impl DraftActorKind {
    /// Canonical lowercase string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Human => "human",
            Self::Agent => "agent",
            Self::System => "system",
        }
    }
}

/// Dry-run declaration in block frontmatter.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DryRunConfig {
    /// Interception strategy in Dry Run mode.
    #[serde(default)]
    pub mode: DryRunMode,
    /// Human-readable template describing what this step would do.
    #[serde(default)]
    pub summary_template: String,
    /// Optional fixture output used by `mock_output` or merged into `simulate`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mock_output: Option<Value>,
}

/// Schema-driven UI rendering metadata attached to a block input port.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PortUiMeta {
    /// Logical widget identifier (`text`, `textarea`, `select`, `multiselect`, `toggle`, `number`,
    /// `code`, `cron`, `magic_var`, `agent_picker`, `channel_picker`, `secret_picker`, `json_schema`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub widget: Option<String>,
    /// Subtle placeholder text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placeholder: Option<String>,
    /// Whether the Magic Variable pill picker is shown on this input.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_magic_vars: Option<bool>,
    /// Whether this field carries a secret credential (masks input and enforces `{{secrets.*}}`).
    #[serde(default)]
    pub secret: bool,
    /// Collapsible section heading in the Config Sheet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// Conditional visibility expression over sibling inputs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub depends_on: Option<String>,
    /// Optional select/multiselect choices (`string[]` or `{ value, label, description? }[]`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options: Option<Value>,
    /// Syntax highlight language hint for `widget: code`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
}

/// Typed input or output port specification in a Trigger/Action manifest.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FlowPortSpec {
    /// Canonical `FlowType` string (e.g. `"PullRequest"`, `"ReviewFinding[]"`, `"string?"`).
    #[serde(rename = "type", default)]
    pub port_type: String,
    /// Whether callers must supply a value (when `default` is absent).
    #[serde(default)]
    pub required: bool,
    /// Optional default literal or expression value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<Value>,
    /// Helper text shown in UI and to drafting agents.
    #[serde(default)]
    pub description: String,
    /// Optional extra bounds (`min`, `max`, `pattern`, `max_length`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub validation: Option<Value>,
    /// Optional schema-driven UI rendering metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ui: Option<PortUiMeta>,
}

impl FlowPortSpec {
    /// Returns `true` when this port carries a secret value.
    #[must_use]
    pub fn is_secret(&self) -> bool {
        self.port_type.trim().eq_ignore_ascii_case("secret")
            || self.ui.as_ref().is_some_and(|u| u.secret)
    }
}

/// Execution policy for `agentic` and `hybrid` blocks.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FlowModelPolicy {
    /// Preferred agent role (`builder`, `reviewer`, `fast`, `reasoning`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_role: Option<String>,
    /// Model ID to avoid so Bridge routes to an opposite model family.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cross_model_from: Option<String>,
    /// Permission profile (`read_review_reply` or `worktree_edit`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_profile: Option<String>,
    /// Maximum model turns per invocation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_turns: Option<u32>,
    /// Soft cost cap in USD.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_cost_usd: Option<f64>,
    /// Execution timeout in seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
    /// Optional `SkillMode` injected into the turn (`build`, `review`, `plan`, `health_check`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skills_mode: Option<String>,
    /// Number of automatic JSON Schema repair retries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema_retries: Option<u32>,
}

/// Retry/backoff specification on a block or step.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlowRetryPolicy {
    /// Total attempts including the initial run (`1..=5`).
    #[serde(default = "default_attempt")]
    pub max_attempts: u32,
    /// Base backoff delay in seconds before exponential retry.
    #[serde(default)]
    pub backoff_secs: u64,
    /// Retryable error classes (`timeout`, `rate_limit`, `transient_io`, `schema_violation`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub retry_on: Vec<String>,
}

/// Provenance recorded when an `agentic` block is crystallized into a `deterministic` handler.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrystallizedProvenance {
    /// Prior agentic block ID.
    pub id: String,
    /// Prior agentic block version.
    pub version: String,
    /// RFC 3339 UTC timestamp of promotion.
    pub promoted_at: String,
    /// Historical run IDs verified as golden fixtures.
    #[serde(default)]
    pub golden_run_ids: Vec<String>,
}

/// Parsed Markdown sections from a Trigger or Action `.md` body.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockMarkdownSections {
    /// `## Purpose` section.
    #[serde(default)]
    pub purpose: String,
    /// `## Deterministic Binding` section.
    #[serde(default)]
    pub deterministic_binding: String,
    /// `## Execution Prompt` section.
    #[serde(default)]
    pub execution_prompt: String,
    /// `## Dry-Run Behavior` section.
    #[serde(default)]
    pub dry_run_behavior: String,
    /// `## Error Handling` section.
    #[serde(default)]
    pub error_handling: String,
    /// `## Examples` section.
    #[serde(default)]
    pub examples: String,
    /// Full raw Markdown body after frontmatter.
    #[serde(default)]
    pub raw_body: String,
}

/// Complete Trigger or Action block definition parsed from YAML frontmatter + Markdown.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlowBlockDefinition {
    /// Schema string (`bridge-flow-trigger/v1` or `bridge-flow-action/v1`).
    pub schema: String,
    /// Globally unique block ID (`<namespace>.<snake_name>`).
    pub id: String,
    /// `SemVer` version string.
    #[serde(default = "default_version")]
    pub version: String,
    /// Trigger or Action.
    pub kind: BlockKind,
    /// Human-readable display name.
    pub name: String,
    /// Concise description shown in library and to drafting agents.
    #[serde(default)]
    pub description: String,
    /// UI category.
    #[serde(default)]
    pub category: BlockCategory,
    /// Logical icon key.
    #[serde(default)]
    pub icon: String,
    /// Dark-mode accent hex.
    #[serde(default)]
    pub color: String,
    /// Execution tier.
    #[serde(default)]
    pub runtime: BlockRuntime,
    /// Handler URI (`builtin://...`, `mcp://...`, `shell://...`, `http://...`) or `None` for pure agentic.
    #[serde(default)]
    pub handler: Option<String>,
    /// Declared side-effect class.
    #[serde(default)]
    pub side_effects: SideEffects,
    /// Dry-run interception config.
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub dry_run: DryRunConfig,
    /// Typed input ports.
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub inputs: BTreeMap<String, FlowPortSpec>,
    /// Typed output ports.
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub outputs: BTreeMap<String, FlowPortSpec>,
    /// Optional LLM routing/budget policy (`hybrid` / `agentic`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_policy: Option<FlowModelPolicy>,
    /// Optional default retry policy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_policy: Option<FlowRetryPolicy>,
    /// Optional crystallization provenance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crystallized_from: Option<CrystallizedProvenance>,
    /// When `true`, lower-trust layers cannot shadow this security-critical block.
    #[serde(default)]
    pub sealed: bool,
    /// Optional searchable tags.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// Parsed Markdown body sections.
    #[serde(default)]
    pub sections: BlockMarkdownSections,
    /// Discovery layer that supplied this block.
    #[serde(default)]
    pub source: BlockLayer,
    /// Raw YAML+Markdown source text.
    #[serde(default)]
    pub markdown: String,
}

/// Concurrency settings for a [`FlowSpec`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlowConcurrencyConfig {
    /// Expression or template scoping concurrency (e.g. `"pr:{{trigger.pr.number}}"`).
    #[serde(default)]
    pub key: String,
    /// Overlap handling policy.
    #[serde(default)]
    pub policy: ConcurrencyPolicy,
    /// Maximum active concurrent runs.
    #[serde(default = "default_max_active")]
    pub max_active: u32,
}

impl Default for FlowConcurrencyConfig {
    fn default() -> Self {
        Self {
            key: String::new(),
            policy: ConcurrencyPolicy::Allow,
            max_active: DEFAULT_FLOW_MAX_ACTIVE,
        }
    }
}

/// Action taken when a Flow hits its daily run cap or daily USD cost cap.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BudgetExceededAction {
    /// Skip automated firing cleanly (default).
    #[default]
    Skip,
    /// Automatically disable/pause the Flow until an operator re-enables it.
    Pause,
    /// Record a failed run with `budget_exceeded` error.
    Fail,
}

impl BudgetExceededAction {
    /// Canonical lowercase storage/wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Skip => "skip",
            Self::Pause => "pause",
            Self::Fail => "fail",
        }
    }
}

impl fmt::Display for BudgetExceededAction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for BudgetExceededAction {
    type Err = BridgeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "skip" => Ok(Self::Skip),
            "pause" => Ok(Self::Pause),
            "fail" => Ok(Self::Fail),
            other => Err(BridgeError::InvalidInput(format!(
                "invalid budget exceeded action '{other}' (expected skip, pause, or fail)"
            ))),
        }
    }
}

/// Health classification of a Flow's current daily budget usage (`ok | warning | exceeded`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlowBudgetStatus {
    /// Under 80% of configured daily run and cost limits (or no limits set).
    #[default]
    Ok,
    /// At or above 80% (but below 100%) of a configured daily run or cost limit.
    Warning,
    /// At or above 100% of a configured daily run or cost limit.
    Exceeded,
}

impl FlowBudgetStatus {
    /// Canonical lowercase wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Warning => "warning",
            Self::Exceeded => "exceeded",
        }
    }
}

impl fmt::Display for FlowBudgetStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for FlowBudgetStatus {
    type Err = BridgeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "ok" => Ok(Self::Ok),
            "warning" => Ok(Self::Warning),
            "exceeded" => Ok(Self::Exceeded),
            other => Err(BridgeError::InvalidInput(format!(
                "invalid flow budget status '{other}' (expected ok, warning, or exceeded)"
            ))),
        }
    }
}

/// Per-Flow daily run/cost budget and cooldown policy view.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FlowBudgetPolicy {
    /// Optional maximum non-dry-run executions per UTC day.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_runs_per_day: Option<u32>,
    /// Optional maximum accumulated non-dry-run USD spend per UTC day.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_daily_cost_usd: Option<f64>,
    /// Optional minimum cooldown in seconds between consecutive automated runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cooldown_secs: Option<u64>,
    /// Enforcement action when a daily budget is exceeded (`skip | pause | fail`).
    #[serde(default)]
    pub on_budget_exceeded: BudgetExceededAction,
}

/// Live daily usage and cooldown telemetry hydrated onto [`FlowRecord`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FlowUsageSummary {
    /// Non-dry-run executions recorded in the current UTC day.
    #[serde(default)]
    pub runs_today: u32,
    /// Total USD spent across non-dry-run executions in the current UTC day.
    #[serde(default)]
    pub cost_today_usd: f64,
    /// RFC 3339 UTC timestamp of the most recent non-dry-run execution.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_at: Option<String>,
    /// Remaining cooldown window in seconds (`0` when ready to fire).
    #[serde(default)]
    pub cooldown_remaining_secs: u64,
    /// Computed budget health (`ok`, `warning` at >=80%, `exceeded` at >=100%).
    #[serde(default)]
    pub budget_status: FlowBudgetStatus,
}

impl FlowUsageSummary {
    /// Computes [`FlowBudgetStatus`] from raw UTC-day counters against `limits`
    /// (`warning` at >=80%, `exceeded` at >=100%).
    #[must_use]
    pub fn compute(
        runs_today: u32,
        cost_today_usd: f64,
        last_run_at: Option<String>,
        cooldown_remaining_secs: u64,
        limits: &FlowLimitsConfig,
    ) -> Self {
        let mut status = FlowBudgetStatus::Ok;
        if let Some(max_runs) = limits.max_runs_per_day
            && max_runs > 0
        {
            if runs_today >= max_runs {
                status = FlowBudgetStatus::Exceeded;
            } else if f64::from(runs_today) / f64::from(max_runs) >= 0.80 {
                status = FlowBudgetStatus::Warning;
            }
        }
        if let Some(max_cost) = limits.max_daily_cost_usd
            && max_cost > 0.0
        {
            if cost_today_usd >= max_cost {
                status = FlowBudgetStatus::Exceeded;
            } else if status != FlowBudgetStatus::Exceeded && cost_today_usd / max_cost >= 0.80 {
                status = FlowBudgetStatus::Warning;
            }
        }
        Self {
            runs_today,
            cost_today_usd,
            last_run_at,
            cooldown_remaining_secs,
            budget_status: status,
        }
    }
}

/// Alias matching design/frontend terminology for [`FlowLimitsConfig`].
pub type FlowLimits = FlowLimitsConfig;

/// Safety, loop-guard, daily budget, and cooldown bounds for a [`FlowSpec`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlowLimitsConfig {
    /// Max step transitions per run.
    #[serde(default = "default_max_steps_executed")]
    pub max_steps_executed: usize,
    /// Max wall-clock duration in seconds.
    #[serde(default = "default_max_duration_secs")]
    pub max_duration_secs: u64,
    /// Max nested subflow depth.
    #[serde(default = "default_max_subflow_depth")]
    pub max_subflow_depth: u32,
    /// Minimum seconds between automatic fires per scope key.
    #[serde(default = "default_cooldown_secs")]
    pub cooldown_secs: u64,
    /// Optional maximum non-dry-run executions per UTC day.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_runs_per_day: Option<u32>,
    /// Optional maximum non-dry-run USD cost per UTC day.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_daily_cost_usd: Option<f64>,
    /// Behavior when a daily budget limit is reached (`skip | pause | fail`, default `skip`).
    #[serde(default)]
    pub on_budget_exceeded: BudgetExceededAction,
}

impl Default for FlowLimitsConfig {
    fn default() -> Self {
        Self {
            max_steps_executed: DEFAULT_MAX_STEPS_EXECUTED,
            max_duration_secs: DEFAULT_MAX_DURATION_SECS,
            max_subflow_depth: DEFAULT_MAX_SUBFLOW_DEPTH,
            cooldown_secs: DEFAULT_FLOW_COOLDOWN_SECS,
            max_runs_per_day: None,
            max_daily_cost_usd: None,
            on_budget_exceeded: BudgetExceededAction::Skip,
        }
    }
}

impl FlowLimitsConfig {
    /// Projects the budget & cooldown fields into a [`FlowBudgetPolicy`].
    #[must_use]
    pub const fn budget_policy(&self) -> FlowBudgetPolicy {
        FlowBudgetPolicy {
            max_runs_per_day: self.max_runs_per_day,
            max_daily_cost_usd: self.max_daily_cost_usd,
            cooldown_secs: Some(self.cooldown_secs),
            on_budget_exceeded: self.on_budget_exceeded,
        }
    }
}

/// Trigger binding on a [`FlowSpec`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FlowTriggerSpec {
    /// Trigger block ID (e.g. `"github.pr_event"`, `"schedule.cron"`).
    #[serde(rename = "use", alias = "id", alias = "trigger_id")]
    pub use_block: String,
    /// Typed trigger configuration inputs.
    #[serde(
        rename = "with",
        alias = "config",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    pub with: BTreeMap<String, Value>,
}

/// One step node inside a [`FlowSpec`] tree (supports linear, `if_else`, `parallel`, `switch`,
/// `for_each`, and `try_catch` nesting).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FlowStepNode {
    /// Unique step ID within the Flow (e.g. `"fetch_pr"`, `"review"`).
    pub id: String,
    /// Human-readable card title.
    #[serde(default)]
    pub name: String,
    /// Action block ID (e.g. `"github.fetch_pr"`, `"logic.if_else"`).
    #[serde(rename = "use", alias = "action", alias = "block_id")]
    pub use_block: String,
    /// Raw step inputs (literal JSON values or `{{...}}` Magic Variable templates).
    #[serde(
        rename = "with",
        alias = "inputs",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    pub with: BTreeMap<String, Value>,
    /// Named child lanes (`then`/`else` for `logic.if_else`, or named concurrent lanes for `logic.parallel`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub branches: BTreeMap<String, Vec<Self>>,
    /// Case lanes for `logic.switch`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub cases: BTreeMap<String, Vec<Self>>,
    /// Default lane for `logic.switch`.
    #[serde(rename = "default", default, skip_serializing_if = "Vec::is_empty")]
    pub default_branch: Vec<Self>,
    /// Loop body lane for `logic.for_each`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub body: Vec<Self>,
    /// `try` lane for `logic.try_catch`.
    #[serde(rename = "try", default, skip_serializing_if = "Vec::is_empty")]
    pub try_steps: Vec<Self>,
    /// `catch` lane for `logic.try_catch` (including compensation/rollback steps).
    #[serde(rename = "catch", default, skip_serializing_if = "Vec::is_empty")]
    pub catch_steps: Vec<Self>,
    /// `finally` cleanup lane for `logic.try_catch`.
    #[serde(rename = "finally", default, skip_serializing_if = "Vec::is_empty")]
    pub finally_steps: Vec<Self>,
    /// Optional per-step retry policy override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_policy: Option<FlowRetryPolicy>,
    /// Optional per-step Dry Run mode override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dry_run_override: Option<DryRunMode>,
    /// Optional inline predicate guard; when false the step transitions to `skipped`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<String>,
}

/// Complete executable Flow specification (`schema: bridge-flow/v1`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlowSpec {
    /// Schema identifier (`bridge-flow/v1`).
    #[serde(default = "default_flow_schema")]
    pub schema: String,
    /// Stable Flow slug or ID (e.g. `"pr-guardian"`).
    pub id: String,
    /// `SemVer` version string.
    #[serde(default = "default_version")]
    pub version: String,
    /// Display name.
    pub name: String,
    /// Concise explanation of what this Flow automates.
    #[serde(default)]
    pub description: String,
    /// Optional owning project slug (`None` on global built-in templates).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_slug: Option<String>,
    /// Whether automatic triggers are armed.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Built-in, user-authored, or legacy autopilot projection.
    #[serde(default, alias = "origin")]
    pub source: FlowSource,
    /// Built-in catalog ID when this flow originated from or overrides a built-in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub builtin_id: Option<String>,
    /// Display category badge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<BlockCategory>,
    /// Optional language toolchain association (for ported maintenance autopilot built-ins).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub toolchain: Option<ToolchainPreset>,
    /// Searchable tags.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// Concurrency configuration.
    #[serde(default)]
    pub concurrency: FlowConcurrencyConfig,
    /// Loop-guard & execution limits.
    #[serde(default)]
    pub limits: FlowLimitsConfig,
    /// Trigger binding.
    pub trigger: FlowTriggerSpec,
    /// Ordered top-level steps.
    #[serde(default)]
    pub steps: Vec<FlowStepNode>,
}

/// Severity of a static validation diagnostic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticSeverity {
    /// Blocks Publish / live Run.
    Error,
    /// Advisory warning shown on the canvas.
    Warning,
}

/// One static validation diagnostic produced by [`crate::flow::validate_flow_spec`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlowValidationDiagnostic {
    /// Machine-readable diagnostic code (e.g. `E_UNRESOLVED_UPSTREAM_REF`, `E_SECRET_LEAK`).
    pub code: String,
    /// Error or Warning.
    pub severity: DiagnosticSeverity,
    /// Offending step ID (`None` for flow-level or trigger-level issues).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_id: Option<String>,
    /// Offending input port key, when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
    /// Human-readable actionable explanation.
    pub message: String,
}

/// Aggregated validation result for a [`FlowSpec`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlowValidationReport {
    /// `true` when zero `Error`-severity diagnostics exist.
    pub valid: bool,
    /// Ordered list of errors and warnings.
    #[serde(default)]
    pub diagnostics: Vec<FlowValidationDiagnostic>,
}

/// Persisted Flow record stored in `flows` and returned by API/MCP.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlowRecord {
    /// Unique Flow ID.
    pub id: String,
    /// Owning project slug.
    pub project_slug: String,
    /// Display name.
    pub name: String,
    /// Concise description.
    #[serde(default)]
    pub description: String,
    /// Canonical YAML representation.
    pub spec_yaml: String,
    /// Parsed structured specification.
    pub spec: FlowSpec,
    /// Origin (`builtin`, `user`, `legacy_autopilot`).
    pub source: FlowSource,
    /// Associated built-in Flow ID when derived from or overriding a built-in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub builtin_id: Option<String>,
    /// Whether triggers are currently enabled.
    pub enabled: bool,
    /// Primary trigger block ID (e.g. `"github.pr_event"`).
    pub trigger_kind: String,
    /// Creator actor ID.
    pub created_by: String,
    /// Most recent run ID, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_id: Option<String>,
    /// Most recent run state, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_state: Option<FlowRunState>,
    /// RFC 3339 UTC timestamp of most recent run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_at: Option<String>,
    /// Total recorded run count.
    #[serde(default)]
    pub run_count: u64,
    /// Hydrated UTC-day run/cost usage & cooldown summary (populated by store/API).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<FlowUsageSummary>,
    /// RFC 3339 UTC creation timestamp.
    pub created_at: String,
    /// RFC 3339 UTC last modification timestamp.
    pub updated_at: String,
}

/// Input payload for creating or updating a [`FlowRecord`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UpsertFlowInput {
    /// Explicit Flow ID (optional; defaults to `spec.id` or a fresh UUID).
    #[serde(default)]
    pub id: Option<String>,
    /// Owning project slug.
    pub project_slug: String,
    /// Display name (defaults to `spec.name`).
    #[serde(default)]
    pub name: Option<String>,
    /// Description (defaults to `spec.description`).
    #[serde(default)]
    pub description: Option<String>,
    /// Raw YAML source (auto-rendered from `spec` when omitted).
    #[serde(default)]
    pub spec_yaml: Option<String>,
    /// Structured Flow specification.
    pub spec: FlowSpec,
    /// Origin (`builtin`, `user`, `legacy_autopilot`).
    #[serde(default)]
    pub source: FlowSource,
    /// Optional built-in ID.
    #[serde(default)]
    pub builtin_id: Option<String>,
    /// Enabled flag (defaults to `spec.enabled`).
    #[serde(default)]
    pub enabled: Option<bool>,
    /// Actor performing the upsert.
    pub created_by: String,
}

/// Stored custom Trigger or Action block row in `flow_blocks`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StoredFlowBlock {
    /// Canonical block ID (`<namespace>.<snake_name>`).
    pub id: String,
    /// Owning project slug (or `__hub__` for Hub-global blocks).
    pub project_slug: String,
    /// Trigger or Action.
    pub kind: BlockKind,
    /// `SemVer` version.
    pub version: String,
    /// Raw YAML+Markdown definition text.
    pub markdown: String,
    /// Parsed structured definition.
    pub definition: FlowBlockDefinition,
    /// Discovery layer (`project_db`, `workspace`, `user`, `plugin`, `builtin`, `draft`).
    pub source: BlockLayer,
    /// RFC 3339 UTC creation timestamp.
    pub created_at: String,
    /// RFC 3339 UTC last update timestamp.
    pub updated_at: String,
}

/// Input payload for upserting a custom YAML+Markdown block in `flow_blocks`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UpsertFlowBlockInput {
    /// Owning project slug (or `__hub__`).
    pub project_slug: String,
    /// Complete YAML+Markdown block text.
    pub markdown: String,
    /// Parsed definition (validated by caller or store).
    pub definition: FlowBlockDefinition,
    /// Discovery layer (defaults to `BlockLayer::ProjectDb`).
    #[serde(default)]
    pub source: Option<BlockLayer>,
}

/// Draft-scoped custom block synthesized during conversational Flow drafting.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DraftBlockEntry {
    /// Block ID (e.g. `"custom.playwright_flake_detector"`).
    pub block_id: String,
    /// Raw YAML+Markdown source.
    pub markdown: String,
    /// Parsed and validated block definition.
    pub definition: FlowBlockDefinition,
    /// Destination when the draft is published.
    #[serde(default)]
    pub promote_target: DraftBlockPromoteTarget,
}

/// Structural diff summary recorded on each [`FlowDraft`] revision bump.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlowDraftPatchSummary {
    /// Previous revision number.
    pub from_revision: u64,
    /// New revision number.
    pub to_revision: u64,
    /// Human canvas edit vs. authoring agent vs. system.
    pub actor_kind: DraftActorKind,
    /// Actor handle (user or agent ID).
    pub actor_id: String,
    /// Step IDs added in this patch.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub added_steps: Vec<String>,
    /// Step IDs modified in this patch.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub updated_steps: Vec<String>,
    /// Step IDs removed in this patch.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removed_steps: Vec<String>,
    /// Step IDs reordered or moved across lanes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub moved_steps: Vec<String>,
    /// Draft-scoped custom block IDs created or updated.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub synthesized_blocks: Vec<String>,
    /// Whether trigger or top-level metadata changed.
    #[serde(default)]
    pub trigger_or_meta_changed: bool,
    /// Compact human-readable delta summary.
    pub summary_line: String,
}

/// Persisted conversational Flow drafting session (`flow_drafts`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlowDraft {
    /// Unique draft ID (`draft-<uuid>`).
    pub id: String,
    /// Owning project slug.
    pub project_slug: String,
    /// Existing published Flow ID if editing, or `None` for a new Flow.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flow_id: Option<String>,
    /// Monotonically increasing optimistic concurrency revision (`1, 2, 3...`).
    pub revision: u64,
    /// Current draft lifecycle status.
    pub status: FlowDraftStatus,
    /// Linked Bridge `ForumThread` ID (`category: "flows"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    /// Assigned authoring agent handle (e.g. `"claude-code"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assigned_agent_id: Option<String>,
    /// Current working Flow specification.
    pub spec: FlowSpec,
    /// Ephemeral custom blocks synthesized in `draft://<id>` scope.
    #[serde(default)]
    pub draft_blocks: Vec<DraftBlockEntry>,
    /// Latest live validation report.
    #[serde(default)]
    pub validation: FlowValidationReport,
    /// Most recent patch summary driving canvas diff badges.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_patch: Option<FlowDraftPatchSummary>,
    /// Actor who started the draft.
    #[serde(default)]
    pub created_by: String,
    /// RFC 3339 UTC creation timestamp.
    pub created_at: String,
    /// RFC 3339 UTC last modification timestamp.
    pub updated_at: String,
}

/// Input payload for creating a [`FlowDraft`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CreateFlowDraftInput {
    /// Owning project slug.
    pub project_slug: String,
    /// Existing Flow ID if editing an existing Flow.
    #[serde(default)]
    pub flow_id: Option<String>,
    /// Linked Bridge thread ID (may also be attached later via `set_flow_draft_thread_id`).
    #[serde(default)]
    pub thread_id: Option<String>,
    /// Assigned authoring agent handle.
    #[serde(default)]
    pub assigned_agent_id: Option<String>,
    /// Initial working Flow specification.
    pub spec: FlowSpec,
    /// Initial draft-scoped custom blocks.
    #[serde(default)]
    pub draft_blocks: Vec<DraftBlockEntry>,
    /// Creator actor ID.
    pub created_by: String,
}

/// One intercepted planned mutation produced during Dry Run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MutationPlanItem {
    /// Step ID whose side effect was intercepted.
    pub step_id: String,
    /// Action block ID (e.g. `"github.post_review"`).
    pub action_id: String,
    /// Declared side-effect level.
    pub side_effects: SideEffects,
    /// Dry-run interception mode applied.
    pub dry_run_mode: DryRunMode,
    /// Target resource label (e.g. `"github:zane/bridge#142"`).
    #[serde(default)]
    pub target: String,
    /// Human-readable summary of the prevented mutation.
    pub summary: String,
    /// Optional structured preview payload (secret-redacted).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload_preview: Option<Value>,
}

/// Structured step or run error payload.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlowErrorInfo {
    /// Lowercase `snake_case` machine error code (`timeout`, `schema_violation`, `invalid_input`, etc.).
    pub code: String,
    /// Secret-redacted human-readable diagnostic message.
    pub message: String,
    /// Step ID where the error originated, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_id: Option<String>,
    /// Whether retrying could succeed.
    #[serde(default)]
    pub retryable: bool,
    /// Optional structured diagnostic details (e.g. schema validation errors).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
}

/// Persisted execution record for one live or dry-run Flow invocation (`flow_runs`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlowRun {
    /// Unique run ID (`frun-<uuid>`).
    pub id: String,
    /// Executed Flow ID (or draft ID during draft dry-run).
    pub flow_id: String,
    /// Owning project slug.
    pub project_slug: String,
    /// Current lifecycle state.
    #[serde(alias = "state")]
    pub status: FlowRunState,
    /// `true` when executed in Dry Run mode.
    pub is_dry_run: bool,
    /// Deduplication / triggering event reference.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger_event_id: Option<String>,
    /// Secret-redacted typed trigger output payload.
    #[serde(default)]
    pub trigger_payload: Value,
    /// Intercepted mutations collected during Dry Run.
    #[serde(default)]
    pub mutation_plan: Vec<MutationPlanItem>,
    /// RFC 3339 UTC start timestamp.
    pub started_at: String,
    /// RFC 3339 UTC completion timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
    /// Wall-clock duration in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// Accumulated LLM tokens across agentic/hybrid steps.
    #[serde(default)]
    pub total_tokens: u64,
    /// Accumulated estimated cost in USD across agentic/hybrid steps.
    #[serde(default)]
    pub cost_usd: f64,
    /// Failing step ID when `status == FlowRunState::Failed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed_step_id: Option<String>,
    /// Structured terminal error, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<FlowErrorInfo>,
    /// Parent run ID when spawned via Replay / Fork or subflow call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_run_id: Option<String>,
    /// Step ID from which this run was forked/replayed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forked_from_step_id: Option<String>,
    /// Linked Bridge debug thread created by "Debug with Agent".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub debug_thread_id: Option<String>,
    /// Pending Bridge `ApprovalRequest` ID when `status == FlowRunState::WaitingApproval`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_id: Option<String>,
    /// Actor or trigger that initiated this run.
    #[serde(default)]
    pub started_by: String,
}

/// Input payload for creating a [`FlowRun`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CreateFlowRunInput {
    /// Optional explicit run ID (defaults to `frun-<uuid>`).
    #[serde(default)]
    pub id: Option<String>,
    /// Flow ID.
    pub flow_id: String,
    /// Owning project slug.
    pub project_slug: String,
    /// Initial state (defaults to `FlowRunState::Queued`).
    #[serde(default)]
    pub status: FlowRunState,
    /// Dry-run flag.
    #[serde(default)]
    pub is_dry_run: bool,
    /// Trigger dedup reference.
    #[serde(default)]
    pub trigger_event_id: Option<String>,
    /// Trigger payload (redacted on insert).
    #[serde(default)]
    pub trigger_payload: Value,
    /// Optional parent run ID for replays/forks.
    #[serde(default)]
    pub parent_run_id: Option<String>,
    /// Optional forked step ID.
    #[serde(default)]
    pub forked_from_step_id: Option<String>,
    /// Initiating actor or system ID.
    #[serde(default)]
    pub started_by: String,
}

/// Partial update payload for an existing [`FlowRun`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UpdateFlowRunInput {
    /// Updated run status.
    #[serde(default)]
    pub status: Option<FlowRunState>,
    /// Updated mutation plan.
    #[serde(default)]
    pub mutation_plan: Option<Vec<MutationPlanItem>>,
    /// Completion timestamp.
    #[serde(default)]
    pub finished_at: Option<String>,
    /// Elapsed wall-clock milliseconds.
    #[serde(default)]
    pub duration_ms: Option<u64>,
    /// Total tokens consumed.
    #[serde(default)]
    pub total_tokens: Option<u64>,
    /// Total cost in USD.
    #[serde(default)]
    pub cost_usd: Option<f64>,
    /// Failed step ID (`Some(None)` clears).
    #[serde(default)]
    pub failed_step_id: Option<Option<String>>,
    /// Structured error (`Some(None)` clears).
    #[serde(default)]
    pub error: Option<Option<FlowErrorInfo>>,
    /// Linked debug thread ID (`Some(None)` clears).
    #[serde(default)]
    pub debug_thread_id: Option<Option<String>>,
    /// Linked approval ID (`Some(None)` clears).
    #[serde(default)]
    pub approval_id: Option<Option<String>>,
}

/// Filter parameters for listing [`FlowRun`] rows.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlowRunFilter {
    /// Restrict to a specific project slug.
    #[serde(default)]
    pub project_slug: Option<String>,
    /// Restrict to a specific Flow ID.
    #[serde(default)]
    pub flow_id: Option<String>,
    /// Restrict to a specific lifecycle status.
    #[serde(default)]
    pub status: Option<FlowRunState>,
    /// Restrict to live (`Some(false)`) or dry runs (`Some(true)`).
    #[serde(default)]
    pub is_dry_run: Option<bool>,
    /// Maximum rows to return (default 50, max 200).
    #[serde(default)]
    pub limit: Option<usize>,
}

/// One append-only step execution event in `flow_step_events` (powers Replay Stepper & Value Inspector).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlowStepEvent {
    /// Unique event ID.
    pub id: String,
    /// Owning [`FlowRun`] ID.
    pub run_id: String,
    /// 1-based monotonic sequence number within `run_id`.
    pub seq: i64,
    /// Step node ID.
    pub step_id: String,
    /// Action block ID.
    pub block_id: String,
    /// Step lifecycle state at this event.
    pub state: StepState,
    /// 1-based retry attempt counter.
    #[serde(default = "default_attempt")]
    pub attempt: u32,
    /// Unexpanded `{{...}}` template inputs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_inputs: Option<Value>,
    /// Resolved, typed, secret-redacted inputs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_inputs: Option<Value>,
    /// Validated, secret-redacted step output.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<Value>,
    /// Execution trace (command argv/stdout, HTTP log, or agent prompt/tool calls).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace: Option<Value>,
    /// Structured error payload when `state == StepState::Failed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<FlowErrorInfo>,
    /// Names of secret fields or tokens redacted before persistence.
    #[serde(default)]
    pub redacted_secrets: Vec<String>,
    /// Step execution duration in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// Tokens consumed by this step.
    #[serde(default)]
    pub tokens_used: u64,
    /// Cost in USD incurred by this step.
    #[serde(default)]
    pub cost_usd: f64,
    /// Nested child [`FlowRun`] ID spawned when this step is a `logic.call_flow` sub-flow invocation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_run_id: Option<String>,
    /// RFC 3339 UTC timestamp.
    pub created_at: String,
}

/// Input payload for appending one [`FlowStepEvent`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AppendFlowStepEventInput {
    /// Owning run ID.
    pub run_id: String,
    /// Optional explicit sequence number (auto-assigned `MAX(seq) + 1` when `None`).
    #[serde(default)]
    pub seq: Option<i64>,
    /// Step node ID.
    pub step_id: String,
    /// Action block ID.
    pub block_id: String,
    /// Step state.
    pub state: StepState,
    /// 1-based attempt number.
    #[serde(default = "default_attempt")]
    pub attempt: u32,
    /// Raw template inputs.
    #[serde(default)]
    pub raw_inputs: Option<Value>,
    /// Resolved inputs (redacted before storage).
    #[serde(default)]
    pub resolved_inputs: Option<Value>,
    /// Typed outputs (redacted before storage).
    #[serde(default)]
    pub output: Option<Value>,
    /// Execution trace (redacted before storage).
    #[serde(default)]
    pub trace: Option<Value>,
    /// Structured error payload (redacted before storage).
    #[serde(default)]
    pub error: Option<FlowErrorInfo>,
    /// Secret keys known to have been scrubbed.
    #[serde(default)]
    pub redacted_secrets: Vec<String>,
    /// Elapsed milliseconds.
    #[serde(default)]
    pub duration_ms: Option<u64>,
    /// Tokens used.
    #[serde(default)]
    pub tokens_used: u64,
    /// Estimated USD cost.
    #[serde(default)]
    pub cost_usd: f64,
    /// Optional nested child [`FlowRun`] ID spawned by `logic.call_flow`.
    #[serde(default)]
    pub child_run_id: Option<String>,
}

/// Full run record paired with its ordered append-only step event log.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlowRunWithEvents {
    /// Flow run metadata.
    pub run: FlowRun,
    /// Chronologically ordered step events (`seq ASC`).
    pub events: Vec<FlowStepEvent>,
}

/// Durable trigger cursor, schedule state, and deduplication row (`flow_trigger_state`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FlowTriggerState {
    /// Owning Flow ID.
    pub flow_id: String,
    /// Trigger state key (e.g. `"cron"`, `"webhook"`, `"pr:item-1"`, `"wait:<run_id>:<step_id>"`).
    pub trigger_key: String,
    /// Arbitrary JSON cursor payload.
    #[serde(default)]
    pub cursor: Value,
    /// RFC 3339 UTC timestamp of last fire.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_fired_at: Option<String>,
    /// RFC 3339 UTC timestamp of next scheduled fire.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_fire_at: Option<String>,
    /// Most recent deduplication reference.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dedupe_key: Option<String>,
}

/// Historical real trigger payload surfaced for **"Dry Run with Last Real Event"**.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlowLastTriggerEvent {
    /// Source historical non-dry-run [`FlowRun`] ID.
    pub run_id: String,
    /// Source Flow ID that received this event.
    pub flow_id: String,
    /// Trigger block ID (e.g. `"github.pr_event"`).
    pub trigger_id: String,
    /// RFC 3339 UTC timestamp when the original event fired.
    pub fired_at: String,
    /// Secret-redacted typed trigger payload.
    pub payload: Value,
}

/// One structured live trace entry appended to a step's `trace` array and broadcast over SSE.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FlowStepTraceEntry {
    /// Entry category (`tool_call`, `schema_validation`, `schema_retry`, `command`, `http`, `info`, `error`).
    pub kind: String,
    /// RFC 3339 UTC timestamp.
    #[serde(default)]
    pub timestamp: String,
    /// Concise human-readable summary line.
    #[serde(default)]
    pub summary: String,
    /// Optional structured metadata payload (secret-redacted).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<Value>,
    /// Optional 1-based attempt counter (e.g. attempt 2 on `schema_retry`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt: Option<u32>,
}

/// Badge counts surfaced on the **Flows** bottom tab (`needsYou.flows`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlowNeedsYouCounts {
    /// Active runs currently paused in `waiting_approval`.
    pub waiting_approval: u64,
    /// Recent failed runs on enabled Flows requiring attention.
    pub failed_runs: u64,
    /// Combined badge total (`waiting_approval + failed_runs`).
    pub total: u64,
}

/// Secret-redacted diagnostic bundle assembled for the first-class **"Debug with Agent"** action.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlowDebugContext {
    /// Failed (or inspected) run record.
    pub run: FlowRun,
    /// Flow display name.
    pub flow_name: String,
    /// Canonical `bridge-flow/v1` YAML of the executed Flow.
    pub flow_spec_yaml: String,
    /// Target step ID being diagnosed.
    pub failed_step_id: String,
    /// Step definition node from the Flow spec, if found.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed_step_spec: Option<FlowStepNode>,
    /// Action block ID of the failing step.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed_block_id: Option<String>,
    /// Underlying YAML+Markdown block definition, if available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed_block_markdown: Option<String>,
    /// Latest step event for `failed_step_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed_event: Option<FlowStepEvent>,
    /// Redacted outputs from upstream completed steps (`step_id -> output`).
    #[serde(default)]
    pub upstream_outputs: BTreeMap<String, Value>,
    /// Ordered step events leading up to and including the failure.
    #[serde(default)]
    pub all_events: Vec<FlowStepEvent>,
    /// Count of redacted secrets across included events.
    #[serde(default)]
    pub redacted_secrets_count: usize,
}

impl FlowDebugContext {
    /// Renders a structured, secret-redacted diagnostic prompt suitable for posting to a Bridge
    /// debug thread (`category: "flows"`, tag `"flow-debug"`) to wake an agent.
    #[must_use]
    pub fn format_diagnostic_prompt(&self, agent_id: Option<&str>) -> String {
        use std::fmt::Write as _;

        let mut out = String::new();
        if let Some(agent) = agent_id.map(str::trim).filter(|a| !a.is_empty()) {
            let clean = agent.trim_start_matches('@');
            let _ = writeln!(
                out,
                "@{clean} Please diagnose this failed Bridge Flow run and propose a concrete fix."
            );
        } else {
            let _ = writeln!(
                out,
                "Please diagnose this failed Bridge Flow run and propose a concrete fix."
            );
        }
        let _ = writeln!(out);
        let _ = writeln!(out, "## Failed Run Summary");
        let _ = writeln!(
            out,
            "- **Flow:** `{}` ({})",
            self.flow_name, self.run.flow_id
        );
        let _ = writeln!(out, "- **Run ID:** `{}`", self.run.id);
        let _ = writeln!(
            out,
            "- **Status:** `{}` (dry_run={})",
            self.run.status, self.run.is_dry_run
        );
        let _ = writeln!(out, "- **Failed Step:** `{}`", self.failed_step_id);
        if let Some(ref block_id) = self.failed_block_id {
            let _ = writeln!(out, "- **Block:** `{block_id}`");
        }
        if let Some(ref err) = self.run.error {
            let _ = writeln!(out, "- **Error (`{}`):** {}", err.code, err.message);
        } else if let Some(ref ev) = self.failed_event
            && let Some(ref err) = ev.error
        {
            let _ = writeln!(out, "- **Error (`{}`):** {}", err.code, err.message);
        }
        if self.redacted_secrets_count > 0 {
            let _ = writeln!(
                out,
                "- **Secrets Redacted:** {} secret values masked before posting",
                self.redacted_secrets_count
            );
        }

        if let Some(ref ev) = self.failed_event {
            if let Some(ref raw) = ev.raw_inputs {
                append_json_section(&mut out, "Raw Step Expressions", raw);
            }
            if let Some(ref resolved) = ev.resolved_inputs {
                append_json_section(&mut out, "Resolved Inputs (Redacted)", resolved);
            }
            if let Some(ref trace) = ev.trace {
                append_json_section(&mut out, "Execution Trace", trace);
            }
        }

        if !self.upstream_outputs.is_empty() {
            let val = Value::Object(
                self.upstream_outputs
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect(),
            );
            append_json_section(&mut out, "Upstream Step Outputs", &val);
        }

        if !self.flow_spec_yaml.trim().is_empty() {
            let _ = writeln!(out, "\n### Flow Definition (`bridge-flow/v1`)");
            let _ = writeln!(out, "```yaml\n{}\n```", self.flow_spec_yaml.trim());
        }

        let _ = writeln!(out, "\n### Suggested Next Actions");
        let _ = writeln!(
            out,
            "1. Inspect the failure with `bridge_flow_run_inspect` or the context above."
        );
        let _ = writeln!(
            out,
            "2. To send a one-tap Fix Proposal Card back to the user in this thread, call `bridge_flow_fix_propose` with concrete `FlowPatchOp` fixes."
        );
        let _ = writeln!(
            out,
            "3. Or open a draft with `bridge_flow_draft_create` / `bridge_flow_draft_patch`, test via `bridge_flow_draft_dry_run`, replay from `{}` via `bridge_flow_run_replay`, or open a code fix PR if the underlying repository code is broken.",
            self.failed_step_id
        );
        crate::redact_secrets(&out)
    }
}

/// Lifecycle state of an agent-authored closed-loop [`FlowFixProposal`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlowFixProposalStatus {
    /// Proposal created and awaiting operator review or dry-run verification.
    #[default]
    Proposed,
    /// Candidate patch passed Dry Run against the failed run's real trigger payload.
    DryRunPassed,
    /// Candidate patch failed Dry Run against the failed run's real trigger payload.
    DryRunFailed,
    /// Candidate patch was applied to the Flow and replayed from the failed step.
    Applied,
    /// Proposal was dismissed without applying.
    Dismissed,
}

impl FlowFixProposalStatus {
    /// Canonical lowercase storage/wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Proposed => "proposed",
            Self::DryRunPassed => "dry_run_passed",
            Self::DryRunFailed => "dry_run_failed",
            Self::Applied => "applied",
            Self::Dismissed => "dismissed",
        }
    }
}

impl fmt::Display for FlowFixProposalStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for FlowFixProposalStatus {
    type Err = BridgeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "proposed" => Ok(Self::Proposed),
            "dry_run_passed" => Ok(Self::DryRunPassed),
            "dry_run_failed" => Ok(Self::DryRunFailed),
            "applied" => Ok(Self::Applied),
            "dismissed" => Ok(Self::Dismissed),
            other => Err(BridgeError::InvalidInput(format!(
                "invalid flow fix proposal status '{other}'"
            ))),
        }
    }
}

/// Closed-loop agent-authored Flow fix proposal attached to a failed [`FlowRun`] and rendered as
/// a one-tap Fix Proposal Card inside the linked Bridge debug thread (`flow_fix_proposals`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlowFixProposal {
    /// Unique proposal ID (`fprop-<uuid>`).
    pub id: String,
    /// Owning project slug.
    pub project_slug: String,
    /// Target Flow ID to patch.
    pub flow_id: String,
    /// Failed [`FlowRun`] ID that triggered this diagnosis.
    pub run_id: String,
    /// Linked Bridge debug `ForumThread` ID, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    /// Failing step ID targeted by this proposal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed_step_id: Option<String>,
    /// Short human-readable title (e.g. `"Increase diff blast radius & guard lockfiles"`).
    pub title: String,
    /// Concise root-cause diagnosis explaining why the run failed and what the patch changes.
    #[serde(default)]
    pub diagnosis: String,
    /// Structured [`super::FlowPatchOp`] list to apply to the Flow.
    #[serde(default)]
    pub ops: Vec<super::patch::FlowPatchOp>,
    /// Current lifecycle state.
    #[serde(default)]
    pub status: FlowFixProposalStatus,
    /// Most recent Dry Run ID executed against the failed run's real trigger event.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dry_run_id: Option<String>,
    /// Concise summary of the latest dry-run verification result.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dry_run_summary: Option<String>,
    /// Replayed live [`FlowRun`] ID created when the operator tapped **Apply & Replay**.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied_run_id: Option<String>,
    /// Agent or operator handle that authored this proposal.
    #[serde(default)]
    pub created_by: String,
    /// RFC 3339 UTC creation timestamp.
    pub created_at: String,
    /// RFC 3339 UTC last modification timestamp.
    pub updated_at: String,
}

/// Input payload for creating a [`FlowFixProposal`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CreateFlowFixProposalInput {
    /// Optional explicit proposal ID (defaults to `fprop-<uuid>`).
    #[serde(default)]
    pub id: Option<String>,
    /// Owning project slug.
    pub project_slug: String,
    /// Target Flow ID.
    pub flow_id: String,
    /// Originating failed run ID.
    pub run_id: String,
    /// Linked debug thread ID.
    #[serde(default)]
    pub thread_id: Option<String>,
    /// Target failed step ID.
    #[serde(default)]
    pub failed_step_id: Option<String>,
    /// Short proposal title.
    pub title: String,
    /// Root-cause diagnosis.
    #[serde(default)]
    pub diagnosis: String,
    /// Structured patch operations to apply.
    #[serde(default)]
    pub ops: Vec<super::patch::FlowPatchOp>,
    /// Authoring agent or user ID.
    #[serde(default)]
    pub created_by: String,
}

/// Partial update payload for an existing [`FlowFixProposal`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[allow(clippy::option_option)]
pub struct UpdateFlowFixProposalInput {
    /// Updated lifecycle status.
    #[serde(default)]
    pub status: Option<FlowFixProposalStatus>,
    /// Updated dry-run verification run ID (`Some(None)` clears).
    #[serde(default)]
    pub dry_run_id: Option<Option<String>>,
    /// Updated dry-run summary (`Some(None)` clears).
    #[serde(default)]
    pub dry_run_summary: Option<Option<String>>,
    /// Updated applied/replayed run ID (`Some(None)` clears).
    #[serde(default)]
    pub applied_run_id: Option<Option<String>>,
}

/// Formats a secret-redacted inline HTML comment marker (`<!-- bridge-flow-proposal:{...} -->`)
/// embedding `proposal` as compact JSON for rendering by Bridge's Fix Proposal Card UI.
///
/// Any literal `-->` inside string fields is escaped as `--\u003e` (valid JSON) so the comment
/// delimiter can never terminate early.
#[must_use]
pub fn format_fix_proposal_marker(proposal: &FlowFixProposal) -> String {
    let raw_val = serde_json::to_value(proposal).unwrap_or(Value::Null);
    let mut redacted_keys = Vec::new();
    let redacted = redact_json_value(&raw_val, &mut redacted_keys);
    let json_text = serde_json::to_string(&redacted).unwrap_or_else(|_| "{}".to_string());
    let safe_json = json_text.replace("-->", r"--\u003e");
    format!("{FLOW_FIX_PROPOSAL_MARKER_PREFIX}{safe_json}{FLOW_FIX_PROPOSAL_MARKER_SUFFIX}")
}

/// Extracts any embedded [`FlowFixProposal`] JSON markers from a Bridge thread message body.
#[must_use]
pub fn extract_fix_proposal_markers(body: &str) -> Vec<FlowFixProposal> {
    let mut out = Vec::new();
    let mut rest = body;
    while let Some(start) = rest.find(FLOW_FIX_PROPOSAL_MARKER_PREFIX) {
        let after_prefix = &rest[start + FLOW_FIX_PROPOSAL_MARKER_PREFIX.len()..];
        let Some(end) = after_prefix.find(FLOW_FIX_PROPOSAL_MARKER_SUFFIX) else {
            break;
        };
        let payload = after_prefix[..end].trim();
        if let Ok(parsed) = serde_json::from_str::<FlowFixProposal>(payload) {
            out.push(parsed);
        }
        rest = &after_prefix[end + FLOW_FIX_PROPOSAL_MARKER_SUFFIX.len()..];
    }
    out
}

fn append_json_section(out: &mut String, heading: &str, value: &Value) {
    use std::fmt::Write as _;

    let _ = writeln!(out, "\n### {heading}");
    let _ = writeln!(
        out,
        "```json\n{}\n```",
        serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string())
    );
}

/// Recursively runs [`crate::redact_secrets`] across all string values in a JSON tree,
/// returning the redacted value and any detected secret key paths.
#[must_use]
pub fn redact_json_value(value: &Value, secret_keys_out: &mut Vec<String>) -> Value {
    redact_json_value_inner(value, "", secret_keys_out)
}

fn redact_json_value_inner(value: &Value, path: &str, secret_keys_out: &mut Vec<String>) -> Value {
    match value {
        Value::String(s) => {
            let redacted = crate::redact_secrets(s);
            if redacted != *s && !path.is_empty() && !secret_keys_out.iter().any(|k| k == path) {
                secret_keys_out.push(path.to_string());
            }
            Value::String(redacted)
        }
        Value::Array(items) => Value::Array(
            items
                .iter()
                .enumerate()
                .map(|(idx, item)| {
                    let child_path = if path.is_empty() {
                        format!("[{idx}]")
                    } else {
                        format!("{path}[{idx}]")
                    };
                    redact_json_value_inner(item, &child_path, secret_keys_out)
                })
                .collect(),
        ),
        Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len());
            for (k, v) in map {
                let child_path = if path.is_empty() {
                    k.clone()
                } else {
                    format!("{path}.{k}")
                };
                if looks_like_secret_field_name(k) {
                    if v.is_null() {
                        out.insert(k.clone(), Value::Null);
                    } else {
                        if !secret_keys_out
                            .iter()
                            .any(|existing| existing == &child_path)
                        {
                            secret_keys_out.push(child_path);
                        }
                        out.insert(k.clone(), Value::String("***".to_string()));
                    }
                } else {
                    out.insert(
                        k.clone(),
                        redact_json_value_inner(v, &child_path, secret_keys_out),
                    );
                }
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

fn looks_like_secret_field_name(key: &str) -> bool {
    let lower = key.trim().to_ascii_lowercase().replace('-', "_");
    matches!(
        lower.as_str(),
        "secret"
            | "webhook_secret"
            | "api_key"
            | "apikey"
            | "token"
            | "access_token"
            | "auth_token"
            | "password"
            | "passwd"
            | "private_key"
            | "authorization"
    ) || lower.ends_with("_secret")
        || lower.ends_with("_token")
        || lower.ends_with("_api_key")
        || lower.ends_with("_password")
}
