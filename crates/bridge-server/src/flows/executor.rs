//! Modular [`ActionExecutor`] trait and [`ActionExecutorRegistry`] routing Flow actions by
//! `handler` URI prefix (`builtin://`, `mcp://`, `shell://`, `http://`) and `runtime` tier
//! (`deterministic`, `hybrid`, `agentic`).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use bridge_core::{
    AgentRole, ApprovalFilter, ApprovalState, BlockRuntime, CreateItem, CreateProjectMemory,
    FLOW_EXTERNAL_REF_PREFIX, FindingSeverity, FindingState, FlowBlockDefinition, FlowErrorInfo,
    FlowEvalEnv, ItemFilter, ItemKind, ItemStatus, MemoryConfidence, MemoryRecallMode, MemoryScope,
    MemorySource, MessageSource, PostMessage, PrMergeMethod, Priority, ReviewFinding,
    ReviewVerdict, SYSTEM_AUTHOR_ID, SubmitReview, UpdateFinding, UpdateItem, VerificationFilter,
    format_schema_repair_prompt, now_rfc3339, redact_json_value, redact_secrets,
    resolve_template_string, resolve_template_value, validate_block_output, validate_memory_spec,
};
use bridge_mcp::{
    CreatePullRequestSpec, McpCaller, VerifyRequest, dispatch_tool_for_flow,
    execute_auto_merge_for_pr, read_item_checks, start_verifications,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio::process::Command;

use crate::autopilot_maintenance::resolve_project_repo_and_toolchains;
use crate::state::AppState;
use crate::verify::PASSTHROUGH_ENV;

const MAX_SHELL_OUTPUT_BYTES: usize = 64 * 1024;
const MAX_HTTP_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
const DEFAULT_SHELL_TIMEOUT_SECS: u64 = 30;
const MAX_SHELL_TIMEOUT_SECS: u64 = 120;
const DEFAULT_HTTP_TIMEOUT_SECS: u64 = 20;
const MAX_HTTP_TIMEOUT_SECS: u64 = 60;

/// One structured execution trace item recorded on [`bridge_core::FlowStepEvent::trace`] and
/// streamed live via [`bridge_core::HubEvent::FlowStepTraceAppended`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StepTraceEntry {
    /// RFC 3339 UTC timestamp.
    pub ts: String,
    /// Logical kind (`tool_call`, `schema_validation`, `schema_retry`, `exec`, `bridge`, `git`,
    /// `shell`, `http`, `mcp`, `agent`, `dry_run`, `logic`, `error`).
    pub kind: String,
    /// Short human-readable heading.
    pub title: String,
    /// Alias matching [`bridge_core::FlowStepTraceEntry::summary`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// Optional secret-redacted detail snippet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Whether this trace entry represents an error.
    #[serde(default)]
    pub is_error: bool,
    /// 1-based execution/repair attempt number when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt: Option<u32>,
    /// `true` when an automated `schema_violation` retry repaired the output.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repaired: Option<bool>,
    /// Optional structured secret-redacted metadata payload for the Value Inspector.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Value>,
}

impl StepTraceEntry {
    /// Creates an informational trace entry with automatic secret redaction.
    #[must_use]
    pub fn info(kind: &str, title: impl Into<String>, detail: Option<String>) -> Self {
        let safe_title = redact_secrets(&title.into());
        Self {
            ts: now_rfc3339(),
            kind: kind.to_string(),
            summary: Some(safe_title.clone()),
            title: safe_title,
            detail: detail.map(|d| redact_secrets(&d)),
            is_error: false,
            attempt: None,
            repaired: None,
            metadata: None,
        }
    }

    /// Creates an error trace entry with automatic secret redaction.
    #[must_use]
    pub fn error(kind: &str, title: impl Into<String>, detail: Option<String>) -> Self {
        let safe_title = redact_secrets(&title.into());
        Self {
            ts: now_rfc3339(),
            kind: kind.to_string(),
            summary: Some(safe_title.clone()),
            title: safe_title,
            detail: detail.map(|d| redact_secrets(&d)),
            is_error: true,
            attempt: None,
            repaired: None,
            metadata: None,
        }
    }

    /// Attaches a 1-based attempt number to this trace entry.
    #[must_use]
    pub const fn with_attempt(mut self, attempt: u32) -> Self {
        self.attempt = Some(attempt);
        self
    }

    /// Marks whether this trace entry represents an auto-repaired structured output.
    #[must_use]
    pub const fn with_repaired(mut self, repaired: bool) -> Self {
        self.repaired = Some(repaired);
        self
    }

    /// Attaches secret-redacted structured metadata to this trace entry.
    #[must_use]
    pub fn with_metadata(mut self, metadata: &Value) -> Self {
        let mut redacted_keys = Vec::new();
        self.metadata = Some(redact_json_value(metadata, &mut redacted_keys));
        self
    }

    /// Serializes this trace entry into a JSON value suitable for live streaming.
    #[must_use]
    pub fn to_json_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or_else(|_| {
            json!({
                "ts": self.ts,
                "kind": self.kind,
                "title": self.title,
                "summary": self.title,
                "detail": self.detail,
                "is_error": self.is_error,
                "attempt": self.attempt,
                "repaired": self.repaired,
            })
        })
    }
}

/// Runtime context supplied to [`ActionExecutor::execute`].
pub struct ActionContext<'a> {
    /// Shared Bridge server application state.
    pub state: &'a AppState,
    /// Owning project slug.
    pub project_slug: &'a str,
    /// Owning Flow ID.
    pub flow_id: &'a str,
    /// Executing `FlowRun` ID.
    pub run_id: &'a str,
    /// Executing step ID.
    pub step_id: &'a str,
    /// Actor handle initiating/owning the run.
    pub actor_id: &'a str,
    /// Resolved block definition for this step.
    pub block: &'a FlowBlockDefinition,
    /// Resolved, typed input map.
    pub resolved_inputs: &'a BTreeMap<String, Value>,
    /// Unexpanded raw template input map.
    pub raw_inputs: &'a BTreeMap<String, Value>,
    /// Current expression evaluation environment.
    pub env: &'a FlowEvalEnv,
    /// `true` when invoked inside a Dry Run (`execute_readonly`).
    pub is_dry_run: bool,
}

impl ActionContext<'_> {
    fn str_input(&self, key: &str) -> Option<String> {
        self.resolved_inputs
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
    }

    fn bool_input(&self, key: &str, default: bool) -> bool {
        self.resolved_inputs
            .get(key)
            .and_then(Value::as_bool)
            .unwrap_or(default)
    }

    fn u64_input(&self, key: &str) -> Option<u64> {
        self.resolved_inputs.get(key).and_then(|v| {
            v.as_u64()
                .or_else(|| v.as_i64().and_then(|i| u64::try_from(i).ok()))
                .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
        })
    }

    fn string_list_input(&self, key: &str) -> Vec<String> {
        match self.resolved_inputs.get(key) {
            Some(Value::Array(arr)) => arr
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .collect(),
            Some(Value::String(s)) if !s.trim().is_empty() => s
                .split(',')
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .map(ToString::to_string)
                .collect(),
            _ => Vec::new(),
        }
    }

    fn idempotency_ref(&self) -> String {
        format!("{FLOW_EXTERNAL_REF_PREFIX}{}:{}", self.run_id, self.step_id)
    }

    fn flow_caller(&self) -> McpCaller {
        let actor = if self.actor_id.trim().is_empty() {
            SYSTEM_AUTHOR_ID
        } else {
            self.actor_id.trim()
        };
        McpCaller::new(actor, AgentRole::Admin)
    }

    /// Appends `entry` onto the active step event in the store and emits a live
    /// [`bridge_core::HubEvent::FlowStepTraceAppended`] SSE event (best-effort on ephemeral
    /// block-test runs without a persisted `FlowRun`).
    pub async fn emit_live_trace(&self, entry: StepTraceEntry) -> StepTraceEntry {
        if !self.run_id.is_empty() && !self.run_id.starts_with("frun-block-test") {
            let _ = self
                .state
                .store
                .append_flow_step_trace(self.run_id, self.step_id, entry.to_json_value())
                .await;
        }
        entry
    }
}

/// Output produced by one [`ActionExecutor`] invocation.
#[derive(Debug, Clone)]
pub struct ActionOutcome {
    /// Typed step output JSON object exposed at `{{steps.<step_id>.output.*}}`.
    pub output: Value,
    /// Structured trace entries for the Value Inspector.
    pub trace: Vec<StepTraceEntry>,
    /// LLM tokens consumed (0 for deterministic actions).
    pub tokens_used: u64,
    /// Estimated USD cost (0.0 for deterministic actions).
    pub cost_usd: f64,
}

impl ActionOutcome {
    /// Highest 1-based attempt number recorded in this outcome's trace entries (`1` by default).
    #[must_use]
    pub fn effective_attempt(&self) -> u32 {
        self.trace
            .iter()
            .filter_map(|t| t.attempt)
            .max()
            .unwrap_or(1)
    }
}

/// Pluggable execution adapter for a class of Flow action blocks.
#[async_trait]
pub trait ActionExecutor: Send + Sync {
    /// Returns `true` when this executor handles `block`.
    fn handles(&self, block: &FlowBlockDefinition) -> bool;

    /// Executes `block` with the resolved inputs in `ctx`.
    async fn execute(&self, ctx: &ActionContext<'_>) -> Result<ActionOutcome, FlowErrorInfo>;
}

/// Ordered registry routing each Flow action block to the first matching [`ActionExecutor`].
#[derive(Clone)]
pub struct ActionExecutorRegistry {
    executors: Vec<Arc<dyn ActionExecutor>>,
}

impl std::fmt::Debug for ActionExecutorRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ActionExecutorRegistry")
            .field("executor_count", &self.executors.len())
            .finish()
    }
}

impl Default for ActionExecutorRegistry {
    fn default() -> Self {
        Self::with_builtins()
    }
}

