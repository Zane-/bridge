//! MCP tool definitions, handlers, and shared RBAC authorization helpers for Goals.

use bridge_core::{
    AddGoalLink, BridgeError, BridgeResult, CreateGoal, DEFAULT_GOAL_EVIDENCE_LIMIT, Goal,
    GoalChecklistItem, GoalDirection, GoalEvidenceSource, GoalFilter, GoalKind, GoalLinkKind,
    GoalStatus, RecordGoalEvidence, UpdateGoal,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::protocol::ToolDefinition;
use crate::state::{McpCaller, McpState};
use crate::tools::{parse_args, require_non_empty};

/// Enforces non-admin creation restrictions (draft-only, no pre-ticked checklist items).
///
/// # Errors
/// Returns [`BridgeError::Forbidden`] if a non-admin requests a non-`draft` status or pre-ticked
/// qualitative checklist items.
pub fn authorize_goal_create(
    is_admin: bool,
    status: Option<GoalStatus>,
    kind: GoalKind,
    checklist: &[GoalChecklistItem],
) -> BridgeResult<GoalStatus> {
    let target_status = status.unwrap_or(GoalStatus::Draft);
    if !is_admin {
        if target_status != GoalStatus::Draft {
            return Err(BridgeError::Forbidden);
        }
        if kind == GoalKind::Checklist && checklist.iter().any(|item| item.done) {
            return Err(BridgeError::Forbidden);
        }
    }
    Ok(target_status)
}

/// Enforces non-admin update restrictions:
/// - Only admins may transition to `active`, `met`, or `archived`.
/// - Only admins may tick, untick, add-as-done, or remove-done qualitative checklist items.
/// - Once a goal leaves `draft`, only admins may modify metric definitions, `verify_suite`,
///   `baseline_value`, or `target_value`.
///
/// # Errors
/// Returns [`BridgeError::Forbidden`] if a non-admin attempts a restricted change.
pub fn authorize_goal_update(
    is_admin: bool,
    existing: &Goal,
    patch: &UpdateGoal,
) -> BridgeResult<()> {
    if is_admin {
        return Ok(());
    }
    if let Some(next_status) = patch.status
        && next_status != existing.status
        && (matches!(
            next_status,
            GoalStatus::Active | GoalStatus::Met | GoalStatus::Archived
        ) || (existing.status != GoalStatus::Draft && next_status == GoalStatus::Draft)
            || matches!(existing.status, GoalStatus::Met | GoalStatus::Archived))
    {
        return Err(BridgeError::Forbidden);
    }
    let touches_definition = patch.metric_name.is_some()
        || patch.clear_metric_name
        || patch.metric_unit.is_some()
        || patch.clear_metric_unit
        || patch.direction.is_some()
        || patch.verify_suite.is_some()
        || patch.clear_verify_suite
        || patch.baseline_value.is_some()
        || patch.clear_baseline_value
        || patch.target_value.is_some()
        || patch.clear_target_value
        || patch.daily_turn_budget.is_some()
        || patch.stop_after_flat_checkins.is_some();
    if existing.status != GoalStatus::Draft && touches_definition {
        return Err(BridgeError::Forbidden);
    }
    if let Some(ref next_items) = patch.checklist {
        let altered_done_state = existing.checklist.iter().any(|old| {
            let matching = next_items
                .iter()
                .find(|n| !n.id.trim().is_empty() && n.id.trim() == old.id);
            match matching {
                Some(n) => n.done != old.done,
                None => old.done,
            }
        }) || next_items.iter().any(|n| {
            n.done
                && !existing
                    .checklist
                    .iter()
                    .any(|old| old.id == n.id.trim() && old.done)
        });
        if altered_done_state {
            return Err(BridgeError::Forbidden);
        }
    }
    Ok(())
}

/// Enforces evidence trust boundaries: non-admins may only record `hypothesis` entries.
///
/// # Errors
/// Returns [`BridgeError::Forbidden`] if a non-admin submits `hub_measured`, or
/// [`BridgeError::InvalidInput`] if `checklist` is submitted directly.
pub fn authorize_goal_evidence(is_admin: bool, source: GoalEvidenceSource) -> BridgeResult<()> {
    match source {
        GoalEvidenceSource::Hypothesis => Ok(()),
        GoalEvidenceSource::HubMeasured if is_admin => Ok(()),
        GoalEvidenceSource::HubMeasured => Err(BridgeError::Forbidden),
        GoalEvidenceSource::Checklist => Err(BridgeError::InvalidInput(
            "checklist evidence is recorded automatically when updating checklist items"
                .to_string(),
        )),
    }
}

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
        description: "Create a new goal (omit goal_id) or update an existing goal (provide goal_id). Never accepts current_value — only hub-measured evidence backed by a passing verification run advances progress. Non-admins create draft goals, cannot activate/met/archive goals, cannot lock-change metrics after draft, and cannot tick qualitative checklist items.".to_string(),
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
                "clear_thread_id": { "type": "boolean" }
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
            "Fetch a single goal with its links, server-computed progress, and optionally its append-only evidence timeline.",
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
            "Add or remove a same-project many-to-many link between a goal and a milestone, work item, or forum thread.",
            json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["add", "remove"] },
                    "goal_id": { "type": "string" },
                    "target_kind": goal_link_kind_schema(),
                    "target_id": { "type": "string" }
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
    Ok(json!({ "goal": goal, "evidence": evidence }))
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
        let existing = state
            .store
            .get_goal(goal_id)
            .await?
            .ok_or_else(|| BridgeError::NotFound(format!("goal '{goal_id}'")))?;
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
        };
        authorize_goal_update(caller.role.is_admin(), &existing, &patch)?;
        let goal = state
            .store
            .update_goal(&existing.id, patch, &caller.agent_id)
            .await?;
        return serde_json::to_value(goal).map_err(|err| BridgeError::Storage(err.to_string()));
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
    serde_json::to_value(goal).map_err(|err| BridgeError::Storage(err.to_string()))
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
}

pub(crate) async fn handle_goal_link(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: GoalLinkArgs = parse_args(raw)?;
    let goal_id = require_non_empty("goal_id", &args.goal_id)?;
    let target_id = require_non_empty("target_id", &args.target_id)?;
    match args.action {
        LinkAction::Add => {
            let link = state
                .store
                .add_goal_link(AddGoalLink {
                    goal_id,
                    target_kind: args.target_kind,
                    target_id,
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

#[cfg(test)]
mod tests {
    use bridge_core::GoalCheckinCadence;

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
