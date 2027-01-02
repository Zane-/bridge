//! MCP tool definitions, handlers, and shared RBAC authorization helpers for Goals.

use std::collections::BTreeMap;

use bridge_core::{
    AddGoalLink, AgentRole, BridgeError, BridgeResult, CreateGoal, CreateProjectMemory,
    DEFAULT_GOAL_EVIDENCE_LIMIT, DEFAULT_GOAL_EXPERIMENTS_LIMIT, DEFAULT_MEMORY_PRIORITY,
    GoalChecklistItem, GoalDirection, GoalEvidenceSource, GoalExperiment, GoalExperimentStatus,
    GoalFilter, GoalKind, GoalLinkKind, GoalMeetingRecap, GoalMeetingStatus, GoalStatus,
    MAX_GOAL_ATTACHMENT_IDS, MAX_GOAL_EXPERIMENT_HYPOTHESIS_CHARS, MAX_GOAL_EXPERIMENT_NOTES_CHARS,
    MAX_GOAL_EXPERIMENT_TITLE_CHARS, MAX_GOAL_EXPERIMENTS_LIMIT, MAX_GOAL_STEERING_FOCUS_CHARS,
    MAX_GOAL_STEP_ITEM_IDS, MAX_GOAL_STEP_PROOF_CHARS, MAX_GOAL_STEP_SUMMARY_CHARS,
    MAX_MEMORY_BODY_CHARS, MAX_MEMORY_SLUG_CHARS, MAX_MEMORY_TITLE_CHARS, MemberRole,
    MemoryConfidence, MemoryLink, MemoryLinkRel, MemoryRecallMode, MemoryScope, MemorySource,
    ProjectMemory, RecordGoalEvidence, SubmitGoalStep, UpdateGoal, UpsertGoalExperiment,
    slugify_memory_title,
};
pub use bridge_core::{authorize_goal_create, authorize_goal_evidence, authorize_goal_update};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::protocol::ToolDefinition;
use crate::state::{McpCaller, McpState};
use crate::tools::{parse_args, require_non_empty};

const GOAL_GET_MEETINGS_LIMIT: usize = 5;
const GOAL_GET_EXPERIMENTS_LIMIT: usize = 20;
const MAX_MEETING_RECAP_SUMMARY_CHARS: usize = 4_000;
const MAX_MEETING_RECAP_ITEM_CHARS: usize = 500;
const MAX_MEETING_RECAP_LIST_ITEMS: usize = 50;

fn goal_kind_schema() -> Value {
    json!({ "type": "string", "enum": ["numeric", "checklist"] })
}

fn goal_status_schema() -> Value {
    json!({ "type": "string", "enum": ["draft", "active", "met", "stalled", "paused", "archived"] })
}

fn goal_direction_schema() -> Value {
    json!({ "type": "string", "enum": ["lower", "higher"] })
}

fn goal_link_kind_schema() -> Value {
    json!({ "type": "string", "enum": ["milestone", "item", "thread"] })
}

fn goal_cadence_schema() -> Value {
    json!({ "type": "string", "enum": ["manual", "every_6h", "daily", "on_merge"] })
}

fn goal_experiment_status_schema() -> Value {
    json!({
        "type": "string",
        "enum": ["proposed", "running", "kept", "discarded", "inconclusive"]
    })
}

fn goal_step_submit_tool_definition() -> ToolDefinition {
    ToolDefinition {
        name: "bridge_goal_step_submit".to_string(),
        description: "Submit a qualitative checklist step on a goal for one-tap human sign-off. Creates (or reuses) a deduplicated 'goal_step_signoff' Decision card so the human can verify & check off the step or request iteration.".to_string(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "goal_id": { "type": "string", "description": "Target checklist goal ID." },
                "checklist_item_id": { "type": "string", "description": "Checklist item ID on the goal to submit for human verification." },
                "summary": { "type": "string", "maxLength": MAX_GOAL_STEP_SUMMARY_CHARS, "description": "Concise summary of what was accomplished and verified." },
                "proof": { "type": "string", "maxLength": MAX_GOAL_STEP_PROOF_CHARS, "description": "Optional commit SHA, test output, or proof link." },
                "attachment_ids": {
                    "type": "array",
                    "items": { "type": "string" },
                    "maxItems": MAX_GOAL_ATTACHMENT_IDS,
                    "description": "Optional same-project attachment IDs (screenshots, recordings, logs)."
                },
                "item_ids": {
                    "type": "array",
                    "items": { "type": "string" },
                    "maxItems": MAX_GOAL_STEP_ITEM_IDS,
                    "description": "Optional same-project work item IDs backing this checklist step."
                }
            },
            "required": ["goal_id", "checklist_item_id", "summary"],
            "additionalProperties": false
        }),
    }
}

fn goal_experiment_upsert_tool_definition() -> ToolDefinition {
    ToolDefinition {
        name: "bridge_goal_experiment_upsert".to_string(),
        description: "Create a new structured experiment on a goal (omit experiment_id) or update an existing experiment (provide experiment_id). When an experiment reaches status 'kept' or 'discarded' with non-empty outcome_notes and has no linked memory yet, the hub automatically captures an Ambient ProjectMemory ('decision' for kept, 'gotcha' for discarded) linked to the goal and stores its memory_id idempotently.".to_string(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "experiment_id": { "type": "string", "description": "Existing experiment ID to update; omit to create." },
                "goal_id": { "type": "string", "description": "Owning goal ID." },
                "title": { "type": "string", "maxLength": MAX_GOAL_EXPERIMENT_TITLE_CHARS, "description": "Concise experiment title (required when creating)." },
                "hypothesis": { "type": "string", "maxLength": MAX_GOAL_EXPERIMENT_HYPOTHESIS_CHARS, "description": "Expected impact or hypothesis being tested." },
                "status": goal_experiment_status_schema(),
                "branch": { "type": "string", "maxLength": 256, "description": "Optional git branch where the experiment ran." },
                "item_id": { "type": "string", "description": "Optional same-project work item ID." },
                "pr_number": { "type": "integer", "minimum": 1, "description": "Optional GitHub PR number." },
                "baseline_value": { "type": "number", "description": "Optional baseline metric value." },
                "result_value": { "type": "number", "description": "Optional observed result metric value." },
                "attachment_ids": {
                    "type": "array",
                    "items": { "type": "string" },
                    "maxItems": MAX_GOAL_ATTACHMENT_IDS,
                    "description": "Optional same-project attachment IDs (charts, profiles, logs)."
                },
                "outcome_notes": { "type": "string", "maxLength": MAX_GOAL_EXPERIMENT_NOTES_CHARS, "description": "Observed outcome and lessons learned; triggers automatic ProjectMemory capture on 'kept'/'discarded'." }
            },
            "required": ["goal_id"],
            "additionalProperties": false
        }),
    }
}