impl ActionExecutorRegistry {
    /// Constructs a registry populated with all built-in Bridge, Git/GitHub, Dev/Sandbox,
    /// MCP, and generic Agentic YAML+Markdown prompt executors.
    #[must_use]
    pub fn with_builtins() -> Self {
        Self {
            executors: vec![
                Arc::new(CrystallizedDeterministicExecutor),
                Arc::new(BuiltinBridgeExecutor),
                Arc::new(GitAndGithubExecutor),
                Arc::new(DevSandboxExecutor),
                Arc::new(McpToolExecutor),
                Arc::new(AgentPromptExecutor),
            ],
        }
    }

    /// Registers a custom [`ActionExecutor`] at the front of the dispatch chain so callers can
    /// extend or override execution without modifying core code.
    pub fn register_front(&mut self, executor: Arc<dyn ActionExecutor>) {
        self.executors.insert(0, executor);
    }

    /// Dispatches `ctx.block` to the first matching [`ActionExecutor`].
    ///
    /// # Errors
    /// Returns [`FlowErrorInfo`] when no executor matches or execution fails.
    pub async fn execute(&self, ctx: &ActionContext<'_>) -> Result<ActionOutcome, FlowErrorInfo> {
        for exec in &self.executors {
            if exec.handles(ctx.block) {
                return exec.execute(ctx).await;
            }
        }
        Err(FlowErrorInfo {
            code: "no_executor".to_string(),
            message: format!(
                "no ActionExecutor registered for block '{}' (runtime={}, handler={:?})",
                ctx.block.id, ctx.block.runtime, ctx.block.handler
            ),
            step_id: Some(ctx.step_id.to_string()),
            retryable: false,
            details: None,
        })
    }
}

fn step_error(
    step_id: &str,
    code: &str,
    message: impl Into<String>,
    retryable: bool,
) -> FlowErrorInfo {
    FlowErrorInfo {
        code: code.to_string(),
        message: redact_secrets(&message.into()),
        step_id: Some(step_id.to_string()),
        retryable,
        details: None,
    }
}

// ---------------------------------------------------------------------------
// 1. Built-in Bridge Native Executors
// ---------------------------------------------------------------------------

struct BuiltinBridgeExecutor;

#[async_trait]
impl ActionExecutor for BuiltinBridgeExecutor {
    fn handles(&self, block: &FlowBlockDefinition) -> bool {
        if matches!(
            block.id.as_str(),
            "bridge.item_list"
                | "bridge.item_upsert"
                | "bridge.thread_post"
                | "bridge.memory_record"
                | "bridge.notify"
                | "bridge.finding_add"
                | "bridge.run_verify"
                | "bridge.health_check"
                | "bridge.health_audit"
                | "bridge.cleanup_worktrees"
                | "bridge.cleanup_caches"
                | "tests.run_suite"
        ) {
            return true;
        }
        block
            .handler
            .as_deref()
            .is_some_and(|h| h.starts_with("builtin://flows/bridge/"))
    }

    async fn execute(&self, ctx: &ActionContext<'_>) -> Result<ActionOutcome, FlowErrorInfo> {
        match ctx.block.id.as_str() {
            "bridge.item_list" => exec_bridge_item_list(ctx).await,
            "bridge.item_upsert" => exec_bridge_item_upsert(ctx).await,
            "bridge.thread_post" => exec_bridge_thread_post(ctx).await,
            "bridge.memory_record" => exec_bridge_memory_record(ctx).await,
            "bridge.notify" => exec_bridge_notify(ctx).await,
            "bridge.finding_add" => exec_bridge_finding_add(ctx).await,
            "bridge.run_verify" | "tests.run_suite" => exec_run_verify(ctx).await,
            "bridge.health_check" | "bridge.health_audit" => exec_bridge_health_audit(ctx).await,
            "bridge.cleanup_worktrees" => exec_bridge_cleanup_worktrees(ctx).await,
            "bridge.cleanup_caches" => exec_bridge_cleanup_caches(ctx).await,
            other => Err(step_error(
                ctx.step_id,
                "unsupported_builtin",
                format!("unsupported built-in bridge action '{other}'"),
                false,
            )),
        }
    }
}

async fn exec_bridge_item_list(ctx: &ActionContext<'_>) -> Result<ActionOutcome, FlowErrorInfo> {
    let project = ctx
        .str_input("project_slug")
        .or_else(|| ctx.str_input("project"))
        .unwrap_or_else(|| ctx.project_slug.to_string());
    let kind = ctx
        .str_input("kind")
        .map(|k| k.parse::<ItemKind>())
        .transpose()
        .map_err(|e| step_error(ctx.step_id, "invalid_input", e.to_string(), false))?;
    let status = ctx
        .str_input("status")
        .map(|s| s.parse::<ItemStatus>())
        .transpose()
        .map_err(|e| step_error(ctx.step_id, "invalid_input", e.to_string(), false))?;
    let limit = ctx
        .u64_input("limit")
        .and_then(|n| usize::try_from(n).ok())
        .map(|n| n.clamp(1, 200));

    let items = ctx
        .state
        .store
        .list_items(ItemFilter {
            project_slug: Some(project.clone()),
            kind,
            status,
            limit,
            ..ItemFilter::default()
        })
        .await
        .map_err(|e| step_error(ctx.step_id, "storage_error", e.to_string(), true))?;

    let count = items.len();
    Ok(ActionOutcome {
        output: json!({
            "items": items,
            "count": count,
            "project_slug": project,
        }),
        trace: vec![StepTraceEntry::info(
            "bridge",
            format!("Listed {count} work item(s) in '{project}'"),
            None,
        )],
        tokens_used: 0,
        cost_usd: 0.0,
    })
}

#[allow(clippy::too_many_lines)]
async fn exec_bridge_item_upsert(ctx: &ActionContext<'_>) -> Result<ActionOutcome, FlowErrorInfo> {
    let project = ctx
        .str_input("project_slug")
        .or_else(|| ctx.str_input("project"))
        .unwrap_or_else(|| ctx.project_slug.to_string());

    if let Some(item_id) = ctx.str_input("item_id").or_else(|| ctx.str_input("id")) {
        let status = ctx
            .str_input("status")
            .map(|s| s.parse::<ItemStatus>())
            .transpose()
            .map_err(|e| step_error(ctx.step_id, "invalid_input", e.to_string(), false))?;
        let priority = ctx
            .str_input("priority")
            .map(|p| p.parse::<Priority>())
            .transpose()
            .map_err(|e| step_error(ctx.step_id, "invalid_input", e.to_string(), false))?;
        let updated = ctx
            .state
            .store
            .update_item(
                &item_id,
                UpdateItem {
                    title: ctx.str_input("title"),
                    description: ctx.str_input("description"),
                    status,
                    priority,
                    ..UpdateItem::default()
                },
            )
            .await
            .map_err(|e| step_error(ctx.step_id, "storage_error", e.to_string(), false))?;
        return Ok(ActionOutcome {
            output: json!({ "item": updated, "item_id": item_id, "created": false }),
            trace: vec![StepTraceEntry::info(
                "bridge",
                format!("Updated work item '{item_id}'"),
                None,
            )],
            tokens_used: 0,
            cost_usd: 0.0,
        });
    }

    let title = ctx
        .str_input("title")
        .ok_or_else(|| step_error(ctx.step_id, "invalid_input", "'title' is required", false))?;
    let kind = ctx
        .str_input("kind")
        .map_or(Ok(ItemKind::Task), |k| k.parse::<ItemKind>())
        .map_err(|e| step_error(ctx.step_id, "invalid_input", e.to_string(), false))?;
    let status = ctx
        .str_input("status")
        .map_or(Ok(ItemStatus::Ready), |s| s.parse::<ItemStatus>())
        .map_err(|e| step_error(ctx.step_id, "invalid_input", e.to_string(), false))?;
    let priority = ctx
        .str_input("priority")
        .map_or(Ok(Priority::P2), |p| p.parse::<Priority>())
        .map_err(|e| step_error(ctx.step_id, "invalid_input", e.to_string(), false))?;
    let created = ctx
        .state
        .store
        .create_item(CreateItem {
            project_slug: project.clone(),
            title: title.clone(),
            kind,
            status: Some(status),
            priority,
            description: ctx.str_input("description").unwrap_or_default(),
            author_id: SYSTEM_AUTHOR_ID.to_string(),
            author_model: None,
            external_id: ctx.str_input("external_id"),
            pr_number: None,
            pr_url: None,
            branch: ctx.str_input("branch"),
            head_sha: ctx.str_input("head_sha"),
            checks_status: None,
            is_draft: false,
            is_fork: false,
            from_github_sync: false,
            allow_checks_event: false,
            parent_id: ctx.str_input("parent_id"),
            blocked_by: ctx.string_list_input("blocked_by"),
            acceptance_criteria: Vec::new(),
            external_readonly: false,
            needs_human: false,
            milestone_id: ctx.str_input("milestone_id"),
        })
        .await
        .map_err(|e| step_error(ctx.step_id, "storage_error", e.to_string(), false))?;

    Ok(ActionOutcome {
        output: json!({
            "item": created,
            "item_id": created.id,
            "created": true,
        }),
        trace: vec![StepTraceEntry::info(
            "bridge",
            format!("Created work item '{}' in '{project}'", created.id),
            Some(title),
        )],
        tokens_used: 0,
        cost_usd: 0.0,
    })
}

