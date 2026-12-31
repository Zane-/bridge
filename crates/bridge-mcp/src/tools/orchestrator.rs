//! Orchestrator observability, run/lease/dispatch control, and multi-model subagent MCP tools.

use std::collections::BTreeSet;
use std::time::Duration;

use bridge_core::{
    AgentRole, BridgeError, BridgeResult, BridgeStore, CreateSubagentTask,
    DEFAULT_SUBAGENT_WAIT_TIMEOUT_SECS, DispatchRouteFilter, DispatchRun, DispatchRunFilter,
    DispatchRunState, HubEvent, MAX_ACTIVE_SUBAGENTS_PER_PARENT, MAX_STEER_CHARS,
    MAX_SUBAGENT_DEPTH, MAX_SUBAGENT_PROMPT_CHARS, MAX_SUBAGENT_ROLE_CHARS,
    MAX_SUBAGENT_WAIT_TIMEOUT_SECS, Message, MessageSource, ORCH_STEER_EXTERNAL_REF_PREFIX,
    PERMITTED_EFFORT_LEVELS, PostMessage, ReadMessagesFilter, SUBAGENT_CHANNEL_PREFIX,
    SUBAGENT_READ_EXTERNAL_REF_PREFIX, SUBAGENT_WORK_EXTERNAL_REF_PREFIX, SYSTEM_AUTHOR_ID,
    SteerMode, SubagentFilter, SubagentStatus, SubagentTask, SubagentWorktreeMode,
    UpdateSubagentTask, is_valid_model_id, subagent_external_ref,
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::broadcast;
use tokio::sync::broadcast::error::{RecvError, TryRecvError};
use tokio::time::{Instant, sleep_until};
use tracing::info;
use uuid::Uuid;

use crate::state::{McpCaller, McpState};
use crate::tools::dispatched_run::{
    ResolvedDispatchedRuns, ensure_all_runs_trusted, resolve_active_worktree_runs,
};
use crate::tools::{parse_args, require_non_empty};

const DEFAULT_RUNS_LIMIT: usize = 30;
const MAX_RUNS_LIMIT: usize = 100;
const DEFAULT_TAIL_EVENTS: usize = 40;
const MAX_TAIL_EVENTS: usize = 200;
const DEFAULT_SESSIONS_LIMIT: usize = 50;
const MAX_SESSIONS_LIMIT: usize = 200;
const DEFAULT_SUBAGENTS_LIMIT: usize = 50;
const MAX_SUBAGENTS_LIMIT: usize = 200;
const SUBAGENT_DETAIL_MESSAGES_LIMIT: usize = 50;
const SUBAGENT_WAIT_REPLY_SCAN_LIMIT: usize = 20;
const MAX_SUBAGENT_WAIT_IDS: usize = 20;
const SHORT_RESULT_SUMMARY_CHARS: usize = 200;

fn clean_opt(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn storage_err(err: impl std::fmt::Display) -> BridgeError {
    BridgeError::Storage(err.to_string())
}

fn require_owner_non_call(caller: &McpCaller) -> BridgeResult<()> {
    if caller.member.is_some() || caller.call.is_some() || caller.held_to.is_some() {
        return Err(BridgeError::Forbidden);
    }
    Ok(())
}

/// Validated orchestrator authority for privileged run-control and subagent mutations.
#[derive(Debug, Clone, Default)]
pub(crate) struct OrchestratorAuthority {
    resolved: Option<ResolvedDispatchedRuns>,
    direct_run_id: Option<String>,
}

impl OrchestratorAuthority {
    /// Returns `true` when `run_id` is one of the caller's own active backing runs.
    #[must_use]
    pub fn is_self_run(&self, run_id: &str) -> bool {
        if self.direct_run_id.as_deref() == Some(run_id) {
            return true;
        }
        self.resolved
            .as_ref()
            .is_some_and(|r| r.contains_run_id(run_id))
    }

    /// Resolves the unambiguous parent dispatch run ID for spawning a subagent on `project_slug`.
    pub fn parent_run_id_for_project(&self, project_slug: &str) -> BridgeResult<Option<String>> {
        if let Some(ref resolved) = self.resolved {
            if let Some(id) = resolved.single_run_id() {
                return Ok(Some(id.to_string()));
            }
            if let Some(id) = resolved.single_run_id_for_project(project_slug) {
                return Ok(Some(id.to_string()));
            }
            return Err(BridgeError::Conflict(format!(
                "multiple concurrent active runs exist on project '{project_slug}'; cannot \
                 attribute subagent parent run unambiguously without X-Bridge-Dispatched-Run"
            )));
        }
        Ok(self.direct_run_id.clone())
    }
}

/// Verifies provenance and authority for privileged orchestrator control and subagent mutations.
///
/// - Rejects remote members (`caller.member.is_some()`), voice call sessions
///   (`caller.call.is_some()`), held turns (`caller.held_to.is_some()`), and read-only callers.
/// - Permits owner `Admin` sessions directly.
/// - For dispatched `Agent` sessions, validates active `WorktreeEdit` run(s) (via explicit
///   `X-Bridge-Dispatched-Run` or fail-closed static-MCP active-run intersection), enforces the
///   hard subagent depth cap (`scope_key` must not start with `"subagent:"`), rejects untrusted
///   triggers (`Discord`/`GitHub`), and requires direct human-origin provenance
///   (`trigger_author_role == Some(Admin)` over `Web|Mcp`).
/// - Permits interactive owner-trusted local CLI/MCP `Agent` sessions (`!caller.dispatched`).
pub(crate) async fn require_orchestrator_authority(
    state: &McpState,
    caller: &McpCaller,
) -> BridgeResult<OrchestratorAuthority> {
    require_owner_non_call(caller)?;
    if !matches!(caller.role, AgentRole::Admin | AgentRole::Agent) {
        return Err(BridgeError::Forbidden);
    }
    if caller.role == AgentRole::Admin {
        return Ok(OrchestratorAuthority {
            resolved: None,
            direct_run_id: caller.dispatched_run_id.clone(),
        });
    }
    if !caller.dispatched {
        return Ok(OrchestratorAuthority::default());
    }

    let resolved = resolve_active_worktree_runs(state, caller, false).await?;
    ensure_all_runs_trusted(state, &resolved.runs).await?;
    let all_human_non_subagent = resolved.runs.iter().all(|run| {
        !run.scope_key.trim().starts_with(SUBAGENT_CHANNEL_PREFIX)
            && run.trigger_author_role == Some(AgentRole::Admin)
            && matches!(run.trigger_source, MessageSource::Web | MessageSource::Mcp)
    });
    if !all_human_non_subagent {
        return Err(BridgeError::Forbidden);
    }
    Ok(OrchestratorAuthority {
        resolved: Some(resolved),
        direct_run_id: None,
    })
}

async fn load_dispatch_run(store: &dyn BridgeStore, run_id: &str) -> BridgeResult<DispatchRun> {
    store
        .get_dispatch_run(run_id)
        .await?
        .ok_or_else(|| BridgeError::NotFound(format!("dispatch run '{run_id}'")))
}

// ---------------------------------------------------------------------------
// 5 Read-Only Observability Tools
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RunsListArgs {
    #[serde(default, alias = "project")]
    project_slug: Option<String>,
    #[serde(default)]
    agent_id: Option<String>,
    #[serde(default)]
    scope_key: Option<String>,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    active_only: bool,
    #[serde(default)]
    limit: Option<usize>,
}

pub(crate) async fn handle_runs_list(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    require_owner_non_call(caller)?;
    let args: RunsListArgs = parse_args(raw)?;
    let run_state = clean_opt(args.state.as_deref())
        .map(|s| s.parse::<DispatchRunState>())
        .transpose()?;
    let limit = args
        .limit
        .unwrap_or(DEFAULT_RUNS_LIMIT)
        .clamp(1, MAX_RUNS_LIMIT);

    let runs = state
        .store
        .query_dispatch_runs(DispatchRunFilter {
            project_slug: clean_opt(args.project_slug.as_deref()),
            agent_id: clean_opt(args.agent_id.as_deref()),
            scope_key: clean_opt(args.scope_key.as_deref()),
            state: run_state,
            active_only: args.active_only,
            limit: Some(limit),
        })
        .await?;
    Ok(json!({ "count": runs.len(), "runs": runs }))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RunInspectArgs {
    run_id: String,
    #[serde(default)]
    tail_events: Option<usize>,
}

pub(crate) async fn handle_run_inspect(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    require_owner_non_call(caller)?;
    let args: RunInspectArgs = parse_args(raw)?;
    let run_id = require_non_empty("run_id", &args.run_id)?;
    let tail = args
        .tail_events
        .unwrap_or(DEFAULT_TAIL_EVENTS)
        .clamp(1, MAX_TAIL_EVENTS);
    let run = load_dispatch_run(state.store.as_ref(), &run_id).await?;
    let (events, has_more) = state.store.list_run_events_tail(&run.id, tail).await?;
    Ok(json!({
        "run": run,
        "events": events,
        "total_events": run.event_count,
        "has_more": has_more,
    }))
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct SessionsListArgs {
    #[serde(default, alias = "project")]
    project_slug: Option<String>,
    #[serde(default)]
    agent_id: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
}

pub(crate) async fn handle_sessions_list(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    require_owner_non_call(caller)?;
    let args: SessionsListArgs = parse_args(raw)?;
    let limit = args
        .limit
        .unwrap_or(DEFAULT_SESSIONS_LIMIT)
        .clamp(1, MAX_SESSIONS_LIMIT);
    let mut sessions = state
        .store
        .list_session_routes(DispatchRouteFilter {
            project_slug: clean_opt(args.project_slug.as_deref()),
            agent_id: clean_opt(args.agent_id.as_deref()),
            scope_key: None,
        })
        .await?;
    sessions.truncate(limit);
    Ok(json!({ "count": sessions.len(), "sessions": sessions }))
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct EmptyArgs {}

pub(crate) async fn handle_leases_status(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    require_owner_non_call(caller)?;
    let _args: EmptyArgs = parse_args(raw)?;
    let snapshot = state.hooks.build_leases_snapshot().await?;
    serde_json::to_value(snapshot).map_err(storage_err)
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct SubagentStatusArgs {
    #[serde(default)]
    subagent_id: Option<String>,
    #[serde(default)]
    parent_run_id: Option<String>,
    #[serde(default, alias = "project")]
    project_slug: Option<String>,
    #[serde(default)]
    active_only: bool,
    #[serde(default)]
    include_messages: Option<bool>,
    #[serde(default)]
    limit: Option<usize>,
}

async fn subagent_detail_response(
    state: &McpState,
    subagent_id: &str,
    include_messages: bool,
    event_limit: usize,
) -> BridgeResult<Value> {
    let sub = state
        .store
        .get_subagent(subagent_id)
        .await?
        .ok_or_else(|| BridgeError::NotFound(format!("subagent '{subagent_id}'")))?;

    let child_run = match sub.child_run_id.as_deref() {
        Some(rid) => state.store.get_dispatch_run(rid).await?,
        None => None,
    };
    let recent_events = match child_run.as_ref() {
        Some(run) => Some(
            state
                .store
                .list_run_events_tail(&run.id, event_limit)
                .await?
                .0,
        ),
        None => None,
    };
    let messages = if include_messages {
        Some(
            state
                .store
                .read_messages(ReadMessagesFilter {
                    project_slug: Some(sub.project_slug.clone()),
                    channel: Some(sub.channel.clone()),
                    since: None,
                    before: None,
                    mention: None,
                    limit: Some(SUBAGENT_DETAIL_MESSAGES_LIMIT),
                    exclude_subagent_channels: false,
                })
                .await?,
        )
    } else {
        None
    };

    let mut out = serde_json::Map::new();
    out.insert(
        "subagent".to_string(),
        serde_json::to_value(&sub).map_err(storage_err)?,
    );
    if let Some(run) = child_run {
        out.insert(
            "child_run".to_string(),
            serde_json::to_value(run).map_err(storage_err)?,
        );
    }
    if let Some(events) = recent_events {
        out.insert(
            "recent_events".to_string(),
            serde_json::to_value(events).map_err(storage_err)?,
        );
    }
    if let Some(msgs) = messages {
        out.insert(
            "messages".to_string(),
            serde_json::to_value(msgs).map_err(storage_err)?,
        );
    }
    Ok(Value::Object(out))
}

pub(crate) async fn handle_subagent_status(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    require_owner_non_call(caller)?;
    let args: SubagentStatusArgs = parse_args(raw)?;
    if let Some(sub_id) = clean_opt(args.subagent_id.as_deref()) {
        let include_messages = args.include_messages.unwrap_or(true);
        let event_limit = args
            .limit
            .unwrap_or(DEFAULT_TAIL_EVENTS)
            .clamp(1, MAX_TAIL_EVENTS);
        return subagent_detail_response(state, &sub_id, include_messages, event_limit).await;
    }

    let limit = args
        .limit
        .unwrap_or(DEFAULT_SUBAGENTS_LIMIT)
        .clamp(1, MAX_SUBAGENTS_LIMIT);
    let subagents = state
        .store
        .list_subagents(SubagentFilter {
            project_slug: clean_opt(args.project_slug.as_deref()),
            parent_run_id: clean_opt(args.parent_run_id.as_deref()),
            parent_agent_id: None,
            target_agent_id: None,
            active_only: args.active_only,
            limit: Some(limit),
        })
        .await?;
    Ok(json!({ "count": subagents.len(), "subagents": subagents }))
}

// ---------------------------------------------------------------------------
// 7 Orchestrator Control & Multi-Model Subagent Tools
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RunCancelArgs {
    run_id: String,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    allow_self: bool,
}

pub(crate) async fn handle_run_cancel(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let authority = require_orchestrator_authority(state, caller).await?;
    let args: RunCancelArgs = parse_args(raw)?;
    let run_id = require_non_empty("run_id", &args.run_id)?;
    let existing = load_dispatch_run(state.store.as_ref(), &run_id).await?;
    if !args.allow_self && authority.is_self_run(&existing.id) {
        return Err(BridgeError::InvalidInput(
            "refusing to cancel the caller's own active dispatch run unless allow_self=true"
                .to_string(),
        ));
    }

    let run = state
        .store
        .request_run_cancel(&existing.id, &caller.agent_id)
        .await?;
    if let Some(reason) = clean_opt(args.reason.as_deref()) {
        let reply_channel = run.reply_channel.trim();
        if !reply_channel.is_empty() && !reply_channel.starts_with(SUBAGENT_CHANNEL_PREFIX) {
            let body = format!(
                "[Run Cancelled] Run {} ({}) cancelled by {}: {reason}",
                run.id, run.agent_id, caller.agent_id
            );
            state
                .post_quietly_as(
                    caller,
                    PostMessage {
                        project_slug: run.project_slug.clone(),
                        channel: reply_channel.to_string(),
                        author_id: caller.agent_id.clone(),
                        author_display: None,
                        author_role: Some(caller.role),
                        body,
                        mentions: Vec::new(),
                        source: caller.message_source(),
                        external_ref: None,
                    },
                )
                .await?;
        }
    }
    Ok(json!({ "run": run }))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RunSteerArgs {
    run_id: String,
    text: String,
    #[serde(default)]
    mode: SteerMode,
}

pub(crate) async fn handle_run_steer(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let _ = require_orchestrator_authority(state, caller).await?;
    let args: RunSteerArgs = parse_args(raw)?;
    let run_id = require_non_empty("run_id", &args.run_id)?;
    let text = require_non_empty("text", &args.text)?;
    if text.chars().count() > MAX_STEER_CHARS {
        return Err(BridgeError::InvalidInput(format!(
            "steer text exceeds {MAX_STEER_CHARS} characters"
        )));
    }
    let existing = load_dispatch_run(state.store.as_ref(), &run_id).await?;
    if existing
        .agent_id
        .trim()
        .eq_ignore_ascii_case(caller.agent_id.trim())
    {
        return Err(BridgeError::InvalidInput(
            "cannot steer your own agent session".to_string(),
        ));
    }
    if existing.reply_channel.trim().is_empty() {
        return Err(BridgeError::Conflict(format!(
            "dispatch run '{}' has no reply channel to steer",
            existing.id
        )));
    }
    if args.mode == SteerMode::Interrupt && existing.state.is_terminal() {
        return Err(BridgeError::Conflict(format!(
            "dispatch run '{}' already finished ({}); use mode 'queue'",
            existing.id, existing.state
        )));
    }
    // Record the Steer event BEFORE requesting cancel so interrupt-cancelled subagent runs
    // always observe the Interrupt steer event during completion sync.
    let (mut run, _events) = state
        .store
        .record_run_steer(&existing.id, &caller.agent_id, &text, args.mode)
        .await?;
    if args.mode == SteerMode::Interrupt {
        run = state
            .store
            .request_run_cancel(&existing.id, &caller.agent_id)
            .await?;
    }
    let message = state
        .store
        .post_message(PostMessage {
            project_slug: run.project_slug.clone(),
            channel: run.reply_channel.clone(),
            author_id: SYSTEM_AUTHOR_ID.to_string(),
            author_display: Some(format!("{} (steer)", caller.agent_id)),
            author_role: Some(AgentRole::Agent),
            body: format!("@{} [steer by {}] {text}", run.agent_id, caller.agent_id),
            mentions: vec![run.agent_id.clone()],
            source: MessageSource::System,
            external_ref: Some(format!(
                "{ORCH_STEER_EXTERNAL_REF_PREFIX}{}:{}",
                run.id,
                Uuid::new_v4()
            )),
        })
        .await?;
    Ok(json!({ "run": run, "message": message }))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct LeaseCancelArgs {
    lease_id: String,
    #[serde(default)]
    reason: Option<String>,
}

pub(crate) async fn handle_lease_cancel(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let _ = require_orchestrator_authority(state, caller).await?;
    let args: LeaseCancelArgs = parse_args(raw)?;
    let lease_id = require_non_empty("lease_id", &args.lease_id)?;
    let reason = clean_opt(args.reason.as_deref());
    let (released, snapshot) = state.hooks.release_build_lease(&lease_id).await?;
    info!(
        actor = %caller.agent_id,
        lease_id = %lease_id,
        released,
        reason = reason.as_deref().unwrap_or(""),
        "orchestrator build lease cancel"
    );
    Ok(json!({
        "lease_id": lease_id,
        "released": released,
        "reason": reason,
        "snapshot": snapshot,
    }))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DispatchPauseArgs {
    paused: bool,
    #[serde(default)]
    reason: Option<String>,
}

pub(crate) async fn handle_dispatch_pause(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let _ = require_orchestrator_authority(state, caller).await?;
    let args: DispatchPauseArgs = parse_args(raw)?;
    let reason = clean_opt(args.reason.as_deref());
    let control = state
        .store
        .set_dispatch_paused(args.paused, &caller.agent_id)
        .await?;
    info!(
        actor = %caller.agent_id,
        paused = control.paused,
        reason = reason.as_deref().unwrap_or(""),
        "orchestrator toggled global dispatch pause"
    );
    Ok(json!({ "control": control, "reason": reason }))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SubagentSpawnArgs {
    #[serde(alias = "project")]
    project_slug: String,
    target_agent_id: String,
    prompt: String,
    #[serde(default)]
    role: Option<String>,
    #[serde(default)]
    parent_item_id: Option<String>,
    #[serde(default)]
    worktree_mode: SubagentWorktreeMode,
    #[serde(default)]
    model_override: Option<String>,
    #[serde(default)]
    effort: Option<String>,
}

fn validate_subagent_spawn_fields(
    args: &SubagentSpawnArgs,
) -> BridgeResult<(Option<String>, Option<String>, Option<String>)> {
    if args.prompt.trim().chars().count() > MAX_SUBAGENT_PROMPT_CHARS {
        return Err(BridgeError::InvalidInput(format!(
            "prompt exceeds maximum length of {MAX_SUBAGENT_PROMPT_CHARS} characters"
        )));
    }
    let role = clean_opt(args.role.as_deref());
    if let Some(ref role_str) = role
        && role_str.chars().count() > MAX_SUBAGENT_ROLE_CHARS
    {
        return Err(BridgeError::InvalidInput(format!(
            "role exceeds maximum length of {MAX_SUBAGENT_ROLE_CHARS} characters"
        )));
    }
    let model_override = clean_opt(args.model_override.as_deref());
    if let Some(ref model) = model_override
        && !is_valid_model_id(model)
    {
        return Err(BridgeError::InvalidInput(format!(
            "invalid model_override '{model}'"
        )));
    }
    let effort = clean_opt(args.effort.as_deref()).map(|e| e.to_ascii_lowercase());
    if let Some(ref eff) = effort
        && !PERMITTED_EFFORT_LEVELS.contains(&eff.as_str())
    {
        return Err(BridgeError::InvalidInput(format!(
            "unsupported effort '{eff}'; expected one of: {}",
            PERMITTED_EFFORT_LEVELS.join(", ")
        )));
    }
    Ok((role, model_override, effort))
}

fn format_subagent_kickoff_body(sub: &SubagentTask) -> String {
    let role_part = sub
        .role
        .as_deref()
        .map_or_default(|r| format!(" · role: {r}"));
    let mode_label = match sub.worktree_mode {
        SubagentWorktreeMode::Isolated => "isolated worktree",
        SubagentWorktreeMode::ReadOnly => "read-only",
    };
    format!(
        "@{} [Subagent {}] delegated by {}{} ({})\n\n{}",
        sub.target_agent_id, sub.id, sub.parent_agent_id, role_part, mode_label, sub.prompt
    )
}

pub(crate) async fn handle_subagent_spawn(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let authority = require_orchestrator_authority(state, caller).await?;
    let args: SubagentSpawnArgs = parse_args(raw)?;
    let project_slug = require_non_empty("project_slug", &args.project_slug)?;
    let parent_run_id = authority.parent_run_id_for_project(&project_slug)?;
    let target_agent_id = require_non_empty(
        "target_agent_id",
        args.target_agent_id.trim().trim_start_matches('@'),
    )?;
    let prompt = require_non_empty("prompt", &args.prompt)?;
    let (role, model_override, effort) = validate_subagent_spawn_fields(&args)?;
    let parent_item_id = clean_opt(args.parent_item_id.as_deref());

    if state.store.get_project(&project_slug).await?.is_none() {
        return Err(BridgeError::NotFound(format!("project '{project_slug}'")));
    }
    state
        .hooks
        .validate_subagent_target(&project_slug, &target_agent_id)
        .await?;

    let active = state
        .store
        .count_active_subagents_for_parent(parent_run_id.as_deref(), &caller.agent_id)
        .await?;
    if active >= MAX_ACTIVE_SUBAGENTS_PER_PARENT {
        return Err(BridgeError::Conflict(format!(
            "active subagent limit reached ({active}/{MAX_ACTIVE_SUBAGENTS_PER_PARENT}); wait for \
             or cancel an existing subagent before spawning another"
        )));
    }

    let sub = state
        .store
        .create_subagent(CreateSubagentTask {
            id: None,
            project_slug: project_slug.clone(),
            parent_run_id,
            parent_agent_id: caller.agent_id.clone(),
            parent_item_id,
            target_agent_id: target_agent_id.clone(),
            role,
            prompt,
            worktree_mode: args.worktree_mode,
            model_override,
            effort,
            depth: MAX_SUBAGENT_DEPTH,
        })
        .await?;

    let kickoff_post = PostMessage {
        project_slug,
        channel: sub.channel.clone(),
        author_id: SYSTEM_AUTHOR_ID.to_string(),
        author_display: Some("Bridge".to_string()),
        author_role: Some(AgentRole::Agent),
        body: format_subagent_kickoff_body(&sub),
        mentions: vec![target_agent_id],
        source: MessageSource::System,
        external_ref: Some(subagent_external_ref(&sub.id, sub.worktree_mode)),
    };
    let kickoff = match state.store.post_message(kickoff_post).await {
        Ok(msg) => msg,
        Err(err) => {
            let _ = state
                .store
                .update_subagent(
                    &sub.id,
                    UpdateSubagentTask {
                        status: Some(SubagentStatus::Failed),
                        error: Some(Some(format!("failed to post kickoff message: {err}"))),
                        ..UpdateSubagentTask::default()
                    },
                )
                .await;
            return Err(err);
        }
    };

    Ok(json!({
        "subagent": sub,
        "kickoff_message_seq": kickoff.seq,
    }))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SubagentWaitArgs {
    subagent_ids: Vec<String>,
    #[serde(default)]
    wait_all: bool,
    #[serde(default)]
    timeout_secs: Option<u64>,
}

fn parse_wait_ids(raw_ids: Vec<String>) -> BridgeResult<Vec<String>> {
    if raw_ids.is_empty() {
        return Err(BridgeError::InvalidInput(
            "'subagent_ids' must contain at least one subagent ID".to_string(),
        ));
    }
    if raw_ids.len() > MAX_SUBAGENT_WAIT_IDS {
        return Err(BridgeError::InvalidInput(format!(
            "'subagent_ids' exceeds maximum of {MAX_SUBAGENT_WAIT_IDS} IDs"
        )));
    }
    let mut seen = BTreeSet::new();
    let mut ids = Vec::with_capacity(raw_ids.len());
    for raw in raw_ids {
        let id = require_non_empty("subagent_ids", &raw)?;
        if seen.insert(id.clone()) {
            ids.push(id);
        }
    }
    Ok(ids)
}

async fn load_watched_subagents(
    store: &dyn BridgeStore,
    ids: &[String],
) -> BridgeResult<Vec<SubagentTask>> {
    let mut out = Vec::with_capacity(ids.len());
    for id in ids {
        let sub = store
            .get_subagent(id)
            .await?
            .ok_or_else(|| BridgeError::NotFound(format!("subagent '{id}'")))?;
        out.push(sub);
    }
    Ok(out)
}

fn is_wait_ready(subagents: &[SubagentTask], wait_all: bool) -> bool {
    if wait_all {
        subagents.iter().all(|s| s.status.is_terminal())
    } else {
        subagents.iter().any(|s| s.status.is_terminal())
    }
}

fn apply_subagent_update(subagents: &mut [SubagentTask], updated: SubagentTask) -> bool {
    if let Some(slot) = subagents.iter_mut().find(|s| s.id == updated.id) {
        *slot = updated;
        true
    } else {
        false
    }
}

fn drain_subagent_updates(
    rx: &mut broadcast::Receiver<HubEvent>,
    subagents: &mut [SubagentTask],
) -> bool {
    let mut lagged = false;
    loop {
        match rx.try_recv() {
            Ok(HubEvent::SubagentUpdated(updated)) => {
                let _ = apply_subagent_update(subagents, updated);
            }
            Ok(_) => {}
            Err(TryRecvError::Empty | TryRecvError::Closed) => break,
            Err(TryRecvError::Lagged(_)) => {
                lagged = true;
                break;
            }
        }
    }
    lagged
}

fn is_kickoff_message(msg: &Message) -> bool {
    msg.author_id.trim().eq_ignore_ascii_case(SYSTEM_AUTHOR_ID)
        || msg.external_ref.as_deref().is_some_and(|r| {
            r.starts_with(SUBAGENT_WORK_EXTERNAL_REF_PREFIX)
                || r.starts_with(SUBAGENT_READ_EXTERNAL_REF_PREFIX)
                || r.starts_with(ORCH_STEER_EXTERNAL_REF_PREFIX)
        })
}

async fn latest_subagent_reply(
    store: &dyn BridgeStore,
    sub: &SubagentTask,
) -> BridgeResult<Option<Message>> {
    let messages = store
        .read_messages(ReadMessagesFilter {
            project_slug: Some(sub.project_slug.clone()),
            channel: Some(sub.channel.clone()),
            since: None,
            before: None,
            mention: None,
            limit: Some(SUBAGENT_WAIT_REPLY_SCAN_LIMIT),
            exclude_subagent_channels: false,
        })
        .await?;
    let mut fallback: Option<Message> = None;
    for msg in messages.into_iter().rev() {
        if is_kickoff_message(&msg) || msg.body.trim().is_empty() {
            continue;
        }
        if msg
            .author_id
            .trim()
            .eq_ignore_ascii_case(sub.target_agent_id.trim())
        {
            return Ok(Some(msg));
        }
        if fallback.is_none() {
            fallback = Some(msg);
        }
    }
    Ok(fallback)
}

async fn build_wait_payload(
    store: &dyn BridgeStore,
    subagents: &[SubagentTask],
    ready: bool,
    timed_out: bool,
) -> BridgeResult<Value> {
    let mut items = Vec::with_capacity(subagents.len());
    for sub in subagents {
        let mut val = serde_json::to_value(sub).map_err(storage_err)?;
        let needs_reply = sub.status.is_terminal()
            && sub
                .result_summary
                .as_deref()
                .is_none_or(|s| s.trim().chars().count() < SHORT_RESULT_SUMMARY_CHARS);
        if needs_reply
            && let Some(reply) = latest_subagent_reply(store, sub).await?
            && let Some(obj) = val.as_object_mut()
        {
            obj.insert(
                "latest_reply".to_string(),
                serde_json::to_value(reply).map_err(storage_err)?,
            );
        }
        items.push(val);
    }
    Ok(json!({
        "ready": ready,
        "timed_out": timed_out,
        "subagents": items,
    }))
}

pub(crate) async fn handle_subagent_wait(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    require_owner_non_call(caller)?;
    let args: SubagentWaitArgs = parse_args(raw)?;
    let ids = parse_wait_ids(args.subagent_ids)?;
    let timeout_secs = args
        .timeout_secs
        .unwrap_or(DEFAULT_SUBAGENT_WAIT_TIMEOUT_SECS)
        .clamp(1, MAX_SUBAGENT_WAIT_TIMEOUT_SECS);

    // Subscribe BEFORE loading initial subagent rows so zero transitions in the gap can be missed.
    let mut rx = state.store.subscribe();
    let mut subagents = load_watched_subagents(state.store.as_ref(), &ids).await?;
    if is_wait_ready(&subagents, args.wait_all) {
        return build_wait_payload(state.store.as_ref(), &subagents, true, false).await;
    }

    let sleep = sleep_until(Instant::now() + Duration::from_secs(timeout_secs));
    tokio::pin!(sleep);

    loop {
        tokio::select! {
            biased;
            () = &mut sleep => {
                subagents = load_watched_subagents(state.store.as_ref(), &ids).await?;
                let ready = is_wait_ready(&subagents, args.wait_all);
                return build_wait_payload(state.store.as_ref(), &subagents, ready, !ready).await;
            }
            recv_res = rx.recv() => {
                match recv_res {
                    Ok(HubEvent::SubagentUpdated(updated)) => {
                        if apply_subagent_update(&mut subagents, updated)
                            && drain_subagent_updates(&mut rx, &mut subagents)
                        {
                            subagents =
                                load_watched_subagents(state.store.as_ref(), &ids).await?;
                        }
                        if is_wait_ready(&subagents, args.wait_all) {
                            return build_wait_payload(
                                state.store.as_ref(),
                                &subagents,
                                true,
                                false,
                            )
                            .await;
                        }
                    }
                    Ok(_) => {}
                    Err(RecvError::Lagged(_)) => {
                        subagents = load_watched_subagents(state.store.as_ref(), &ids).await?;
                        if is_wait_ready(&subagents, args.wait_all) {
                            return build_wait_payload(
                                state.store.as_ref(),
                                &subagents,
                                true,
                                false,
                            )
                            .await;
                        }
                    }
                    Err(RecvError::Closed) => {
                        subagents = load_watched_subagents(state.store.as_ref(), &ids).await?;
                        let ready = is_wait_ready(&subagents, args.wait_all);
                        return build_wait_payload(
                            state.store.as_ref(),
                            &subagents,
                            ready,
                            !ready,
                        )
                        .await;
                    }
                }
            }
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SubagentCancelArgs {
    subagent_id: String,
    #[serde(default)]
    reason: Option<String>,
}

pub(crate) async fn handle_subagent_cancel(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let _ = require_orchestrator_authority(state, caller).await?;
    let args: SubagentCancelArgs = parse_args(raw)?;
    let subagent_id = require_non_empty("subagent_id", &args.subagent_id)?;
    let reason = clean_opt(args.reason.as_deref());
    let sub = state
        .store
        .cancel_subagent(&subagent_id, &caller.agent_id, reason.as_deref())
        .await?;
    Ok(json!({ "subagent": sub }))
}