fn goal_experiment_list_tool_definition() -> ToolDefinition {
    ToolDefinition {
        name: "bridge_goal_experiment_list".to_string(),
        description: "List structured experiments tracked under a goal (read-only; available in discussion rounds), optionally filtered by status.".to_string(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "goal_id": { "type": "string", "description": "Target goal ID." },
                "status": goal_experiment_status_schema(),
                "limit": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": MAX_GOAL_EXPERIMENTS_LIMIT,
                    "description": "Maximum experiments to return (default 100)."
                }
            },
            "required": ["goal_id"],
            "additionalProperties": false
        }),
    }
}

fn goal_meeting_finalize_tool_definition() -> ToolDefinition {
    let string_list = |description: &str, max_items: usize| {
        json!({
            "type": "array",
            "items": { "type": "string", "maxLength": MAX_MEETING_RECAP_ITEM_CHARS },
            "maxItems": max_items,
            "description": description
        })
    };
    ToolDefinition {
        name: "bridge_goal_meeting_finalize".to_string(),
        description: "Record the structured GoalMeetingRecap for an active Goal Meeting (in 'committing' or 'discussing' state) and mark the meeting completed.".to_string(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "meeting_id": { "type": "string", "description": "Active Goal Meeting ID to finalize." },
                "summary": { "type": "string", "maxLength": MAX_MEETING_RECAP_SUMMARY_CHARS, "description": "Concise synthesis of the meeting outcome." },
                "decisions": string_list("Concrete decisions agreed upon.", MAX_MEETING_RECAP_LIST_ITEMS),
                "tasks_created": string_list("Tasks or milestones created/updated by the Scribe.", MAX_MEETING_RECAP_LIST_ITEMS),
                "blockers": string_list("Active blockers surfaced during discussion.", MAX_MEETING_RECAP_LIST_ITEMS),
                "experiments_proposed": string_list("Experiments proposed or queued.", MAX_MEETING_RECAP_LIST_ITEMS),
                "needs_human": string_list("Items requiring human operator input or approval.", MAX_MEETING_RECAP_LIST_ITEMS)
            },
            "required": ["meeting_id", "summary"],
            "additionalProperties": false
        }),
    }
}

fn goal_checklist_item_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "id": { "type": "string" },
            "text": { "type": "string", "maxLength": 300 },
            "done": { "type": "boolean" },
            "proof": { "type": "string", "maxLength": 500 }
        },
        "required": ["text"],
        "additionalProperties": false
    })
}

fn goal_upsert_tool_definition() -> ToolDefinition {
    ToolDefinition {
        name: "bridge_goal_upsert".to_string(),
        description: "Create a new goal (omit goal_id) or update an existing goal (provide goal_id). Creating a goal without an explicit thread_id — or passing an ephemeral 'goal-draft' crafting session thread_id — automatically creates and binds a dedicated visible forum thread in category 'goals' (returned as thread_id) and archives the draft session; use that tracking thread for goal planning, progress rollups, and coordination instead of #general. Never accepts current_value — only hub-measured evidence backed by a passing verification run advances progress. Non-admins create draft goals, cannot activate/met/archive goals, cannot lock-change metrics after draft, cannot tick qualitative checklist items, and cannot set or clear steering_focus.".to_string(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "goal_id": { "type": "string", "description": "Existing goal ID to update; omit to create." },
                "project_slug": { "type": "string", "description": "Required when creating a goal." },
                "title": { "type": "string", "maxLength": 200 },
                "statement": { "type": "string", "maxLength": 4000 },
                "kind": goal_kind_schema(),
                "status": goal_status_schema(),
                "metric_name": { "type": "string", "maxLength": 100 },
                "clear_metric_name": { "type": "boolean" },
                "metric_unit": { "type": "string", "maxLength": 32 },
                "clear_metric_unit": { "type": "boolean" },
                "direction": goal_direction_schema(),
                "verify_suite": { "type": "string", "maxLength": 64, "description": "Name of an admin-defined verification suite producing measurements." },
                "clear_verify_suite": { "type": "boolean" },
                "baseline_value": { "type": "number" },
                "clear_baseline_value": { "type": "boolean" },
                "target_value": { "type": "number" },
                "clear_target_value": { "type": "boolean" },
                "checklist": { "type": "array", "items": goal_checklist_item_schema(), "maxItems": 50 },
                "daily_turn_budget": { "type": "integer", "minimum": 1, "maximum": 500 },
                "checkin_cadence": goal_cadence_schema(),
                "stop_after_flat_checkins": { "type": "integer", "minimum": 1, "maximum": 50 },
                "thread_id": { "type": "string" },
                "clear_thread_id": { "type": "boolean" },
                "steering_focus": {
                    "type": "string",
                    "maxLength": MAX_GOAL_STEERING_FOCUS_CHARS,
                    "description": "Optional live operator priority directive guiding agents and meetings on this goal (admin-only)."
                },
                "clear_steering_focus": {
                    "type": "boolean",
                    "description": "Clear the operator steering_focus directive on an existing goal (admin-only)."
                }
            },
            "required": [],
            "additionalProperties": false
        }),
    }
}