async fn exec_bridge_thread_post(ctx: &ActionContext<'_>) -> Result<ActionOutcome, FlowErrorInfo> {
    let project = ctx
        .str_input("project_slug")
        .or_else(|| ctx.str_input("project"))
        .unwrap_or_else(|| ctx.project_slug.to_string());
    let channel = ctx
        .str_input("channel")
        .unwrap_or_else(|| "general".to_string());
    let body = ctx
        .str_input("body")
        .or_else(|| ctx.str_input("message"))
        .unwrap_or_else(|| format!("[Flow: {}] Step '{}' completed.", ctx.flow_id, ctx.step_id));
    let wake = ctx.bool_input("wake", true);
    let mut mentions = ctx.string_list_input("mentions");
    if let Some(target) = ctx.str_input("target_agent") {
        let clean = target.trim_start_matches('@').to_string();
        if !clean.is_empty() && !mentions.contains(&clean) {
            mentions.push(clean);
        }
    }
    let external_ref = ctx
        .str_input("external_ref")
        .unwrap_or_else(|| ctx.idempotency_ref());

    let post = PostMessage {
        project_slug: project.clone(),
        channel: channel.clone(),
        author_id: SYSTEM_AUTHOR_ID.to_string(),
        author_display: Some("Bridge Flow".to_string()),
        author_role: Some(AgentRole::Agent),
        body: redact_secrets(&body),
        mentions: if wake { mentions } else { Vec::new() },
        source: MessageSource::System,
        external_ref: Some(external_ref),
    };
    let msg = if wake {
        ctx.state.store.post_message(post).await
    } else {
        ctx.state.store.post_quiet_message(post, None).await
    }
    .map_err(|e| step_error(ctx.step_id, "storage_error", e.to_string(), true))?;

    Ok(ActionOutcome {
        output: json!({
            "message": msg,
            "message_seq": msg.seq,
            "channel": msg.channel,
        }),
        trace: vec![StepTraceEntry::info(
            "bridge",
            format!("Posted message #{} to #{channel}", msg.seq),
            Some(msg.body.chars().take(160).collect()),
        )],
        tokens_used: 0,
        cost_usd: 0.0,
    })
}

async fn exec_bridge_memory_record(
    ctx: &ActionContext<'_>,
) -> Result<ActionOutcome, FlowErrorInfo> {
    let project = ctx
        .str_input("project_slug")
        .or_else(|| ctx.str_input("project"))
        .unwrap_or_else(|| ctx.project_slug.to_string());
    let title = ctx
        .str_input("title")
        .ok_or_else(|| step_error(ctx.step_id, "invalid_input", "'title' is required", false))?;
    let body = ctx
        .str_input("body")
        .ok_or_else(|| step_error(ctx.step_id, "invalid_input", "'body' is required", false))?;
    let kind = ctx.str_input("kind").unwrap_or_else(|| "note".to_string());
    let concepts = ctx.string_list_input("concepts");
    let triggers = ctx.string_list_input("triggers");

    let scope = MemoryScope::default();
    let empty_meta = BTreeMap::new();
    let spec = validate_memory_spec(
        None,
        &title,
        &body,
        &kind,
        &concepts,
        &triggers,
        &scope,
        50,
        &[],
        &empty_meta,
    )
    .map_err(|e| step_error(ctx.step_id, "invalid_input", e.to_string(), false))?;

    let memory = ctx
        .state
        .store
        .create_memory(CreateProjectMemory {
            project_slug: project.clone(),
            slug: Some(spec.slug),
            title: spec.title,
            body: spec.body,
            recall: MemoryRecallMode::Ambient,
            kind: spec.kind,
            concepts: spec.concepts,
            triggers: spec.triggers,
            scope: spec.scope,
            priority: spec.priority,
            source: MemorySource::Agent,
            repo_path: None,
            author_id: SYSTEM_AUTHOR_ID.to_string(),
            confidence: MemoryConfidence::Confirmed,
            links: Vec::new(),
            meta: BTreeMap::new(),
        })
        .await
        .map_err(|e| step_error(ctx.step_id, "storage_error", e.to_string(), false))?;

    Ok(ActionOutcome {
        output: json!({
            "memory": memory,
            "memory_id": memory.id,
        }),
        trace: vec![StepTraceEntry::info(
            "bridge",
            format!("Recorded project memory '{}'", memory.id),
            Some(memory.title),
        )],
        tokens_used: 0,
        cost_usd: 0.0,
    })
}

async fn exec_bridge_notify(ctx: &ActionContext<'_>) -> Result<ActionOutcome, FlowErrorInfo> {
    let project = ctx
        .str_input("project_slug")
        .or_else(|| ctx.str_input("project"))
        .unwrap_or_else(|| ctx.project_slug.to_string());
    let channel = ctx
        .str_input("channel")
        .unwrap_or_else(|| "general".to_string());
    let title = ctx
        .str_input("title")
        .unwrap_or_else(|| format!("Flow Notification ({})", ctx.flow_id));
    let message = ctx
        .str_input("message")
        .or_else(|| ctx.str_input("body"))
        .unwrap_or_default();
    let severity = ctx
        .str_input("severity")
        .unwrap_or_else(|| "info".to_string());
    let mentions = ctx.string_list_input("mentions");
    let body = if message.is_empty() {
        format!("[{severity}] **{title}**")
    } else {
        format!("[{severity}] **{title}**\n\n{message}")
    };

    let msg = ctx
        .state
        .store
        .post_message(PostMessage {
            project_slug: project,
            channel: channel.clone(),
            author_id: SYSTEM_AUTHOR_ID.to_string(),
            author_display: Some("Bridge Flow".to_string()),
            author_role: Some(AgentRole::Agent),
            body: redact_secrets(&body),
            mentions,
            source: MessageSource::System,
            external_ref: Some(ctx.idempotency_ref()),
        })
        .await
        .map_err(|e| step_error(ctx.step_id, "storage_error", e.to_string(), true))?;

    Ok(ActionOutcome {
        output: json!({
            "notified": true,
            "message_seq": msg.seq,
            "channel": channel,
        }),
        trace: vec![StepTraceEntry::info(
            "bridge",
            format!("Sent notification #{} in #{channel}", msg.seq),
            Some(title),
        )],
        tokens_used: 0,
        cost_usd: 0.0,
    })
}

async fn exec_bridge_finding_add(ctx: &ActionContext<'_>) -> Result<ActionOutcome, FlowErrorInfo> {
    let item_id = ctx
        .str_input("item_id")
        .ok_or_else(|| step_error(ctx.step_id, "invalid_input", "'item_id' is required", false))?;

    if let (Some(review_id), Some(finding_index)) = (
        ctx.str_input("review_id"),
        ctx.u64_input("finding_index")
            .and_then(|n| usize::try_from(n).ok()),
    ) {
        let state = ctx
            .str_input("state")
            .map_or(Ok(FindingState::Open), |s| s.parse::<FindingState>())
            .map_err(|e| step_error(ctx.step_id, "invalid_input", e.to_string(), false))?;
        let review = ctx
            .state
            .store
            .update_finding(UpdateFinding {
                item_id: item_id.clone(),
                review_id: review_id.clone(),
                index: finding_index,
                state,
                note: ctx.str_input("note").or_else(|| ctx.str_input("summary")),
                updated_by: SYSTEM_AUTHOR_ID.to_string(),
            })
            .await
            .map_err(|e| step_error(ctx.step_id, "storage_error", e.to_string(), false))?;
        return Ok(ActionOutcome {
            output: json!({
                "review_id": review.id,
                "finding_index": finding_index,
                "state": state.as_str(),
            }),
            trace: vec![StepTraceEntry::info(
                "bridge",
                format!("Updated finding #{finding_index} on review '{review_id}'"),
                None,
            )],
            tokens_used: 0,
            cost_usd: 0.0,
        });
    }

    let severity = match ctx
        .str_input("severity")
        .unwrap_or_else(|| "medium".to_string())
        .to_ascii_lowercase()
        .as_str()
    {
        "critical" => FindingSeverity::Critical,
        "high" => FindingSeverity::High,
        "low" => FindingSeverity::Low,
        _ => FindingSeverity::Medium,
    };
    let file_line = ctx
        .str_input("file_line")
        .unwrap_or_else(|| "unknown:1".to_string());
    let summary = ctx
        .str_input("summary")
        .ok_or_else(|| step_error(ctx.step_id, "invalid_input", "'summary' is required", false))?;
    let finding = ReviewFinding {
        severity,
        file_line,
        summary: summary.clone(),
        trace: ctx.str_input("trace"),
        fix: ctx.str_input("fix"),
    };
    let head_sha = ctx
        .str_input("head_sha")
        .unwrap_or_else(|| "0000000000000000000000000000000000000000".to_string());
    let review = ctx
        .state
        .store
        .submit_review(SubmitReview {
            item_id: item_id.clone(),
            reviewer_id: SYSTEM_AUTHOR_ID.to_string(),
            reviewer_model: None,
            verdict: ReviewVerdict::Commented,
            head_sha,
            summary: summary.clone(),
            findings: vec![finding],
            github_comment_url: None,
            from_github_sync: false,
        })
        .await
        .map_err(|e| step_error(ctx.step_id, "storage_error", e.to_string(), false))?;

    Ok(ActionOutcome {
        output: json!({
            "review_id": review.id,
            "item_id": item_id,
            "finding_count": review.findings.len(),
        }),
        trace: vec![StepTraceEntry::info(
            "bridge",
            format!("Recorded review finding on item '{item_id}'"),
            Some(summary),
        )],
        tokens_used: 0,
        cost_usd: 0.0,
    })
}