pub(crate) fn goal_tool_definitions() -> Vec<ToolDefinition> {
    let mk = |name: &str, description: &str, input_schema: Value| ToolDefinition {
        name: name.to_string(),
        description: description.to_string(),
        input_schema,
    };
    vec![
        mk(
            "bridge_goal_list",
            "List project goals with links and server-computed progress (log scale automatically for >=10x numeric ratios).",
            json!({
                "type": "object",
                "properties": {
                    "project_slug": { "type": "string", "description": "Owning project slug." },
                    "status": goal_status_schema()
                },
                "required": ["project_slug"],
                "additionalProperties": false
            }),
        ),
        mk(
            "bridge_goal_get",
            "Fetch a single goal with its links, server-computed progress, live UTC-day turn spend (goal.turns_used_today and per-agent goal.turns_by_agent), the operator's live priority directive (goal.steering_focus — always honor it first!), evidence timeline, meeting configs, active/recent meetings, checklist step submissions, and recent experiments.",
            json!({
                "type": "object",
                "properties": {
                    "goal_id": { "type": "string", "description": "Target goal ID." },
                    "include_evidence": { "type": "boolean", "description": "Include append-only evidence history (default true)." },
                    "evidence_limit": { "type": "integer", "minimum": 1, "maximum": 500, "description": "Maximum evidence rows (default 100)." }
                },
                "required": ["goal_id"],
                "additionalProperties": false
            }),
        ),
        goal_upsert_tool_definition(),
        mk(
            "bridge_goal_link",
            "Add or remove a same-project many-to-many link between a goal and a milestone, work item, or forum thread. For qualitative checklist goals, pass checklist_item_id on bridge_goal_link to associate the task or milestone with its checklist step, and call bridge_goal_step_submit with proof/attachments when the step is ready for human sign-off. Linking a work item or milestone makes PRs for linked items and their subtasks need an approval card to merge unless auto-merge is enabled on the goal; removing the link does not lift that.",
            json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["add", "remove"] },
                    "goal_id": { "type": "string" },
                    "target_kind": goal_link_kind_schema(),
                    "target_id": { "type": "string" },
                    "checklist_item_id": { "type": "string", "description": "Optional checklist item ID on a checklist goal that this linked task or milestone targets." }
                },
                "required": ["action", "goal_id", "target_kind", "target_id"],
                "additionalProperties": false
            }),
        ),
        mk(
            "bridge_goal_evidence_record",
            "Append an immutable evidence checkpoint to a goal. Agents record 'hypothesis' entries (never move progress). Only admins/hub may record 'hub_measured' entries, which require a passing same-project verification_run_id and advance current_value atomically.",
            json!({
                "type": "object",
                "properties": {
                    "goal_id": { "type": "string" },
                    "source": { "type": "string", "enum": ["hypothesis", "hub_measured"] },
                    "value": { "type": "number" },
                    "verification_run_id": { "type": "string", "description": "Passing verification run ID (required for hub_measured)." },
                    "commit_sha": { "type": "string", "minLength": 40, "maxLength": 40 },
                    "attachment_id": { "type": "string" },
                    "summary": { "type": "string", "maxLength": 2000 }
                },
                "required": ["goal_id", "source"],
                "additionalProperties": false
            }),
        ),
        goal_step_submit_tool_definition(),
        goal_experiment_upsert_tool_definition(),
        goal_experiment_list_tool_definition(),
        goal_meeting_finalize_tool_definition(),
    ]
}

#[derive(Debug, Deserialize)]
struct GoalListArgs {
    project_slug: String,
    #[serde(default)]
    status: Option<GoalStatus>,
}

pub(crate) async fn handle_goal_list(state: &McpState, raw: Value) -> BridgeResult<Value> {
    let args: GoalListArgs = parse_args(raw)?;
    let goals = state
        .store
        .list_goals(GoalFilter {
            project_slug: require_non_empty("project_slug", &args.project_slug)?,
            status: args.status,
        })
        .await?;
    Ok(json!({ "count": goals.len(), "goals": goals }))
}

#[derive(Debug, Deserialize)]
struct GoalGetArgs {
    goal_id: String,
    #[serde(default = "default_true")]
    include_evidence: bool,
    #[serde(default)]
    evidence_limit: Option<usize>,
}

const fn default_true() -> bool {
    true
}

pub(crate) async fn handle_goal_get(state: &McpState, raw: Value) -> BridgeResult<Value> {
    let args: GoalGetArgs = parse_args(raw)?;
    let goal_id = require_non_empty("goal_id", &args.goal_id)?;
    let goal = state
        .store
        .get_goal(&goal_id)
        .await?
        .ok_or_else(|| BridgeError::NotFound(format!("goal '{goal_id}'")))?;
    let evidence = if args.include_evidence {
        state
            .store
            .list_goal_evidence(
                &goal.id,
                None,
                args.evidence_limit.unwrap_or(DEFAULT_GOAL_EVIDENCE_LIMIT),
            )
            .await?
    } else {
        Vec::new()
    };
    let meeting_configs = state.store.list_goal_meeting_configs(&goal.id).await?;
    let meetings = state
        .store
        .list_goal_meetings(&goal.id, GOAL_GET_MEETINGS_LIMIT)
        .await?;
    let active_meeting = meetings.iter().find(|m| m.status.is_active()).cloned();
    let step_submissions = state
        .store
        .list_goal_step_submissions(&goal.id, None)
        .await?;
    let experiments = state
        .store
        .list_goal_experiments(&goal.id, None, GOAL_GET_EXPERIMENTS_LIMIT)
        .await?;
    Ok(json!({
        "goal": goal,
        "evidence": evidence,
        "meeting_configs": meeting_configs,
        "active_meeting": active_meeting,
        "meetings": meetings,
        "step_submissions": step_submissions,
        "experiments": experiments,
    }))
}

#[derive(Debug, Deserialize)]
#[allow(clippy::struct_excessive_bools)]
struct GoalUpsertArgs {
    #[serde(default)]
    goal_id: Option<String>,
    #[serde(default)]
    project_slug: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    statement: Option<String>,
    #[serde(default)]
    kind: Option<GoalKind>,
    #[serde(default)]
    status: Option<GoalStatus>,
    #[serde(default)]
    metric_name: Option<String>,
    #[serde(default)]
    clear_metric_name: bool,
    #[serde(default)]
    metric_unit: Option<String>,
    #[serde(default)]
    clear_metric_unit: bool,
    #[serde(default)]
    direction: Option<GoalDirection>,
    #[serde(default)]
    verify_suite: Option<String>,
    #[serde(default)]
    clear_verify_suite: bool,
    #[serde(default)]
    baseline_value: Option<f64>,
    #[serde(default)]
    clear_baseline_value: bool,
    #[serde(default)]
    target_value: Option<f64>,
    #[serde(default)]
    clear_target_value: bool,
    #[serde(default)]
    checklist: Option<Vec<GoalChecklistItem>>,
    #[serde(default)]
    daily_turn_budget: Option<u32>,
    #[serde(default)]
    checkin_cadence: Option<bridge_core::GoalCheckinCadence>,
    #[serde(default)]
    stop_after_flat_checkins: Option<u32>,
    #[serde(default)]
    thread_id: Option<String>,
    #[serde(default)]
    clear_thread_id: bool,
    #[serde(default)]
    steering_focus: Option<String>,
    #[serde(default)]
    clear_steering_focus: bool,
}

async fn create_goal_from_upsert_args(
    state: &McpState,
    caller: &McpCaller,
    args: GoalUpsertArgs,
) -> BridgeResult<Value> {
    if args.steering_focus.is_some() || args.clear_steering_focus {
        if !caller.role.is_admin() {
            return Err(BridgeError::Forbidden);
        }
        if let Some(ref focus) = args.steering_focus
            && focus.trim().chars().count() > MAX_GOAL_STEERING_FOCUS_CHARS
        {
            return Err(BridgeError::InvalidInput(format!(
                "steering_focus exceeds {MAX_GOAL_STEERING_FOCUS_CHARS} characters"
            )));
        }
    }
    let project_slug =
        require_non_empty("project_slug", args.project_slug.as_deref().unwrap_or(""))?;
    let title = require_non_empty("title", args.title.as_deref().unwrap_or(""))?;
    let kind = args.kind.unwrap_or_default();
    let checklist = args.checklist.unwrap_or_default();
    let status = authorize_goal_create(caller.role.is_admin(), args.status, kind, &checklist)?;
    let goal = state
        .store
        .create_goal(CreateGoal {
            project_slug,
            title,
            statement: args.statement.unwrap_or_default(),
            kind,
            status: Some(status),
            metric_name: args.metric_name,
            metric_unit: args.metric_unit,
            direction: args.direction,
            verify_suite: args.verify_suite,
            baseline_value: args.baseline_value,
            target_value: args.target_value,
            checklist,
            daily_turn_budget: args.daily_turn_budget,
            checkin_cadence: args.checkin_cadence,
            stop_after_flat_checkins: args.stop_after_flat_checkins,
            thread_id: args.thread_id,
            created_by: caller.agent_id.clone(),
        })
        .await?;
    let goal = if args.steering_focus.is_some() && !args.clear_steering_focus {
        state
            .store
            .update_goal(
                &goal.id,
                UpdateGoal {
                    steering_focus: args.steering_focus,
                    ..Default::default()
                },
                &caller.agent_id,
                caller.role.is_admin(),
            )
            .await?
    } else {
        goal
    };
    serde_json::to_value(goal).map_err(|err| BridgeError::Storage(err.to_string()))
}

pub(crate) async fn handle_goal_upsert(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: GoalUpsertArgs = parse_args(raw)?;
    if let Some(goal_id) = args
        .goal_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let patch = UpdateGoal {
            title: args.title,
            statement: args.statement,
            status: args.status,
            metric_name: args.metric_name,
            clear_metric_name: args.clear_metric_name,
            metric_unit: args.metric_unit,
            clear_metric_unit: args.clear_metric_unit,
            direction: args.direction,
            verify_suite: args.verify_suite,
            clear_verify_suite: args.clear_verify_suite,
            baseline_value: args.baseline_value,
            clear_baseline_value: args.clear_baseline_value,
            target_value: args.target_value,
            clear_target_value: args.clear_target_value,
            checklist: args.checklist,
            daily_turn_budget: args.daily_turn_budget,
            checkin_cadence: args.checkin_cadence,
            stop_after_flat_checkins: args.stop_after_flat_checkins,
            thread_id: args.thread_id,
            clear_thread_id: args.clear_thread_id,
            steering_focus: args.steering_focus,
            clear_steering_focus: args.clear_steering_focus,
        };
        let goal = state
            .store
            .update_goal(goal_id, patch, &caller.agent_id, caller.role.is_admin())
            .await?;
        return serde_json::to_value(goal).map_err(|err| BridgeError::Storage(err.to_string()));
    }

    create_goal_from_upsert_args(state, caller, args).await
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum LinkAction {
    Add,
    Remove,
}

#[derive(Debug, Deserialize)]
struct GoalLinkArgs {
    action: LinkAction,
    goal_id: String,
    target_kind: GoalLinkKind,
    target_id: String,
    #[serde(default)]
    checklist_item_id: Option<String>,
}

pub(crate) async fn handle_goal_link(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: GoalLinkArgs = parse_args(raw)?;
    let goal_id = require_non_empty("goal_id", &args.goal_id)?;
    let target_id = require_non_empty("target_id", &args.target_id)?;
    let checklist_item_id = clean_opt(args.checklist_item_id.as_deref());
    match args.action {
        LinkAction::Add => {
            let link = state
                .store
                .add_goal_link(AddGoalLink {
                    goal_id,
                    target_kind: args.target_kind,
                    target_id,
                    checklist_item_id,
                    created_by: caller.agent_id.clone(),
                })
                .await?;
            Ok(json!({ "action": "added", "link": link }))
        }
        LinkAction::Remove => {
            let (_, removed) = state
                .store
                .remove_goal_link(&goal_id, args.target_kind, &target_id)
                .await?;
            Ok(json!({
                "action": "removed",
                "goal_id": goal_id,
                "target_kind": args.target_kind,
                "target_id": target_id,
                "removed": removed
            }))
        }
    }
}

#[derive(Debug, Deserialize)]
struct GoalEvidenceArgs {
    goal_id: String,
    source: GoalEvidenceSource,
    #[serde(default)]
    value: Option<f64>,
    #[serde(default)]
    verification_run_id: Option<String>,
    #[serde(default)]
    commit_sha: Option<String>,
    #[serde(default)]
    attachment_id: Option<String>,
    #[serde(default)]
    summary: String,
}