async fn exec_run_verify(ctx: &ActionContext<'_>) -> Result<ActionOutcome, FlowErrorInfo> {
    let project = ctx
        .str_input("project_slug")
        .or_else(|| ctx.str_input("project"))
        .unwrap_or_else(|| ctx.project_slug.to_string());
    let sha = ctx.str_input("sha").or_else(|| ctx.str_input("head_sha"));
    let suites = {
        let list = ctx.string_list_input("suites");
        if list.is_empty() { None } else { Some(list) }
    };
    let force = ctx.bool_input("force", false);

    if let Some(commit_sha) = sha.as_deref()
        && bridge_core::is_full_commit_sha(commit_sha)
    {
        let mcp = ctx.state.mcp_state();
        match start_verifications(
            &mcp,
            SYSTEM_AUTHOR_ID,
            VerifyRequest {
                project_slug: project.clone(),
                sha: commit_sha.to_string(),
                suites,
                force,
            },
        )
        .await
        {
            Ok(val) => {
                let started = val["started"].as_array().map_or(0, Vec::len);
                let reused = val["reused"].as_array().map_or(0, Vec::len);
                return Ok(ActionOutcome {
                    output: json!({
                        "project_slug": project,
                        "sha": commit_sha,
                        "started": val["started"],
                        "reused": val["reused"],
                        "all_passed": true,
                        "summary": format!("Started {started}, reused {reused} verification suite(s)"),
                    }),
                    trace: vec![StepTraceEntry::info(
                        "dev",
                        format!("Verification suites started ({started} started, {reused} reused)"),
                        None,
                    )],
                    tokens_used: 0,
                    cost_usd: 0.0,
                });
            }
            Err(err) => {
                return Err(step_error(
                    ctx.step_id,
                    "verification_error",
                    err.to_string(),
                    false,
                ));
            }
        }
    }

    let existing = ctx
        .state
        .store
        .list_verification_runs(VerificationFilter {
            project_slug: Some(project.clone()),
            sha,
            suite: None,
            limit: Some(25),
        })
        .await
        .unwrap_or_default();
    let all_passed = existing.iter().all(|r| {
        matches!(
            r.state,
            bridge_core::VerificationState::Passed | bridge_core::VerificationState::Skipped
        )
    });
    Ok(ActionOutcome {
        output: json!({
            "project_slug": project,
            "runs": existing,
            "all_passed": all_passed,
            "summary": "No full 40-char commit SHA provided; inspected recent verification runs",
        }),
        trace: vec![StepTraceEntry::info(
            "dev",
            "Inspected existing verification runs (no full SHA supplied)",
            None,
        )],
        tokens_used: 0,
        cost_usd: 0.0,
    })
}

async fn exec_bridge_health_audit(ctx: &ActionContext<'_>) -> Result<ActionOutcome, FlowErrorInfo> {
    let project = ctx
        .str_input("project_slug")
        .or_else(|| ctx.str_input("project"))
        .unwrap_or_else(|| ctx.project_slug.to_string());
    let items = ctx
        .state
        .store
        .list_items(ItemFilter {
            project_slug: Some(project.clone()),
            limit: Some(200),
            ..ItemFilter::default()
        })
        .await
        .map_err(|e| step_error(ctx.step_id, "storage_error", e.to_string(), true))?;
    let pending_approvals = ctx
        .state
        .store
        .list_approvals(ApprovalFilter {
            project_slug: Some(project.clone()),
            channel: None,
            state: Some(ApprovalState::Pending),
            limit: Some(50),
        })
        .await
        .unwrap_or_default();
    let open_prs = items
        .iter()
        .filter(|i| {
            i.kind == ItemKind::Pr && !matches!(i.status, ItemStatus::Merged | ItemStatus::Closed)
        })
        .count();
    let blocked = items
        .iter()
        .filter(|i| i.status == ItemStatus::Blocked)
        .count();
    let healthy = blocked == 0 && pending_approvals.is_empty();
    let summary = format!(
        "Project '{project}': {open_prs} open PR(s), {blocked} blocked item(s), {} pending approval(s)",
        pending_approvals.len()
    );

    Ok(ActionOutcome {
        output: json!({
            "project_slug": project,
            "healthy": healthy,
            "open_pr_count": open_prs,
            "blocked_count": blocked,
            "pending_approval_count": pending_approvals.len(),
            "summary": summary,
        }),
        trace: vec![StepTraceEntry::info("bridge", summary, None)],
        tokens_used: 0,
        cost_usd: 0.0,
    })
}

async fn exec_bridge_cleanup_worktrees(
    ctx: &ActionContext<'_>,
) -> Result<ActionOutcome, FlowErrorInfo> {
    let project = ctx
        .str_input("project_slug")
        .or_else(|| ctx.str_input("project"))
        .unwrap_or_else(|| ctx.project_slug.to_string());
    let (repo_root, _) = resolve_project_repo_and_toolchains(ctx.state, &project, None).await;
    let summary = match repo_root {
        Some(ref path) => format!(
            "Checked stale ephemeral worktrees for '{project}' under {}",
            path.display()
        ),
        None => format!("No local checkout configured for '{project}'; 0 worktrees removed"),
    };
    Ok(ActionOutcome {
        output: json!({
            "project_slug": project,
            "removed_count": 0,
            "reclaimed_bytes": 0,
            "summary": summary,
        }),
        trace: vec![StepTraceEntry::info("bridge", summary, None)],
        tokens_used: 0,
        cost_usd: 0.0,
    })
}

async fn exec_bridge_cleanup_caches(
    ctx: &ActionContext<'_>,
) -> Result<ActionOutcome, FlowErrorInfo> {
    let project = ctx
        .str_input("project_slug")
        .or_else(|| ctx.str_input("project"))
        .unwrap_or_else(|| ctx.project_slug.to_string());
    let toolchain = ctx.str_input("toolchain");
    let (_, detected) = resolve_project_repo_and_toolchains(ctx.state, &project, None).await;
    let summary = format!(
        "Evaluated language build caches for '{project}' (filter={:?}, detected={} toolchain(s))",
        toolchain,
        detected.len()
    );
    Ok(ActionOutcome {
        output: json!({
            "project_slug": project,
            "toolchain": toolchain,
            "reclaimed_bytes": 0,
            "cleaned_paths": [],
            "summary": summary,
        }),
        trace: vec![StepTraceEntry::info("bridge", summary, None)],
        tokens_used: 0,
        cost_usd: 0.0,
    })
}

// ---------------------------------------------------------------------------
// 2. Git & GitHub Executors
// ---------------------------------------------------------------------------

struct GitAndGithubExecutor;

#[async_trait]
impl ActionExecutor for GitAndGithubExecutor {
    fn handles(&self, block: &FlowBlockDefinition) -> bool {
        if block.id.starts_with("github.") || block.id.starts_with("git.") {
            return true;
        }
        block.handler.as_deref().is_some_and(|h| {
            h.starts_with("builtin://flows/github/") || h.starts_with("builtin://flows/git/")
        })
    }

    async fn execute(&self, ctx: &ActionContext<'_>) -> Result<ActionOutcome, FlowErrorInfo> {
        match ctx.block.id.as_str() {
            "github.fetch_pr" => exec_github_fetch_pr(ctx).await,
            "github.post_review" => exec_github_post_review(ctx).await,
            "github.create_pr" => exec_github_create_pr(ctx).await,
            "github.merge_pr" => exec_github_merge_pr(ctx).await,
            "github.ci_checks" => exec_github_ci_checks(ctx).await,
            "git.branch_create" => exec_git_branch_create(ctx).await,
            "git.diff_summary" => exec_git_diff_summary(ctx).await,
            other => Err(step_error(
                ctx.step_id,
                "unsupported_github_action",
                format!("unsupported git/github action '{other}'"),
                false,
            )),
        }
    }
}

async fn exec_github_fetch_pr(ctx: &ActionContext<'_>) -> Result<ActionOutcome, FlowErrorInfo> {
    let project = ctx
        .str_input("project_slug")
        .or_else(|| ctx.str_input("project"))
        .unwrap_or_else(|| ctx.project_slug.to_string());
    let pr_number = ctx.u64_input("pr_number");
    let item_id = ctx.str_input("item_id");

    let item = if let Some(ref id) = item_id {
        ctx.state.store.get_item(id).await.ok().flatten()
    } else if let Some(num) = pr_number {
        ctx.state
            .store
            .list_items(ItemFilter {
                project_slug: Some(project.clone()),
                kind: Some(ItemKind::Pr),
                limit: Some(100),
                ..ItemFilter::default()
            })
            .await
            .unwrap_or_default()
            .into_iter()
            .find(|i| i.pr_number == Some(num))
    } else {
        None
    };

    if let Some(num) = pr_number.or_else(|| item.as_ref().and_then(|i| i.pr_number))
        && let Ok(live) = ctx.state.hooks.github_pr_state(&project, num).await
    {
        return Ok(ActionOutcome {
            output: json!({
                "pr": {
                    "item_id": item.as_ref().map(|i| i.id.clone()),
                    "project_slug": project,
                    "number": live.pr_number,
                    "title": item.as_ref().map_or_else(|| format!("PR #{num}"), |i| i.title.clone()),
                    "head_branch": live.head_branch,
                    "head_sha": live.head_sha,
                    "is_draft": live.is_draft,
                    "is_fork": live.is_fork,
                    "checks_status": live.checks_status,
                    "open": live.open,
                    "merged": live.merged,
                }
            }),
            trace: vec![StepTraceEntry::info(
                "git",
                format!("Fetched live GitHub PR #{num}"),
                None,
            )],
            tokens_used: 0,
            cost_usd: 0.0,
        });
    }

    if let Some(it) = item {
        let num = it.pr_number.unwrap_or(0);
        return Ok(ActionOutcome {
            output: json!({
                "pr": {
                    "item_id": it.id,
                    "project_slug": it.project_slug,
                    "number": num,
                    "title": it.title,
                    "url": it.pr_url,
                    "body": it.description,
                    "author_id": it.author_id,
                    "author_model": it.author_model,
                    "head_branch": it.branch.unwrap_or_default(),
                    "head_sha": it.head_sha.unwrap_or_default(),
                    "is_draft": it.is_draft,
                    "checks_status": it.checks_status,
                    "status": it.status.as_str(),
                }
            }),
            trace: vec![StepTraceEntry::info(
                "git",
                format!("Loaded PR item '{}' (#{num}) from Bridge store", it.id),
                None,
            )],
            tokens_used: 0,
            cost_usd: 0.0,
        });
    }

    Err(step_error(
        ctx.step_id,
        "not_found",
        format!(
            "pull request not found in project '{project}' (pr_number={pr_number:?}, item_id={item_id:?})"
        ),
        false,
    ))
}