pub(crate) async fn handle_goal_evidence_record(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: GoalEvidenceArgs = parse_args(raw)?;
    authorize_goal_evidence(caller.role.is_admin(), args.source)?;
    let (evidence, goal) = state
        .store
        .record_goal_evidence(RecordGoalEvidence {
            goal_id: require_non_empty("goal_id", &args.goal_id)?,
            source: args.source,
            value: args.value,
            verification_run_id: args.verification_run_id,
            commit_sha: args.commit_sha,
            attachment_id: args.attachment_id,
            summary: args.summary,
            recorded_by: caller.agent_id.clone(),
        })
        .await?;
    Ok(json!({ "evidence": evidence, "goal": goal }))
}

fn clean_opt(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    text.chars()
        .take(max_chars)
        .collect::<String>()
        .trim_end()
        .to_string()
}

fn format_metric_value(value: f64) -> String {
    if value.fract() == 0.0 && value.abs() < 1e15 {
        format!("{value:.0}")
    } else {
        format!("{value:.4}")
            .trim_end_matches('0')
            .trim_end_matches('.')
            .to_string()
    }
}

fn format_experiment_memory_title(experiment: &GoalExperiment) -> String {
    let clean_title: String = experiment
        .title
        .trim()
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let raw = format!(
        "Experiment ({}): {}",
        experiment.status.as_str(),
        clean_title
    );
    truncate_chars(&raw, MAX_MEMORY_TITLE_CHARS)
}

fn format_experiment_memory_body(experiment: &GoalExperiment) -> String {
    let mut sections = Vec::new();
    let hypothesis = experiment.hypothesis.trim();
    if !hypothesis.is_empty() {
        sections.push(format!("**Hypothesis:** {hypothesis}"));
    }
    let mut metrics = Vec::new();
    if let Some(baseline) = experiment.baseline_value {
        metrics.push(format!("baseline={}", format_metric_value(baseline)));
    }
    if let Some(result) = experiment.result_value {
        metrics.push(format!("result={}", format_metric_value(result)));
    }
    if let Some(delta) = experiment.delta {
        let sign = if delta > 0.0 { "+" } else { "" };
        metrics.push(format!("delta={sign}{}", format_metric_value(delta)));
    }
    if !metrics.is_empty() {
        sections.push(format!("**Metrics:** {}", metrics.join(", ")));
    }
    if let Some(branch) = clean_opt(experiment.branch.as_deref()) {
        sections.push(format!("**Branch:** `{branch}`"));
    }
    if let Some(pr) = experiment.pr_number {
        sections.push(format!("**PR:** #{pr}"));
    }
    if let Some(notes) = clean_opt(experiment.outcome_notes.as_deref()) {
        sections.push(format!("**Outcome:** {notes}"));
    }
    truncate_chars(&sections.join("\n\n"), MAX_MEMORY_BODY_CHARS)
}

async fn resolve_unique_experiment_memory_slug(
    state: &McpState,
    project_slug: &str,
    base_slug: &str,
) -> BridgeResult<String> {
    if state
        .store
        .get_memory_by_slug(project_slug, base_slug)
        .await?
        .is_none()
    {
        return Ok(base_slug.to_string());
    }
    for n in 2..=1000u32 {
        let suffix = format!("-{n}");
        let max_prefix = MAX_MEMORY_SLUG_CHARS.saturating_sub(suffix.len());
        let prefix = base_slug
            .get(..base_slug.len().min(max_prefix))
            .unwrap_or(base_slug)
            .trim_end_matches('-');
        let candidate = if prefix.is_empty() {
            format!("memory{suffix}")
        } else {
            format!("{prefix}{suffix}")
        };
        if state
            .store
            .get_memory_by_slug(project_slug, &candidate)
            .await?
            .is_none()
        {
            return Ok(candidate);
        }
    }
    Ok(base_slug.to_string())
}

async fn maybe_capture_experiment_memory(
    state: &McpState,
    caller: &McpCaller,
    experiment: GoalExperiment,
) -> BridgeResult<(GoalExperiment, Option<ProjectMemory>)> {
    let kind = match experiment.status {
        GoalExperimentStatus::Kept => "decision",
        GoalExperimentStatus::Discarded => "gotcha",
        _ => return Ok((experiment, None)),
    };
    if experiment.memory_id.is_some() || clean_opt(experiment.outcome_notes.as_deref()).is_none() {
        return Ok((experiment, None));
    }

    let status_str = experiment.status.as_str();
    let title = format_experiment_memory_title(&experiment);
    let body = format_experiment_memory_body(&experiment);
    let base_slug = slugify_memory_title(&title);
    let slug =
        resolve_unique_experiment_memory_slug(state, &experiment.project_slug, &base_slug).await?;
    let is_direct_admin = caller.role == AgentRole::Admin
        && !caller.dispatched
        && caller.member.is_none()
        && caller.call.is_none()
        && caller.held_to.is_none();
    let mut meta = BTreeMap::new();
    meta.insert(
        "goal_id".to_string(),
        Value::String(experiment.goal_id.clone()),
    );
    meta.insert(
        "experiment_id".to_string(),
        Value::String(experiment.id.clone()),
    );
    meta.insert(
        "experiment_status".to_string(),
        Value::String(status_str.to_string()),
    );

    let memory = state
        .store
        .create_memory(CreateProjectMemory {
            project_slug: experiment.project_slug.clone(),
            slug: Some(slug),
            title,
            body,
            recall: MemoryRecallMode::Ambient,
            kind: kind.to_string(),
            concepts: vec![
                "goal".to_string(),
                "experiment".to_string(),
                status_str.to_string(),
            ],
            triggers: Vec::new(),
            scope: MemoryScope::default(),
            priority: DEFAULT_MEMORY_PRIORITY,
            source: if is_direct_admin {
                MemorySource::Human
            } else {
                MemorySource::Agent
            },
            repo_path: None,
            author_id: caller.agent_id.clone(),
            confidence: if is_direct_admin {
                MemoryConfidence::Confirmed
            } else {
                MemoryConfidence::Inferred
            },
            links: vec![MemoryLink {
                rel: MemoryLinkRel::Evidence,
                target: format!("goal:{}", experiment.goal_id),
            }],
            meta,
        })
        .await?;

    state
        .hooks
        .on_memory_mutated(&experiment.project_slug, &memory.id, false)
        .await;

    let linked = state
        .store
        .upsert_goal_experiment(UpsertGoalExperiment {
            id: Some(experiment.id),
            goal_id: experiment.goal_id,
            title: experiment.title,
            hypothesis: experiment.hypothesis,
            status: experiment.status,
            branch: experiment.branch,
            item_id: experiment.item_id,
            pr_number: experiment.pr_number,
            baseline_value: experiment.baseline_value,
            result_value: experiment.result_value,
            attachment_ids: experiment.attachment_ids,
            outcome_notes: experiment.outcome_notes,
            memory_id: Some(memory.id.clone()),
            proposed_by: experiment.proposed_by,
        })
        .await?;
    Ok((linked, Some(memory)))
}

#[derive(Debug, Deserialize)]
struct GoalStepSubmitArgs {
    goal_id: String,
    checklist_item_id: String,
    summary: String,
    #[serde(default)]
    proof: Option<String>,
    #[serde(default)]
    attachment_ids: Vec<String>,
    #[serde(default)]
    item_ids: Vec<String>,
}

pub(crate) async fn handle_goal_step_submit(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: GoalStepSubmitArgs = parse_args(raw)?;
    let goal_id = require_non_empty("goal_id", &args.goal_id)?;
    let checklist_item_id = require_non_empty("checklist_item_id", &args.checklist_item_id)?;
    let summary = require_non_empty("summary", &args.summary)?;
    let goal = state
        .store
        .get_goal(&goal_id)
        .await?
        .ok_or_else(|| BridgeError::NotFound(format!("goal '{goal_id}'")))?;
    if !caller
        .reach(MemberRole::Contributor)
        .includes(&goal.project_slug)
    {
        return Err(BridgeError::Forbidden);
    }

    let submission = state
        .store
        .create_goal_step_submission(SubmitGoalStep {
            goal_id: goal.id,
            checklist_item_id,
            submitted_by: caller.agent_id.clone(),
            summary,
            proof: clean_opt(args.proof.as_deref()),
            attachment_ids: args.attachment_ids,
            item_ids: args.item_ids,
        })
        .await?;
    let approval_id = submission.approval_id.clone();
    Ok(json!({
        "submission": submission,
        "approval_id": approval_id,
    }))
}

#[derive(Debug, Deserialize)]
struct GoalExperimentUpsertArgs {
    #[serde(default)]
    experiment_id: Option<String>,
    goal_id: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    hypothesis: Option<String>,
    #[serde(default)]
    status: Option<GoalExperimentStatus>,
    #[serde(default)]
    branch: Option<String>,
    #[serde(default)]
    item_id: Option<String>,
    #[serde(default)]
    pr_number: Option<u64>,
    #[serde(default)]
    baseline_value: Option<f64>,
    #[serde(default)]
    result_value: Option<f64>,
    #[serde(default)]
    attachment_ids: Option<Vec<String>>,
    #[serde(default)]
    outcome_notes: Option<String>,
}

fn build_experiment_upsert_input(
    args: GoalExperimentUpsertArgs,
    experiment_id: Option<String>,
    goal_id: String,
    existing: Option<&GoalExperiment>,
    caller_agent_id: &str,
) -> BridgeResult<UpsertGoalExperiment> {
    let title = match args.title {
        Some(t) => require_non_empty("title", &t)?,
        None => existing
            .map(|e| e.title.clone())
            .ok_or_else(|| BridgeError::InvalidInput("'title' must not be empty".to_string()))?,
    };
    Ok(UpsertGoalExperiment {
        id: experiment_id,
        goal_id,
        title,
        hypothesis: args
            .hypothesis
            .or_else(|| existing.map(|e| e.hypothesis.clone()))
            .unwrap_or_default(),
        status: args
            .status
            .or_else(|| existing.map(|e| e.status))
            .unwrap_or_default(),
        branch: args
            .branch
            .or_else(|| existing.and_then(|e| e.branch.clone())),
        item_id: args
            .item_id
            .or_else(|| existing.and_then(|e| e.item_id.clone())),
        pr_number: args
            .pr_number
            .or_else(|| existing.and_then(|e| e.pr_number)),
        baseline_value: args
            .baseline_value
            .or_else(|| existing.and_then(|e| e.baseline_value)),
        result_value: args
            .result_value
            .or_else(|| existing.and_then(|e| e.result_value)),
        attachment_ids: args
            .attachment_ids
            .or_else(|| existing.map(|e| e.attachment_ids.clone()))
            .unwrap_or_default(),
        outcome_notes: args
            .outcome_notes
            .or_else(|| existing.and_then(|e| e.outcome_notes.clone())),
        memory_id: existing.and_then(|e| e.memory_id.clone()),
        proposed_by: existing
            .map_or_else(|| caller_agent_id.to_string(), |e| e.proposed_by.clone()),
    })
}

pub(crate) async fn handle_goal_experiment_upsert(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: GoalExperimentUpsertArgs = parse_args(raw)?;
    let goal_id = require_non_empty("goal_id", &args.goal_id)?;
    let goal = state
        .store
        .get_goal(&goal_id)
        .await?
        .ok_or_else(|| BridgeError::NotFound(format!("goal '{goal_id}'")))?;
    if !caller
        .reach(MemberRole::Contributor)
        .includes(&goal.project_slug)
    {
        return Err(BridgeError::Forbidden);
    }

    let experiment_id = clean_opt(args.experiment_id.as_deref());
    let existing = match experiment_id.as_deref() {
        Some(eid) => {
            let found = state
                .store
                .get_goal_experiment(eid)
                .await?
                .ok_or_else(|| BridgeError::NotFound(format!("goal experiment '{eid}'")))?;
            if found.goal_id != goal.id {
                return Err(BridgeError::NotFound(format!("goal experiment '{eid}'")));
            }
            Some(found)
        }
        None => None,
    };

    let input = build_experiment_upsert_input(
        args,
        experiment_id,
        goal.id,
        existing.as_ref(),
        &caller.agent_id,
    )?;
    let saved = state.store.upsert_goal_experiment(input).await?;
    let (experiment, memory) = maybe_capture_experiment_memory(state, caller, saved).await?;
    let memory_id = experiment.memory_id.clone();
    Ok(json!({
        "experiment": experiment,
        "memory_id": memory_id,
        "memory": memory,
    }))
}