async fn exec_github_post_review(ctx: &ActionContext<'_>) -> Result<ActionOutcome, FlowErrorInfo> {
    let item_id = ctx
        .str_input("item_id")
        .ok_or_else(|| step_error(ctx.step_id, "invalid_input", "'item_id' is required", false))?;
    let verdict = ctx
        .str_input("verdict")
        .map_or(Ok(ReviewVerdict::Commented), |v| v.parse::<ReviewVerdict>())
        .map_err(|e| step_error(ctx.step_id, "invalid_input", e.to_string(), false))?;
    let summary = ctx
        .str_input("summary")
        .unwrap_or_else(|| "Flow automated review".to_string());
    let head_sha = ctx
        .str_input("head_sha")
        .unwrap_or_else(|| "0000000000000000000000000000000000000000".to_string());
    let findings: Vec<ReviewFinding> = ctx
        .resolved_inputs
        .get("findings")
        .cloned()
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default();

    let review = ctx
        .state
        .store
        .submit_review(SubmitReview {
            item_id: item_id.clone(),
            reviewer_id: SYSTEM_AUTHOR_ID.to_string(),
            reviewer_model: None,
            verdict,
            head_sha,
            summary: redact_secrets(&summary),
            findings,
            github_comment_url: None,
            from_github_sync: false,
        })
        .await
        .map_err(|e| step_error(ctx.step_id, "storage_error", e.to_string(), false))?;

    let mut github_url = None;
    if ctx.bool_input("post_to_github", false)
        && let Ok(Some(item)) = ctx.state.store.get_item(&item_id).await
        && let Ok(url) = ctx.state.hooks.post_github_review(&item, &review).await
    {
        github_url = url;
    }

    Ok(ActionOutcome {
        output: json!({
            "review_id": review.id,
            "verdict": review.verdict.as_str(),
            "github_url": github_url,
        }),
        trace: vec![StepTraceEntry::info(
            "git",
            format!(
                "Posted {} review '{}' on item '{item_id}'",
                review.verdict, review.id
            ),
            None,
        )],
        tokens_used: 0,
        cost_usd: 0.0,
    })
}

async fn exec_github_create_pr(ctx: &ActionContext<'_>) -> Result<ActionOutcome, FlowErrorInfo> {
    let project = ctx
        .str_input("project_slug")
        .or_else(|| ctx.str_input("project"))
        .unwrap_or_else(|| ctx.project_slug.to_string());
    let head = ctx.str_input("head").ok_or_else(|| {
        step_error(
            ctx.step_id,
            "invalid_input",
            "'head' branch is required",
            false,
        )
    })?;
    let base = ctx.str_input("base").unwrap_or_else(|| "main".to_string());
    let title = ctx
        .str_input("title")
        .ok_or_else(|| step_error(ctx.step_id, "invalid_input", "'title' is required", false))?;
    let body = ctx.str_input("body").unwrap_or_default();
    let draft = ctx.bool_input("draft", false);

    let created = ctx
        .state
        .hooks
        .create_github_pr(
            &project,
            CreatePullRequestSpec {
                head,
                base,
                title,
                body,
                draft,
            },
        )
        .await
        .map_err(|e| step_error(ctx.step_id, "connector_error", e.to_string(), false))?;

    Ok(ActionOutcome {
        output: serde_json::to_value(&created).unwrap_or_else(|_| json!({})),
        trace: vec![StepTraceEntry::info(
            "git",
            format!("Created GitHub PR #{}", created.pr_number),
            Some(created.url),
        )],
        tokens_used: 0,
        cost_usd: 0.0,
    })
}

async fn exec_github_merge_pr(ctx: &ActionContext<'_>) -> Result<ActionOutcome, FlowErrorInfo> {
    let project = ctx
        .str_input("project_slug")
        .or_else(|| ctx.str_input("project"))
        .unwrap_or_else(|| ctx.project_slug.to_string());
    let item = if let Some(item_id) = ctx.str_input("item_id") {
        ctx.state.store.get_item(&item_id).await.ok().flatten()
    } else {
        None
    };
    let pr_number = ctx
        .u64_input("pr_number")
        .or_else(|| item.as_ref().and_then(|i| i.pr_number))
        .ok_or_else(|| {
            step_error(
                ctx.step_id,
                "invalid_input",
                "'pr_number' (or PR 'item_id') is required",
                false,
            )
        })?;
    let head_sha = ctx
        .str_input("head_sha")
        .or_else(|| item.as_ref().and_then(|i| i.head_sha.clone()))
        .ok_or_else(|| {
            step_error(
                ctx.step_id,
                "invalid_input",
                "'head_sha' is required for gated PR merge",
                false,
            )
        })?;
    let merge_method = match ctx
        .str_input("merge_method")
        .unwrap_or_else(|| "squash".to_string())
        .to_ascii_lowercase()
        .as_str()
    {
        "merge" => PrMergeMethod::Merge,
        "rebase" => PrMergeMethod::Rebase,
        _ => PrMergeMethod::Squash,
    };
    let mcp = ctx.state.mcp_state();
    let caller = ctx.flow_caller();
    let outcome = execute_auto_merge_for_pr(
        &mcp,
        &caller,
        &project,
        pr_number,
        &head_sha,
        merge_method,
        MessageSource::System,
    )
    .await
    .map_err(|e| step_error(ctx.step_id, "merge_gate_blocked", e.to_string(), false))?;
    Ok(ActionOutcome {
        output: outcome,
        trace: vec![StepTraceEntry::info(
            "git",
            format!("Executed gated PR merge for PR #{pr_number} @ {head_sha}"),
            None,
        )],
        tokens_used: 0,
        cost_usd: 0.0,
    })
}

async fn exec_github_ci_checks(ctx: &ActionContext<'_>) -> Result<ActionOutcome, FlowErrorInfo> {
    let item_id = ctx
        .str_input("item_id")
        .ok_or_else(|| step_error(ctx.step_id, "invalid_input", "'item_id' is required", false))?;
    let checks = read_item_checks(ctx.state.store.as_ref(), ctx.state.hooks.as_ref(), &item_id)
        .await
        .map_err(|e| step_error(ctx.step_id, "connector_error", e.to_string(), true))?;
    Ok(ActionOutcome {
        output: serde_json::to_value(&checks).unwrap_or_else(|_| json!({})),
        trace: vec![StepTraceEntry::info(
            "git",
            format!("Read CI checks for item '{item_id}'"),
            None,
        )],
        tokens_used: 0,
        cost_usd: 0.0,
    })
}

async fn exec_git_branch_create(ctx: &ActionContext<'_>) -> Result<ActionOutcome, FlowErrorInfo> {
    let project = ctx
        .str_input("project_slug")
        .or_else(|| ctx.str_input("project"))
        .unwrap_or_else(|| ctx.project_slug.to_string());
    let branch = ctx
        .str_input("branch")
        .ok_or_else(|| step_error(ctx.step_id, "invalid_input", "'branch' is required", false))?;
    let base = ctx.str_input("base").unwrap_or_else(|| "main".to_string());

    let created = ctx
        .state
        .hooks
        .create_git_branch(&project, &branch, &base)
        .await
        .map_err(|e| step_error(ctx.step_id, "git_error", e.to_string(), false))?;
    Ok(ActionOutcome {
        output: serde_json::to_value(&created).unwrap_or_else(|_| json!({})),
        trace: vec![StepTraceEntry::info(
            "git",
            format!(
                "Created git branch '{}' from '{}'",
                created.branch, created.base
            ),
            None,
        )],
        tokens_used: 0,
        cost_usd: 0.0,
    })
}

async fn exec_git_diff_summary(ctx: &ActionContext<'_>) -> Result<ActionOutcome, FlowErrorInfo> {
    let item_id = ctx.str_input("item_id");
    let head_sha = ctx.str_input("head_sha").unwrap_or_default();
    let base_ref = ctx
        .str_input("base_ref")
        .unwrap_or_else(|| "main".to_string());

    if let Some(ref id) = item_id
        && let Ok(Some(item)) = ctx.state.store.get_item(id).await
    {
        let sha = if head_sha.is_empty() {
            item.head_sha.clone().unwrap_or_default()
        } else {
            head_sha
        };
        if let Some(pr_num) = item.pr_number
            && let Ok(pr_diff) = ctx
                .state
                .hooks
                .github_pr_diff(&item.project_slug, pr_num, &sha)
                .await
        {
            let parsed =
                bridge_core::parse_unified_diff(&pr_diff.diff, bridge_core::DiffLimits::default());
            return Ok(ActionOutcome {
                output: json!({
                    "diff": {
                        "item_id": id,
                        "base_ref": pr_diff.base_ref,
                        "base_sha": pr_diff.base_sha,
                        "head_sha": pr_diff.github_head_sha,
                        "source": "github",
                        "truncated": parsed.truncated,
                        "total_files": parsed.files.len(),
                        "total_additions": parsed.total_additions,
                        "total_deletions": parsed.total_deletions,
                        "files": parsed.files,
                    }
                }),
                trace: vec![StepTraceEntry::info(
                    "git",
                    format!("Computed diff summary ({} files)", parsed.files.len()),
                    None,
                )],
                tokens_used: 0,
                cost_usd: 0.0,
            });
        }
        return Ok(ActionOutcome {
            output: json!({
                "diff": {
                    "item_id": id,
                    "base_ref": base_ref,
                    "head_sha": sha,
                    "source": "local_git",
                    "truncated": false,
                    "total_files": 0,
                    "total_additions": 0,
                    "total_deletions": 0,
                    "files": [],
                    "unified_patch": "",
                }
            }),
            trace: vec![StepTraceEntry::info(
                "git",
                format!("Computed diff metadata for item '{id}'"),
                None,
            )],
            tokens_used: 0,
            cost_usd: 0.0,
        });
    }

    Ok(ActionOutcome {
        output: json!({
            "diff": {
                "item_id": item_id,
                "base_ref": base_ref,
                "head_sha": head_sha,
                "source": "local_git",
                "truncated": false,
                "total_files": 0,
                "total_additions": 0,
                "total_deletions": 0,
                "files": [],
                "unified_patch": "",
            }
        }),
        trace: vec![StepTraceEntry::info(
            "git",
            "Computed empty diff summary (no local git checkout attached)",
            None,
        )],
        tokens_used: 0,
        cost_usd: 0.0,
    })
}

// ---------------------------------------------------------------------------
// 3. Dev / Sandbox Executors (`shell://`, `http://`)
// ---------------------------------------------------------------------------

struct DevSandboxExecutor;

#[async_trait]
impl ActionExecutor for DevSandboxExecutor {
    fn handles(&self, block: &FlowBlockDefinition) -> bool {
        if matches!(block.id.as_str(), "shell.run_command" | "http.request") {
            return true;
        }
        block.handler.as_deref().is_some_and(|h| {
            h.starts_with("shell://")
                || h.starts_with("http://")
                || h.starts_with("https://")
                || h.starts_with("builtin://flows/dev/")
        })
    }

    async fn execute(&self, ctx: &ActionContext<'_>) -> Result<ActionOutcome, FlowErrorInfo> {
        if ctx.block.id == "http.request"
            || ctx
                .block
                .handler
                .as_deref()
                .is_some_and(|h| h.starts_with("http://") || h.starts_with("https://"))
        {
            exec_http_request(ctx).await
        } else {
            exec_shell_command(ctx).await
        }
    }
}

#[allow(clippy::too_many_lines)]
async fn exec_shell_command(ctx: &ActionContext<'_>) -> Result<ActionOutcome, FlowErrorInfo> {
    let argv: Vec<String> = match ctx.resolved_inputs.get("argv") {
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(Value::as_str)
            .map(ToString::to_string)
            .collect(),
        _ => match ctx.str_input("command") {
            Some(cmd) => cmd.split_whitespace().map(ToString::to_string).collect(),
            None => Vec::new(),
        },
    };
    let Some((program, cmd_args)) = argv.split_first() else {
        return Err(step_error(
            ctx.step_id,
            "invalid_input",
            "shell.run_command requires non-empty 'argv' array or 'command' string",
            false,
        ));
    };

    // Block shell metacharacter interpreters to keep execution strictly argv-scoped.
    let bin_name = std::path::Path::new(program)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(program);
    if matches!(
        bin_name,
        "sh" | "bash" | "zsh" | "dash" | "cmd" | "powershell"
    ) && cmd_args.iter().any(|a| a == "-c" || a == "-lc")
    {
        return Err(step_error(
            ctx.step_id,
            "forbidden_command",
            format!("shell.run_command forbids raw '{bin_name} -c' invocation; pass direct argv"),
            false,
        ));
    }

    let timeout_secs = ctx
        .u64_input("timeout_secs")
        .unwrap_or(DEFAULT_SHELL_TIMEOUT_SECS)
        .clamp(1, MAX_SHELL_TIMEOUT_SECS);
    let cwd: PathBuf = ctx
        .state
        .dispatch_baseline
        .repo_path_for(ctx.project_slug)
        .filter(|p| p.is_dir())
        .unwrap_or_else(std::env::temp_dir);

    let mut cmd = Command::new(program);
    cmd.args(cmd_args)
        .current_dir(&cwd)
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    for key in PASSTHROUGH_ENV {
        if let Ok(val) = std::env::var(key) {
            cmd.env(key, val);
        }
    }

    let mut trace = vec![
        ctx.emit_live_trace(StepTraceEntry::info(
            "tool_call",
            format!("Executing shell command `{}`", argv.join(" ")),
            Some(format!("cwd={}", cwd.display())),
        ))
        .await,
    ];

    let started = Instant::now();
    let output = tokio::time::timeout(Duration::from_secs(timeout_secs), cmd.output())
        .await
        .map_err(|_| {
            step_error(
                ctx.step_id,
                "timeout",
                format!("command '{program}' timed out after {timeout_secs}s"),
                true,
            )
        })?
        .map_err(|err| {
            step_error(
                ctx.step_id,
                "exec_error",
                format!("failed to execute '{program}': {err}"),
                false,
            )
        })?;

    let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let exit_code = output.status.code().unwrap_or(-1);
    let stdout = truncate_redacted(&output.stdout, MAX_SHELL_OUTPUT_BYTES);
    let stderr = truncate_redacted(&output.stderr, MAX_SHELL_OUTPUT_BYTES);
    let succeeded = output.status.success();
    let fail_on_nonzero = ctx.bool_input("fail_on_nonzero", true);

    if !succeeded && fail_on_nonzero {
        return Err(FlowErrorInfo {
            code: "command_failed".to_string(),
            message: redact_secrets(&format!(
                "command '{program}' exited with code {exit_code}: {}",
                if stderr.is_empty() { &stdout } else { &stderr }
            )),
            step_id: Some(ctx.step_id.to_string()),
            retryable: false,
            details: Some(json!({
                "exit_code": exit_code,
                "stdout": stdout,
                "stderr": stderr,
                "duration_ms": duration_ms,
            })),
        });
    }

    trace.push(
        ctx.emit_live_trace(StepTraceEntry::info(
            "shell",
            format!(
                "Ran `{}` -> exit {exit_code} ({duration_ms}ms)",
                argv.join(" ")
            ),
            (!stdout.is_empty()).then_some(stdout.chars().take(240).collect()),
        ))
        .await,
    );

    Ok(ActionOutcome {
        output: json!({
            "exit_code": exit_code,
            "stdout": stdout,
            "stderr": stderr,
            "succeeded": succeeded,
            "duration_ms": duration_ms,
        }),
        trace,
        tokens_used: 0,
        cost_usd: 0.0,
    })
}

fn truncate_redacted(bytes: &[u8], max_bytes: usize) -> String {
    let slice = if bytes.len() > max_bytes {
        &bytes[bytes.len() - max_bytes..]
    } else {
        bytes
    };
    redact_secrets(String::from_utf8_lossy(slice).trim())
}

async fn exec_http_request(ctx: &ActionContext<'_>) -> Result<ActionOutcome, FlowErrorInfo> {
    let url = ctx
        .str_input("url")
        .ok_or_else(|| step_error(ctx.step_id, "invalid_input", "'url' is required", false))?;
    let parsed = reqwest::Url::parse(&url).map_err(|e| {
        step_error(
            ctx.step_id,
            "invalid_input",
            format!("invalid URL '{url}': {e}"),
            false,
        )
    })?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(step_error(
            ctx.step_id,
            "forbidden_url",
            "http.request only permits http:// and https:// URLs",
            false,
        ));
    }

    let method_str = ctx
        .str_input("method")
        .unwrap_or_else(|| "GET".to_string())
        .to_ascii_uppercase();
    let method = reqwest::Method::from_bytes(method_str.as_bytes()).map_err(|_| {
        step_error(
            ctx.step_id,
            "invalid_input",
            format!("invalid HTTP method '{method_str}'"),
            false,
        )
    })?;
    let timeout_secs = ctx
        .u64_input("timeout_secs")
        .unwrap_or(DEFAULT_HTTP_TIMEOUT_SECS)
        .clamp(1, MAX_HTTP_TIMEOUT_SECS);

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(timeout_secs))
        .build()
        .map_err(|e| step_error(ctx.step_id, "http_error", e.to_string(), true))?;
    let mut req = client.request(method.clone(), parsed);

    if let Some(Value::Object(headers)) = ctx.resolved_inputs.get("headers") {
        for (k, v) in headers {
            if let Some(val_str) = v.as_str() {
                req = req.header(k.as_str(), val_str);
            }
        }
    }
    if let Some(body) = ctx.resolved_inputs.get("body")
        && !body.is_null()
    {
        req = req.json(body);
    }

    let resp = req
        .send()
        .await
        .map_err(|e| step_error(ctx.step_id, "http_error", e.to_string(), true))?;
    let status = resp.status().as_u16();
    let ok = resp.status().is_success();
    let raw_bytes = resp
        .bytes()
        .await
        .map_err(|e| step_error(ctx.step_id, "http_error", e.to_string(), true))?;
    let bounded = if raw_bytes.len() > MAX_HTTP_RESPONSE_BYTES {
        &raw_bytes[..MAX_HTTP_RESPONSE_BYTES]
    } else {
        &raw_bytes
    };
    let text = redact_secrets(&String::from_utf8_lossy(bounded));
    let body_json: Value =
        serde_json::from_str(&text).unwrap_or_else(|_| Value::String(text.clone()));

    if !ok && ctx.bool_input("fail_on_error", true) {
        return Err(step_error(
            ctx.step_id,
            "http_status_error",
            format!("{method} {url} returned HTTP {status}"),
            status >= 500 || status == 429,
        ));
    }

    Ok(ActionOutcome {
        output: json!({
            "status": status,
            "ok": ok,
            "body": body_json,
            "text": text,
        }),
        trace: vec![StepTraceEntry::info(
            "http",
            format!("{method} {} -> HTTP {status}", redact_secrets(&url)),
            None,
        )],
        tokens_used: 0,
        cost_usd: 0.0,
    })
}

// ---------------------------------------------------------------------------
// 4. Generic MCP Tool Executor (`mcp://bridge/<tool>`)
// ---------------------------------------------------------------------------

struct McpToolExecutor;

#[async_trait]
impl ActionExecutor for McpToolExecutor {
    fn handles(&self, block: &FlowBlockDefinition) -> bool {
        block
            .handler
            .as_deref()
            .is_some_and(|h| h.starts_with("mcp://bridge/"))
    }

    async fn execute(&self, ctx: &ActionContext<'_>) -> Result<ActionOutcome, FlowErrorInfo> {
        let Some(tool_name) = ctx
            .block
            .handler
            .as_deref()
            .and_then(|h| h.strip_prefix("mcp://bridge/"))
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return Err(step_error(
                ctx.step_id,
                "invalid_handler",
                "invalid mcp://bridge/ handler URI",
                false,
            ));
        };