#[derive(Debug, Deserialize)]
struct GoalExperimentListArgs {
    goal_id: String,
    #[serde(default)]
    status: Option<GoalExperimentStatus>,
    #[serde(default)]
    limit: Option<usize>,
}

pub(crate) async fn handle_goal_experiment_list(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: GoalExperimentListArgs = parse_args(raw)?;
    let goal_id = require_non_empty("goal_id", &args.goal_id)?;
    let goal = state
        .store
        .get_goal(&goal_id)
        .await?
        .ok_or_else(|| BridgeError::NotFound(format!("goal '{goal_id}'")))?;
    if !caller
        .reach(MemberRole::Viewer)
        .includes(&goal.project_slug)
    {
        return Err(BridgeError::Forbidden);
    }
    let experiments = state
        .store
        .list_goal_experiments(
            &goal.id,
            args.status,
            args.limit.unwrap_or(DEFAULT_GOAL_EXPERIMENTS_LIMIT),
        )
        .await?;
    Ok(json!({
        "goal_id": goal.id,
        "count": experiments.len(),
        "experiments": experiments,
    }))
}

#[derive(Debug, Deserialize)]
struct GoalMeetingFinalizeArgs {
    meeting_id: String,
    summary: String,
    #[serde(default)]
    decisions: Vec<String>,
    #[serde(default)]
    tasks_created: Vec<String>,
    #[serde(default)]
    blockers: Vec<String>,
    #[serde(default)]
    experiments_proposed: Vec<String>,
    #[serde(default)]
    needs_human: Vec<String>,
}

fn clean_recap_list(field: &str, items: Vec<String>) -> BridgeResult<Vec<String>> {
    let mut cleaned = Vec::new();
    for raw in items {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.chars().count() > MAX_MEETING_RECAP_ITEM_CHARS {
            return Err(BridgeError::InvalidInput(format!(
                "'{field}' entry exceeds {MAX_MEETING_RECAP_ITEM_CHARS} characters"
            )));
        }
        cleaned.push(trimmed.to_string());
    }
    if cleaned.len() > MAX_MEETING_RECAP_LIST_ITEMS {
        return Err(BridgeError::InvalidInput(format!(
            "'{field}' exceeds {MAX_MEETING_RECAP_LIST_ITEMS} items"
        )));
    }
    Ok(cleaned)
}

pub(crate) async fn handle_goal_meeting_finalize(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: GoalMeetingFinalizeArgs = parse_args(raw)?;
    let meeting_id = require_non_empty("meeting_id", &args.meeting_id)?;
    let summary = require_non_empty("summary", &args.summary)?;
    if summary.chars().count() > MAX_MEETING_RECAP_SUMMARY_CHARS {
        return Err(BridgeError::InvalidInput(format!(
            "'summary' exceeds {MAX_MEETING_RECAP_SUMMARY_CHARS} characters"
        )));
    }

    let meeting = state
        .store
        .get_goal_meeting(&meeting_id)
        .await?
        .ok_or_else(|| BridgeError::NotFound(format!("goal meeting '{meeting_id}'")))?;
    if !caller
        .reach(MemberRole::Contributor)
        .includes(&meeting.project_slug)
    {
        return Err(BridgeError::Forbidden);
    }
    if !matches!(
        meeting.status,
        GoalMeetingStatus::Committing | GoalMeetingStatus::Discussing
    ) {
        return Err(BridgeError::Conflict(format!(
            "cannot finalize goal meeting '{}' in status '{}' (expected 'committing' or 'discussing')",
            meeting.id, meeting.status
        )));
    }

    let recap = GoalMeetingRecap {
        summary,
        decisions: clean_recap_list("decisions", args.decisions)?,
        tasks_created: clean_recap_list("tasks_created", args.tasks_created)?,
        blockers: clean_recap_list("blockers", args.blockers)?,
        experiments_proposed: clean_recap_list("experiments_proposed", args.experiments_proposed)?,
        needs_human: clean_recap_list("needs_human", args.needs_human)?,
    };
    let finalized = state
        .store
        .finalize_goal_meeting(&meeting.id, recap, None)
        .await?;
    let recap_out = finalized.recap.clone();
    Ok(json!({
        "meeting": finalized,
        "recap": recap_out,
    }))
}

#[cfg(test)]
mod tests {
    use bridge_core::{Goal, GoalCheckinCadence};

    use super::*;

    fn sample_numeric_goal(status: GoalStatus) -> Goal {
        Goal {
            id: "g-1".to_string(),
            project_slug: "bridge".to_string(),
            title: "MCP 100x faster".to_string(),
            statement: String::new(),
            kind: GoalKind::Numeric,
            status,
            metric_name: Some("p95 latency".to_string()),
            metric_unit: Some("ms".to_string()),
            direction: Some(GoalDirection::Lower),
            verify_suite: Some("bench".to_string()),
            baseline_value: Some(420.0),
            current_value: Some(68.0),
            target_value: Some(4.2),
            checklist: Vec::new(),
            daily_turn_budget: 10,
            checkin_cadence: GoalCheckinCadence::Manual,
            stop_after_flat_checkins: 3,
            thread_id: None,
            autonomy: bridge_core::GoalAutonomy::default(),
            paused_reason: None,
            paused_at: None,
            steering_focus: None,
            turns_used_today: 0,
            turns_by_agent: std::collections::BTreeMap::new(),
            created_by: "neon-mac".to_string(),
            created_at: String::new(),
            updated_at: String::new(),
            progress_pct: Some(40),
            uses_log_scale: true,
            links: Vec::new(),
        }
    }

    fn sample_checklist_goal() -> Goal {
        Goal {
            kind: GoalKind::Checklist,
            metric_name: None,
            metric_unit: None,
            direction: None,
            verify_suite: None,
            baseline_value: None,
            current_value: None,
            target_value: None,
            checklist: vec![GoalChecklistItem {
                id: "chk-1".to_string(),
                text: "Verify tailscale runner".to_string(),
                done: false,
                proof: None,
            }],
            ..sample_numeric_goal(GoalStatus::Active)
        }
    }