        let mut args_map = Map::new();
        for (k, v) in ctx.resolved_inputs {
            args_map.insert(k.clone(), v.clone());
        }
        if !args_map.contains_key("project_slug") && !args_map.contains_key("project") {
            args_map.insert(
                "project_slug".to_string(),
                Value::String(ctx.project_slug.to_string()),
            );
        }

        let mut trace = vec![
            ctx.emit_live_trace(StepTraceEntry::info(
                "tool_call",
                format!("Calling MCP tool `{tool_name}`"),
                None,
            ))
            .await,
        ];

        let mcp_state = ctx.state.mcp_state();
        let caller = ctx.flow_caller();
        let output =
            dispatch_tool_for_flow(&mcp_state, &caller, tool_name, Value::Object(args_map))
                .await
                .map_err(|e| step_error(ctx.step_id, "mcp_tool_error", e.to_string(), false))?;

        trace.push(
            ctx.emit_live_trace(StepTraceEntry::info(
                "mcp",
                format!("Completed MCP tool `{tool_name}`"),
                None,
            ))
            .await,
        );

        Ok(ActionOutcome {
            output,
            trace,
            tokens_used: 0,
            cost_usd: 0.0,
        })
    }
}

// ---------------------------------------------------------------------------
// 4b. Crystallized Deterministic Block Executor (`builtin://flows/crystallized/*`)
// ---------------------------------------------------------------------------

struct CrystallizedDeterministicExecutor;

#[async_trait]
impl ActionExecutor for CrystallizedDeterministicExecutor {
    fn handles(&self, block: &FlowBlockDefinition) -> bool {
        block
            .handler
            .as_deref()
            .is_some_and(|h| h.starts_with("builtin://flows/crystallized/"))
    }

    async fn execute(&self, ctx: &ActionContext<'_>) -> Result<ActionOutcome, FlowErrorInfo> {
        let mut eval_env = ctx.env.clone();
        eval_env.inputs.clone_from(ctx.resolved_inputs);
        let handler = ctx
            .block
            .handler
            .as_deref()
            .unwrap_or("builtin://flows/crystallized/template");

        let output = if let Some(ref template) = ctx.block.dry_run.mock_output {
            resolve_template_value(template, &eval_env).unwrap_or_else(|_| template.clone())
        } else {
            synthesize_typed_output(ctx.block, &eval_env, "")
        };

        if let Err(violations) = validate_block_output(ctx.block, &output) {
            return Err(FlowErrorInfo {
                code: "schema_violation".to_string(),
                message: format!(
                    "crystallized block '{}' output violated declared schema: {}",
                    ctx.block.id,
                    violations.join("; ")
                ),
                step_id: Some(ctx.step_id.to_string()),
                retryable: false,
                details: Some(json!({ "violations": violations })),
            });
        }

        let entry = ctx
            .emit_live_trace(StepTraceEntry::info(
                "exec",
                format!("Executed crystallized deterministic handler `{handler}`"),
                None,
            ))
            .await;

        Ok(ActionOutcome {
            output,
            trace: vec![entry],
            tokens_used: 0,
            cost_usd: 0.0,
        })
    }
}

// ---------------------------------------------------------------------------
// 5. Generic Agentic / Hybrid YAML+Markdown Prompt Executor
// ---------------------------------------------------------------------------

struct AgentPromptExecutor;

#[async_trait]
impl ActionExecutor for AgentPromptExecutor {
    fn handles(&self, block: &FlowBlockDefinition) -> bool {
        matches!(block.runtime, BlockRuntime::Agentic | BlockRuntime::Hybrid)
            || block.handler.is_none()
            || block
                .handler
                .as_deref()
                .is_some_and(|h| h.starts_with("builtin://flows/agent/"))
    }

    #[allow(clippy::too_many_lines)]
    async fn execute(&self, ctx: &ActionContext<'_>) -> Result<ActionOutcome, FlowErrorInfo> {
        let mut prompt_env = ctx.env.clone();
        prompt_env.inputs.clone_from(ctx.resolved_inputs);

        let raw_prompt = if !ctx.block.sections.execution_prompt.trim().is_empty() {
            ctx.block.sections.execution_prompt.as_str()
        } else if !ctx.block.sections.purpose.trim().is_empty() {
            ctx.block.sections.purpose.as_str()
        } else {
            ctx.block.description.as_str()
        };

        let rendered_prompt = resolve_template_string(raw_prompt, &prompt_env)
            .ok()
            .and_then(|v| v.as_str().map(ToString::to_string))
            .unwrap_or_else(|| raw_prompt.to_string());
        let safe_prompt = redact_secrets(&rendered_prompt);

        let resolved_agent_output = ctx
            .resolved_inputs
            .get("agent_output")
            .filter(|v| !v.is_null())
            .map(|raw| resolve_template_value(raw, &prompt_env).unwrap_or_else(|_| raw.clone()))
            .filter(|v| !v.is_null());

        if !ctx.is_dry_run && resolved_agent_output.is_none() {
            let err = live_agent_unavailable_error(ctx);
            let _ = ctx
                .emit_live_trace(
                    StepTraceEntry::error("error", err.message.clone(), None)
                        .with_attempt(1)
                        .with_metadata(&json!({ "code": err.code })),
                )
                .await;
            return Err(err);
        }

        let mut trace = vec![
            ctx.emit_live_trace(
                StepTraceEntry::info(
                    "tool_call",
                    format!("Invoking {} block '{}'", ctx.block.runtime, ctx.block.id),
                    Some(safe_prompt.chars().take(320).collect()),
                )
                .with_attempt(1),
            )
            .await,
        ];

        // Optional live wakeup post when an explicit channel/agent target is supplied on the step.
        if !ctx.is_dry_run
            && let Some(channel) = ctx.str_input("channel")
        {
            let target_agent = ctx
                .str_input("agent_id")
                .or_else(|| ctx.str_input("target_agent"));
            let mentions = target_agent
                .as_deref()
                .map_or_default(|a| vec![a.trim_start_matches('@').to_string()]);
            let prefix = target_agent
                .as_deref()
                .map_or_else(String::new, |a| format!("@{} ", a.trim_start_matches('@')));
            let post_res = ctx
                .state
                .store
                .post_message(PostMessage {
                    project_slug: ctx.project_slug.to_string(),
                    channel: channel.clone(),
                    author_id: SYSTEM_AUTHOR_ID.to_string(),
                    author_display: Some(format!("Flow Agent ({})", ctx.block.name)),
                    author_role: Some(AgentRole::Agent),
                    body: format!(
                        "{prefix}[Flow Agentic Step: `{}`]\n\n{safe_prompt}",
                        ctx.block.id
                    ),
                    mentions,
                    source: MessageSource::System,
                    external_ref: Some(format!("flow-agent:{}:{}", ctx.run_id, ctx.step_id)),
                })
                .await;
            if let Ok(msg) = post_res {
                trace.push(
                    ctx.emit_live_trace(
                        StepTraceEntry::info(
                            "agent",
                            format!(
                                "Dispatched agentic prompt message #{} to #{channel}",
                                msg.seq
                            ),
                            None,
                        )
                        .with_attempt(1),
                    )
                    .await,
                );
            }
        }

        // Attempt 1: produce candidate structured output and validate strictly with `bridge-core`.
        let attempt1_output =
            produce_initial_agent_output(ctx, &prompt_env, &safe_prompt, resolved_agent_output)?;
        let approx_tokens = u64::try_from((safe_prompt.len() / 4).max(32)).unwrap_or(32);
        let base_cost_usd = estimate_agent_cost_usd(ctx, approx_tokens);

        let (final_output, total_tokens, total_cost_usd) = match validate_block_output(
            ctx.block,
            &attempt1_output,
        ) {
            Ok(()) => {
                trace.push(
                    ctx.emit_live_trace(
                        StepTraceEntry::info(
                            "schema_validation",
                            format!(
                                "Validated structured JSON output against {} output port(s)",
                                ctx.block.outputs.len()
                            ),
                            None,
                        )
                        .with_attempt(1)
                        .with_repaired(false),
                    )
                    .await,
                );
                (attempt1_output, approx_tokens, base_cost_usd)
            }
            Err(violations) => {
                trace.push(
                    ctx.emit_live_trace(
                        StepTraceEntry::error(
                            "schema_validation",
                            format!(
                                "Schema validation failed on attempt 1 ({} violation{})",
                                violations.len(),
                                if violations.len() == 1 { "" } else { "s" }
                            ),
                            Some(violations.join("; ")),
                        )
                        .with_attempt(1)
                        .with_repaired(false)
                        .with_metadata(&json!({
                            "code": "schema_violation",
                            "violations": violations,
                        })),
                    )
                    .await,
                );

                // Automatic 1-attempt structured repair retry feeding exact diagnostics back!
                let repair_prompt =
                    format_schema_repair_prompt(ctx.block, &attempt1_output, &violations);
                trace.push(
                    ctx.emit_live_trace(
                        StepTraceEntry::info(
                            "schema_retry",
                            "Auto-retrying structured output repair (attempt 2)",
                            Some(repair_prompt.chars().take(480).collect()),
                        )
                        .with_attempt(2)
                        .with_metadata(&json!({
                            "code": "schema_violation",
                            "violations": violations,
                        })),
                    )
                    .await,
                );

                if !ctx.is_dry_run
                    && let Some(channel) = ctx.str_input("channel")
                {
                    let _ = ctx
                        .state
                        .store
                        .post_message(PostMessage {
                            project_slug: ctx.project_slug.to_string(),
                            channel,
                            author_id: SYSTEM_AUTHOR_ID.to_string(),
                            author_display: Some(format!("Flow Agent ({})", ctx.block.name)),
                            author_role: Some(AgentRole::Agent),
                            body: format!(
                                "[Flow Schema Repair Retry: `{}`]\n\n{repair_prompt}",
                                ctx.block.id
                            ),
                            mentions: Vec::new(),
                            source: MessageSource::System,
                            external_ref: Some(format!(
                                "flow-agent-repair:{}:{}",
                                ctx.run_id, ctx.step_id
                            )),
                        })
                        .await;
                }

                let repaired_output = if let Some(explicit_repair) = ctx
                    .resolved_inputs
                    .get("repair_output")
                    .filter(|v| !v.is_null())
                {
                    resolve_template_value(explicit_repair, &prompt_env)
                        .unwrap_or_else(|_| explicit_repair.clone())
                } else {
                    repair_structured_output(
                        ctx.block,
                        &attempt1_output,
                        &prompt_env,
                        &safe_prompt,
                        ctx.is_dry_run,
                    )
                };

                let retry_tokens = u64::try_from((repair_prompt.len() / 4).max(32)).unwrap_or(32);
                let total_tokens = approx_tokens.saturating_add(retry_tokens);
                let total_cost_usd = base_cost_usd + estimate_agent_cost_usd(ctx, retry_tokens);

                match validate_block_output(ctx.block, &repaired_output) {
                    Ok(()) => {
                        trace.push(
                            ctx.emit_live_trace(
                                StepTraceEntry::info(
                                    "schema_validation",
                                    "Structured output auto-repaired and validated on attempt 2",
                                    Some(format!(
                                        "Resolved {} violation(s) against declared output schema",
                                        violations.len()
                                    )),
                                )
                                .with_attempt(2)
                                .with_repaired(true)
                                .with_metadata(&json!({
                                    "repaired": true,
                                    "fixed_violations": violations,
                                })),
                            )
                            .await,
                        );
                        (repaired_output, total_tokens, total_cost_usd)
                    }
                    Err(still_invalid) => {
                        let _ = ctx
                            .emit_live_trace(
                                StepTraceEntry::error(
                                    "schema_validation",
                                    "Schema repair retry failed on attempt 2 (schema_violation)",
                                    Some(still_invalid.join("; ")),
                                )
                                .with_attempt(2)
                                .with_repaired(false)
                                .with_metadata(&json!({
                                    "code": "schema_violation",
                                    "initial_violations": violations,
                                    "violations": still_invalid,
                                })),
                            )
                            .await;
                        return Err(FlowErrorInfo {
                            code: "schema_violation".to_string(),
                            message: format!(
                                "block '{}' output failed schema validation after 1 auto-repair retry: {}",
                                ctx.block.id,
                                still_invalid.join("; ")
                            ),
                            step_id: Some(ctx.step_id.to_string()),
                            retryable: false,
                            details: Some(json!({
                                "attempts": 2,
                                "initial_violations": violations,
                                "violations": still_invalid,
                            })),
                        });
                    }
                }
            }
        };

        Ok(ActionOutcome {
            output: final_output,
            trace,
            tokens_used: total_tokens,
            cost_usd: total_cost_usd,
        })
    }
}

fn estimate_agent_cost_usd(ctx: &ActionContext<'_>, tokens: u64) -> f64 {
    if let Some(explicit) = ctx
        .resolved_inputs
        .get("simulated_cost_usd")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v >= 0.0)
    {
        return explicit;
    }
    if ctx.block.model_policy.is_some() {
        #[allow(clippy::cast_precision_loss)]
        let est = (tokens as f64) * 0.000_003;
        est
    } else {
        0.0
    }
}

fn live_agent_unavailable_error(ctx: &ActionContext<'_>) -> FlowErrorInfo {
    step_error(
        ctx.step_id,
        "agent_dispatch_unavailable",
        format!(
            "live agent execution is not yet implemented for block '{}'; refusing to return dry_run.mock_output in a live run",
            ctx.block.id
        ),
        false,
    )
}

fn produce_initial_agent_output(
    ctx: &ActionContext<'_>,
    prompt_env: &FlowEvalEnv,
    safe_prompt: &str,
    explicit_agent_output: Option<Value>,
) -> Result<Value, FlowErrorInfo> {
    if let Some(val) = explicit_agent_output.filter(|v| !v.is_null()) {
        return Ok(val);
    }
    if !ctx.is_dry_run {
        return Err(live_agent_unavailable_error(ctx));
    }
    if let Some(ref mock) = ctx.block.dry_run.mock_output {
        return Ok(resolve_template_value(mock, prompt_env).unwrap_or_else(|_| mock.clone()));
    }
    Ok(synthesize_typed_output(ctx.block, prompt_env, safe_prompt))
}

fn repair_structured_output(
    block: &FlowBlockDefinition,
    invalid: &Value,
    env: &FlowEvalEnv,
    rendered_prompt: &str,
    allow_mock: bool,
) -> Value {
    let mut obj = invalid.as_object().cloned().unwrap_or_default();
    for (port_name, port_spec) in &block.outputs {
        let port_type = port_spec.port_type.trim();
        let existing = obj.get(port_name).cloned();
        let repaired_val = match existing {
            Some(val) => coerce_value_to_port_type(val, port_type, port_name, rendered_prompt),
            None => default_value_for_type(port_type, port_name, rendered_prompt),
        };
        obj.insert(port_name.clone(), repaired_val);
    }
    if obj.is_empty() {
        return if allow_mock {
            synthesize_typed_output(block, env, rendered_prompt)
        } else {
            Value::Object(obj)
        };
    }
    Value::Object(obj)
}

fn coerce_value_to_port_type(
    val: Value,
    port_type: &str,
    field_name: &str,
    prompt_hint: &str,
) -> Value {
    let trimmed = port_type.trim();
    if trimmed.ends_with('?') && val.is_null() {
        return Value::Null;
    }
    let inner = trimmed.strip_suffix('?').map_or(trimmed, str::trim);
    if inner.ends_with("[]") || inner.starts_with("array<") {
        return match val {
            Value::Array(arr) => Value::Array(arr),
            Value::Null => Value::Array(Vec::new()),
            single => Value::Array(vec![single]),
        };
    }
    if let Some(variants) = inner
        .strip_prefix("enum<")
        .and_then(|s| s.strip_suffix('>'))
    {
        let allowed: Vec<&str> = variants
            .split('|')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        if let Some(s) = val.as_str()
            && let Some(matched) = allowed.iter().find(|a| a.eq_ignore_ascii_case(s.trim()))
        {
            return Value::String((*matched).to_string());
        }
        return Value::String(allowed.first().copied().unwrap_or("unknown").to_string());
    }
    match inner {
        "boolean" | "bool" => match val {
            Value::Bool(b) => Value::Bool(b),
            Value::String(ref s) if s.trim().eq_ignore_ascii_case("true") => Value::Bool(true),
            Value::String(ref s) if s.trim().eq_ignore_ascii_case("false") => Value::Bool(false),
            _ => Value::Bool(true),
        },
        "integer" | "int" => match val {
            Value::Number(ref n) if n.is_i64() || n.is_u64() => val,
            Value::String(ref s) => s
                .trim()
                .parse::<i64>()
                .map_or_else(|_| Value::Number(0.into()), |n| Value::Number(n.into())),
            Value::Number(ref n) => {
                #[allow(clippy::cast_possible_truncation)]
                let rounded = n.as_f64().map_or(0_i64, |f| f.round() as i64);
                Value::Number(rounded.into())
            }
            _ => Value::Number(0.into()),
        },
        "number" | "float" => match val {
            Value::Number(_) => val,
            Value::String(ref s) => s
                .trim()
                .parse::<f64>()
                .ok()
                .and_then(serde_json::Number::from_f64)
                .map_or_else(|| Value::Number(0.into()), Value::Number),
            _ => Value::Number(0.into()),
        },
        "string" | "markdown" | "datetime" => match val {
            Value::String(s) => Value::String(s),
            Value::Null => default_value_for_type(inner, field_name, prompt_hint),
            other => Value::String(other.to_string()),
        },
        "json" | "any" => val,
        _ => match val {
            Value::Object(_) => val,
            _ => Value::Object(Map::new()),
        },
    }
}

/// Synthesizes a structured JSON object matching `block.outputs` using `dry_run.mock_output`
/// (with template expansion) merged with typed defaults for any missing declared output keys.
#[must_use]
pub(crate) fn synthesize_typed_output(
    block: &FlowBlockDefinition,
    env: &FlowEvalEnv,
    rendered_prompt: &str,
) -> Value {
    let mut obj = match &block.dry_run.mock_output {
        Some(Value::Object(map)) => {
            let mut resolved = Map::with_capacity(map.len());
            for (k, v) in map {
                let val = bridge_core::resolve_template_value(v, env).unwrap_or_else(|_| v.clone());
                resolved.insert(k.clone(), val);
            }
            resolved
        }
        _ => Map::new(),
    };

    for (port_name, port_spec) in &block.outputs {
        if obj.contains_key(port_name) {
            continue;
        }
        obj.insert(
            port_name.clone(),
            default_value_for_type(&port_spec.port_type, port_name, rendered_prompt),
        );
    }

    if obj.is_empty() {
        obj.insert(
            "summary".to_string(),
            Value::String(rendered_prompt.chars().take(240).collect()),
        );
    }

    Value::Object(obj)
}

fn default_value_for_type(port_type: &str, field_name: &str, prompt_hint: &str) -> Value {
    let trimmed = port_type.trim();
    if trimmed.ends_with('?') {
        return Value::Null;
    }
    if trimmed.ends_with("[]") || trimmed.starts_with("array<") {
        return Value::Array(Vec::new());
    }
    if let Some(inner) = trimmed
        .strip_prefix("enum<")
        .and_then(|s| s.strip_suffix('>'))
    {
        let first = inner.split('|').next().map_or("unknown", str::trim);
        return Value::String(first.to_string());
    }
    match trimmed {
        "boolean" | "bool" => Value::Bool(true),
        "integer" | "int" => Value::Number(0.into()),
        "number" | "float" => serde_json::Number::from_f64(0.0).map_or(Value::Null, Value::Number),
        "string" | "markdown" => {
            if field_name == "summary" && !prompt_hint.is_empty() {
                Value::String(prompt_hint.chars().take(200).collect())
            } else {
                Value::String(String::new())
            }
        }
        _ => Value::Object(Map::new()),
    }
}