    #[test]
    fn rbac_create_restricts_non_admins_to_draft_without_done_items() {
        assert_eq!(
            authorize_goal_create(false, None, GoalKind::Numeric, &[]).unwrap(),
            GoalStatus::Draft
        );
        assert!(matches!(
            authorize_goal_create(false, Some(GoalStatus::Active), GoalKind::Numeric, &[]),
            Err(BridgeError::Forbidden)
        ));
        assert_eq!(
            authorize_goal_create(true, Some(GoalStatus::Active), GoalKind::Numeric, &[]).unwrap(),
            GoalStatus::Active
        );
        let ticked = vec![GoalChecklistItem {
            id: "c1".to_string(),
            text: "done step".to_string(),
            done: true,
            proof: None,
        }];
        assert!(matches!(
            authorize_goal_create(false, Some(GoalStatus::Draft), GoalKind::Checklist, &ticked),
            Err(BridgeError::Forbidden)
        ));
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn rbac_update_locks_status_metrics_after_draft_and_checklist_ticks() {
        let draft = sample_numeric_goal(GoalStatus::Draft);
        assert!(
            authorize_goal_update(
                false,
                &draft,
                &UpdateGoal {
                    target_value: Some(10.0),
                    ..Default::default()
                }
            )
            .is_ok()
        );
        assert!(matches!(
            authorize_goal_update(
                false,
                &draft,
                &UpdateGoal {
                    status: Some(GoalStatus::Active),
                    ..Default::default()
                }
            ),
            Err(BridgeError::Forbidden)
        ));

        let active = sample_numeric_goal(GoalStatus::Active);
        assert!(
            authorize_goal_update(
                false,
                &active,
                &UpdateGoal {
                    status: Some(GoalStatus::Paused),
                    ..Default::default()
                }
            )
            .is_ok()
        );
        assert!(matches!(
            authorize_goal_update(
                false,
                &active,
                &UpdateGoal {
                    target_value: Some(50.0),
                    ..Default::default()
                }
            ),
            Err(BridgeError::Forbidden)
        ));
        assert!(matches!(
            authorize_goal_update(
                false,
                &active,
                &UpdateGoal {
                    verify_suite: Some("other".to_string()),
                    ..Default::default()
                }
            ),
            Err(BridgeError::Forbidden)
        ));
        assert!(matches!(
            authorize_goal_update(
                false,
                &active,
                &UpdateGoal {
                    status: Some(GoalStatus::Draft),
                    ..Default::default()
                }
            ),
            Err(BridgeError::Forbidden)
        ));
        assert!(matches!(
            authorize_goal_update(
                false,
                &active,
                &UpdateGoal {
                    daily_turn_budget: Some(500),
                    ..Default::default()
                }
            ),
            Err(BridgeError::Forbidden)
        ));
        assert!(matches!(
            authorize_goal_update(
                false,
                &active,
                &UpdateGoal {
                    stop_after_flat_checkins: Some(50),
                    ..Default::default()
                }
            ),
            Err(BridgeError::Forbidden)
        ));
        // Title, statement, and checkin_cadence are locked once activated.
        assert!(matches!(
            authorize_goal_update(
                false,
                &active,
                &UpdateGoal {
                    title: Some("Renamed goal".to_string()),
                    ..Default::default()
                }
            ),
            Err(BridgeError::Forbidden)
        ));
        assert!(matches!(
            authorize_goal_update(
                false,
                &active,
                &UpdateGoal {
                    statement: Some("Relaxed constraints".to_string()),
                    ..Default::default()
                }
            ),
            Err(BridgeError::Forbidden)
        ));
        assert!(matches!(
            authorize_goal_update(
                false,
                &active,
                &UpdateGoal {
                    checkin_cadence: Some(GoalCheckinCadence::Every6h),
                    ..Default::default()
                }
            ),
            Err(BridgeError::Forbidden)
        ));
        let met = sample_numeric_goal(GoalStatus::Met);
        assert!(matches!(
            authorize_goal_update(
                false,
                &met,
                &UpdateGoal {
                    status: Some(GoalStatus::Paused),
                    ..Default::default()
                }
            ),
            Err(BridgeError::Forbidden)
        ));
        assert!(
            authorize_goal_update(
                true,
                &active,
                &UpdateGoal {
                    status: Some(GoalStatus::Met),
                    ..Default::default()
                }
            )
            .is_ok()
        );

        let chk = sample_checklist_goal();
        // Deleting unticked items or rewriting text of ticked items is forbidden after draft.
        let shrunk = vec![GoalChecklistItem {
            id: "chk-1".to_string(),
            text: "Rewritten requirement".to_string(),
            done: false,
            proof: None,
        }];
        assert!(matches!(
            authorize_goal_update(
                false,
                &chk,
                &UpdateGoal {
                    checklist: Some(shrunk),
                    ..Default::default()
                }
            ),
            Err(BridgeError::Forbidden)
        ));
        let ticked = vec![GoalChecklistItem {
            id: "chk-1".to_string(),
            text: "Verify tailscale runner".to_string(),
            done: true,
            proof: None,
        }];
        assert!(matches!(
            authorize_goal_update(
                false,
                &chk,
                &UpdateGoal {
                    checklist: Some(ticked.clone()),
                    ..Default::default()
                }
            ),
            Err(BridgeError::Forbidden)
        ));
        assert!(
            authorize_goal_update(
                true,
                &chk,
                &UpdateGoal {
                    checklist: Some(ticked),
                    ..Default::default()
                }
            )
            .is_ok()
        );
    }

    #[test]
    fn rbac_evidence_blocks_non_admin_hub_measured_and_direct_checklist() {
        assert!(authorize_goal_evidence(false, GoalEvidenceSource::Hypothesis).is_ok());
        assert!(matches!(
            authorize_goal_evidence(false, GoalEvidenceSource::HubMeasured),
            Err(BridgeError::Forbidden)
        ));
        assert!(authorize_goal_evidence(true, GoalEvidenceSource::HubMeasured).is_ok());
        assert!(matches!(
            authorize_goal_evidence(true, GoalEvidenceSource::Checklist),
            Err(BridgeError::InvalidInput(_))
        ));
    }
}
