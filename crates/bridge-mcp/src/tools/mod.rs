//! MCP tool registry, permission enforcement, and dispatch.

mod approvals;
mod attachments;
mod autopilots;
mod checks;
mod config_authority;
mod dispatched_run;
mod findings;
mod flows;
mod flows_schemas;
mod forum;
mod git_ops;
mod goals;
mod local_files;
mod memory;
mod memory_checkpoint;
mod memory_helpers;
mod memory_promote;
mod memory_schemas;
mod merge;
mod messaging;
mod orchestrator;
mod pr_actions;
mod review_lock;
mod schemas;
mod skills;
mod skills_autopilots_schemas;
mod verify;
mod work;

use std::collections::BTreeSet;
use std::sync::Arc;

use bridge_core::{BridgeError, PermissionProfile};
use serde::de::DeserializeOwned;
use serde_json::Value;
use tracing::{debug, warn};

use crate::access::tool_access;
use crate::member::{
    ITEM_GITHUB_FIELDS, MILESTONE_ADMIN_FIELDS, MemberScope, authorize_held_turn, authorize_member,
    check_values,
};
use crate::protocol::{ERR_INVALID_PARAMS, ToolCallResult};
use crate::state::{McpCaller, McpState};

pub use checks::read_item_checks;
pub use flows::normalize_flow_patch_ops;
pub use goals::{authorize_goal_create, authorize_goal_evidence, authorize_goal_update};
pub use merge::execute_auto_merge_for_pr;
pub use messaging::WAIT_PRESENCE_HEARTBEAT_INTERVAL;
pub use pr_actions::{execute_person_merge, execute_pr_state_change};
pub use schemas::tool_definitions;
pub use verify::{VerifyRequest, start_verifications};
pub use work::{
    authorize_project_codepaths, authorize_project_default_branch, authorize_project_repo,
};

/// All supported MCP tool names in deterministic order (106 tools).
pub const TOOL_NAMES: [&str; 106] = [
    "bridge_register",
    "bridge_agent_avatar_set",
    "bridge_who",
    "bridge_project_upsert",
    "bridge_project_get",
    "bridge_project_icon_set",
    "bridge_item_create",
    "bridge_item_update",
    "bridge_item_list",
    "bridge_item_get",
    "bridge_claim",
    "bridge_release",
    "bridge_review_submit",
    "bridge_finding_update",
    "bridge_review_queue",
    "bridge_lock_acquire",
    "bridge_lock_release",
    "bridge_post",
    "bridge_read",
    "bridge_ack",
    "bridge_typing",
    "bridge_wait",
    "bridge_handoff",
    "bridge_attachment_upload",
    "bridge_attachment_read",
    "bridge_file_list",
    "bridge_github_sync",
    "bridge_thread_create",
    "bridge_thread_list",
    "bridge_thread_get",
    "bridge_thread_update",
    "bridge_approval_request",
    "bridge_approval_get",
    "bridge_approval_list",
    "bridge_approval_consume",
    "bridge_pr_merge",
    "bridge_approval_cancel",
    "bridge_milestone_list",
    "bridge_milestone_upsert",
    "bridge_git_push",
    "bridge_git_branch",
    "bridge_pr_create",
    "bridge_pr_update",
    "bridge_verify",
    "bridge_verification_list",
    "bridge_goal_list",
    "bridge_goal_get",
    "bridge_goal_upsert",
    "bridge_goal_link",
    "bridge_goal_evidence_record",
    "bridge_goal_step_submit",
    "bridge_goal_experiment_upsert",
    "bridge_goal_experiment_list",
    "bridge_goal_meeting_finalize",
    "bridge_pr_checks",
    "bridge_runs_list",
    "bridge_run_inspect",
    "bridge_sessions_list",
    "bridge_leases_status",
    "bridge_subagent_status",
    "bridge_run_cancel",
    "bridge_run_steer",
    "bridge_lease_cancel",
    "bridge_dispatch_pause",
    "bridge_subagent_spawn",
    "bridge_subagent_wait",
    "bridge_subagent_cancel",
    "bridge_memory_remember",
    "bridge_memory_search",
    "bridge_memory_get",
    "bridge_memory_index",
    "bridge_memory_update",
    "bridge_memory_forget",
    "bridge_memory_checkpoint",
    "bridge_skill_promote_from_playbook",
    "bridge_skill_list",
    "bridge_skill_create",
    "bridge_skill_update",
    "bridge_skill_delete",
    "bridge_autopilot_list",
    "bridge_autopilot_create",
    "bridge_autopilot_update",
    "bridge_autopilot_delete",
    "bridge_flow_list",
    "bridge_flow_get",
    "bridge_flow_upsert",
    "bridge_flow_run",
    "bridge_flow_run_inspect",
    "bridge_flow_run_replay",
    "bridge_flow_run_debug",
    "bridge_flow_block_list",
    "bridge_flow_block_upsert",
    "bridge_flow_block_test",
    "bridge_flow_draft_create",
    "bridge_flow_draft_get",
    "bridge_flow_draft_patch",
    "bridge_flow_draft_dry_run",
    "bridge_flow_draft_publish",
    "bridge_flow_draft_discard",
    "bridge_flow_fix_propose",
    "bridge_flow_block_crystallize",
    "bridge_flow_fixture_pin",
    "bridge_flow_fixtures_run",
    "bridge_flow_run_diff",
    "bridge_flow_pack_export",
    "bridge_flow_pack_import",
];

pub use bridge_core::{CALL_ACTION_TOOLS, CALL_SESSION_TOOLS};

/// Returns `true` if a voice call session may always call `tool_name`, which only reads.
#[must_use]
pub fn is_call_session_tool(tool_name: &str) -> bool {
    CALL_SESSION_TOOLS.contains(&tool_name)
}

/// Returns `true` if `tool_name` mutates state and requires `caller.role.can_write()`.
#[must_use]
pub fn is_mutating_tool(tool_name: &str) -> bool {
    matches!(
        tool_name,
        "bridge_register"
            | "bridge_agent_avatar_set"
            | "bridge_project_upsert"
            | "bridge_project_icon_set"
            | "bridge_item_create"
            | "bridge_item_update"
            | "bridge_claim"
            | "bridge_release"
            | "bridge_review_submit"
            | "bridge_finding_update"
            | "bridge_lock_acquire"
            | "bridge_lock_release"
            | "bridge_post"
            | "bridge_ack"
            | "bridge_typing"
            | "bridge_attachment_upload"
            | "bridge_github_sync"
            | "bridge_thread_create"
            | "bridge_thread_update"
            | "bridge_approval_request"
            | "bridge_approval_consume"
            | "bridge_approval_cancel"
            | "bridge_pr_merge"
            | "bridge_milestone_upsert"
            | "bridge_git_push"
            | "bridge_git_branch"
            | "bridge_pr_create"
            | "bridge_pr_update"
            | "bridge_verify"
            | "bridge_goal_upsert"
            | "bridge_goal_link"
            | "bridge_goal_evidence_record"
            | "bridge_goal_step_submit"
            | "bridge_goal_experiment_upsert"
            | "bridge_goal_meeting_finalize"
            | "bridge_run_cancel"
            | "bridge_run_steer"
            | "bridge_lease_cancel"
            | "bridge_dispatch_pause"
            | "bridge_subagent_spawn"
            | "bridge_subagent_cancel"
            | "bridge_memory_remember"
            | "bridge_memory_update"
            | "bridge_memory_forget"
            | "bridge_memory_checkpoint"
            | "bridge_skill_promote_from_playbook"
            | "bridge_skill_create"
            | "bridge_skill_update"
            | "bridge_skill_delete"
            | "bridge_autopilot_create"
            | "bridge_autopilot_update"
            | "bridge_autopilot_delete"
            | "bridge_flow_upsert"
            | "bridge_flow_run"
            | "bridge_flow_run_replay"
            | "bridge_flow_run_debug"
            | "bridge_flow_block_upsert"
            | "bridge_flow_draft_create"
            | "bridge_flow_draft_patch"
            | "bridge_flow_draft_dry_run"
            | "bridge_flow_draft_publish"
            | "bridge_flow_draft_discard"
            | "bridge_flow_fix_propose"
            | "bridge_flow_block_crystallize"
            | "bridge_flow_fixture_pin"
            | "bridge_flow_fixtures_run"
            | "bridge_flow_pack_import"
    )
}

/// Returns `true` if a dispatched session running under `profile` may call `tool_name`.
///
/// - [`PermissionProfile::ReadReviewReply`]: reads and replies only (`bridge_post`, `bridge_ack`,
///   `bridge_typing`, plus read-only tools excluding `bridge_subagent_wait`).
/// - [`PermissionProfile::WorktreeEdit`]: adds coordination, work item, review, lock, attachment,
///   approval-request, hub-local project icon / self-avatar, orchestrator control/subagent, and
///   owner-config skill/autopilot write tools (further gated by the run's owner provenance) while keeping project admin (`bridge_project_upsert`) and identity registration
///   (`bridge_register`) restricted to interactive sessions (held member turns are blocked from
///   hub-global mutations such as `bridge_agent_avatar_set`).
#[must_use]
pub fn is_dispatched_session_tool_for_profile(tool_name: &str, profile: PermissionProfile) -> bool {
    if tool_name == "bridge_subagent_wait" {
        return matches!(profile, PermissionProfile::WorktreeEdit);
    }
    if !is_mutating_tool(tool_name)
        || matches!(tool_name, "bridge_post" | "bridge_ack" | "bridge_typing")
    {
        return true;
    }
    match profile {
        PermissionProfile::ReadReviewReply => false,
        PermissionProfile::WorktreeEdit => matches!(
            tool_name,
            "bridge_item_create"
                | "bridge_agent_avatar_set"
                | "bridge_project_icon_set"
                | "bridge_item_update"
                | "bridge_claim"
                | "bridge_release"
                | "bridge_review_submit"
                | "bridge_finding_update"
                | "bridge_lock_acquire"
                | "bridge_lock_release"
                | "bridge_attachment_upload"
                | "bridge_github_sync"
                | "bridge_thread_create"
                | "bridge_thread_update"
                | "bridge_approval_request"
                | "bridge_approval_consume"
                | "bridge_approval_cancel"
                | "bridge_pr_merge"
                | "bridge_milestone_upsert"
                | "bridge_git_push"
                | "bridge_git_branch"
                | "bridge_pr_create"
                | "bridge_pr_update"
                | "bridge_verify"
                | "bridge_goal_upsert"
                | "bridge_goal_link"
                | "bridge_goal_evidence_record"
                | "bridge_goal_step_submit"
                | "bridge_goal_experiment_upsert"
                | "bridge_goal_meeting_finalize"
                | "bridge_run_cancel"
                | "bridge_run_steer"
                | "bridge_lease_cancel"
                | "bridge_dispatch_pause"
                | "bridge_subagent_spawn"
                | "bridge_subagent_cancel"
                | "bridge_memory_remember"
                | "bridge_memory_update"
                | "bridge_memory_forget"
                | "bridge_memory_checkpoint"
                | "bridge_skill_promote_from_playbook"
                | "bridge_skill_create"
                | "bridge_skill_update"
                | "bridge_skill_delete"
                | "bridge_autopilot_create"
                | "bridge_autopilot_update"
                | "bridge_autopilot_delete"
                | "bridge_flow_upsert"
                | "bridge_flow_run"
                | "bridge_flow_run_replay"
                | "bridge_flow_run_debug"
                | "bridge_flow_block_upsert"
                | "bridge_flow_draft_create"
                | "bridge_flow_draft_patch"
                | "bridge_flow_draft_dry_run"
                | "bridge_flow_draft_publish"
                | "bridge_flow_draft_discard"
                | "bridge_flow_fix_propose"
                | "bridge_flow_block_crystallize"
                | "bridge_flow_fixture_pin"
                | "bridge_flow_fixtures_run"
                | "bridge_flow_pack_import"
        ),
    }
}

/// Returns `true` if a `read_review_reply` dispatched session may call `tool_name`.
#[must_use]
pub fn is_dispatched_session_tool(tool_name: &str) -> bool {
    is_dispatched_session_tool_for_profile(tool_name, PermissionProfile::ReadReviewReply)
}

/// Returns `true` if `tool_name` is a registered Bridge MCP tool.
#[must_use]
pub fn is_known_tool(tool_name: &str) -> bool {
    TOOL_NAMES.contains(&tool_name)
}

fn enforce_tool_access(caller: &McpCaller, name: &str) -> Option<ToolCallResult> {
    if let Some(call) = &caller.call
        && !is_call_session_tool(name)
    {
        let reason = if !CALL_ACTION_TOOLS.contains(&name) {
            format!(
                "'{name}' is closed to a call session. What it says goes back as the text of its \
                 reply"
            )
        } else if call.may_act {
            // `CALL_ACTION_TOOLS` is all that acting opens, so no profile check follows.
            return None;
        } else {
            format!(
                "'{name}' is closed right now: a call session changes nothing unless the hub \
                 owner has turned actions on for this call and a person is waiting for this answer"
            )
        };
        return Some(ToolCallResult::error_json("forbidden", reason, None));
    }

    if is_mutating_tool(name) && !caller.role.can_write() {
        return Some(ToolCallResult::error_json(
            "forbidden",
            format!(
                "caller '{}' with role '{}' cannot invoke mutating tool '{name}'",
                caller.agent_id, caller.role
            ),
            None,
        ));
    }

    if caller.dispatched {
        let profile = caller
            .dispatched_profile
            .unwrap_or(PermissionProfile::ReadReviewReply);
        if !is_dispatched_session_tool_for_profile(name, profile) {
            let reason = match profile {
                PermissionProfile::ReadReviewReply => format!(
                    "a dispatched session of '{}' only reads and replies; '{name}' is left to its main session",
                    caller.agent_id
                ),
                PermissionProfile::WorktreeEdit => format!(
                    "a worktree_edit dispatched session of '{}' cannot invoke administrative tool '{name}'",
                    caller.agent_id
                ),
            };
            return Some(ToolCallResult::error_json("forbidden", reason, None));
        }
    }
    None
}

/// A call session that is acting writes no field a member couldn't. Above all not what GitHub
/// reports about a task, which starts verify commands and auto-merge.
fn enforce_call_values(
    caller: &McpCaller,
    name: &str,
    arguments: Option<&Value>,
) -> Option<ToolCallResult> {
    if caller.call.is_none() || !CALL_ACTION_TOOLS.contains(&name) {
        return None;
    }
    let locked = match name {
        "bridge_item_create" | "bridge_item_update" => ITEM_GITHUB_FIELDS,
        _ => &[],
    };
    let checked = tool_fields(name, arguments)
        .and_then(|fields| check_values(&caller.agent_id, &fields, locked, &[]));
    checked.err().map(|_| {
        ToolCallResult::error_json(
            "forbidden",
            "a call session can't set a task's branch, commit, checks or PR fields, mark it \
             external, write under another name or set an external_ref",
            None,
        )
    })
}

/// Dispatches an MCP `tools/call` invocation to its typed handler.
///
/// Returns `Err((jsonrpc_code, message))` only for protocol-level errors (unknown tool name);
/// domain, validation, and permission errors are returned as `Ok(ToolCallResult)` with
/// `is_error == true`.
pub(crate) async fn dispatch_tool(
    state: &McpState,
    caller: &McpCaller,
    name: &str,
    arguments: Option<Value>,
) -> Result<ToolCallResult, (i32, String)> {
    if !is_known_tool(name) {
        return Err((ERR_INVALID_PARAMS, format!("unknown tool: '{name}'")));
    }

    if let Some(denied) = enforce_tool_access(caller, name) {
        return Ok(denied);
    }
    if let Some(denied) = enforce_call_values(caller, name, arguments.as_ref()) {
        return Ok(denied);
    }

    if let Some(rejection) = state.throttler().check(name) {
        warn!(
            agent_id = %caller.agent_id,
            tool = name,
            used_percent = rejection.metrics.used_percent,
            available_mib = rejection.metrics.available_mib(),
            pressure = rejection.metrics.pressure_level.as_str(),
            retry_after_secs = rejection.retry_after_secs,
            "throttling MCP tool call due to host memory overload"
        );
        return Ok(rejection.to_tool_call_result());
    }

    if let Some(member) = &caller.member
        && let Err(err) =
            authorize_member_tool(state, caller, member, name, arguments.as_ref()).await
    {
        return Ok(ToolCallResult::from_bridge_error(&err));
    }

    let held;
    let caller = match hold_turn(state, caller, name, arguments.as_ref()).await {
        Ok(Some(narrowed)) => {
            held = narrowed;
            &held
        }
        Ok(None) => caller,
        Err(err) => return Ok(held_refusal(caller, &err)),
    };

    // A call session is not the agent's own presence on the hub.
    if name != "bridge_register"
        && caller.call.is_none()
        && let Err(err) = state.store.touch_agent(&caller.agent_id).await
    {
        debug!(
            agent_id = %caller.agent_id,
            tool = name,
            error = %err,
            "failed to refresh agent presence on MCP tool call"
        );
    }

    let raw_args = arguments.unwrap_or_else(|| Value::Object(serde_json::Map::new()));
    if name == "bridge_attachment_read" {
        return Ok(
            match attachments::handle_attachment_read(state, caller, raw_args).await {
                Ok(res) => res,
                Err(err) => ToolCallResult::from_bridge_error(&err),
            },
        );
    }
    let outcome = match invoke_config_tool(state, caller, name, raw_args).await {
        Ok(outcome) => outcome,
        Err(raw_args) => match invoke_goal_and_memory_tool(state, caller, name, raw_args).await {
            Ok(outcome) => outcome,
            Err(raw_args) => invoke_json_tool(state, caller, name, raw_args).await?,
        },
    };

    Ok(match outcome {
        Ok(value) => ToolCallResult::ok_json(&value),
        Err(err) => ToolCallResult::from_bridge_error(&err),
    })
}

/// Dispatches a Bridge MCP tool directly from the Hub Flow execution engine (`mcp://bridge/<tool>`).
///
/// # Errors
/// Returns [`BridgeError`] when the tool name is unknown, forbidden, or fails execution.
pub async fn dispatch_tool_for_flow(
    state: &McpState,
    caller: &McpCaller,
    name: &str,
    arguments: Value,
) -> bridge_core::BridgeResult<Value> {
    let result = dispatch_tool(state, caller, name, Some(arguments))
        .await
        .map_err(|(_, msg)| BridgeError::InvalidInput(msg))?;
    let text = result
        .content
        .first()
        .and_then(|c| c.text.as_deref())
        .unwrap_or("{}");
    let parsed: Value =
        serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.to_string()));
    if result.is_error {
        let msg = parsed
            .get("message")
            .or_else(|| parsed.get("error"))
            .and_then(Value::as_str)
            .unwrap_or(text);
        return Err(BridgeError::InvalidInput(msg.to_string()));
    }
    Ok(parsed)
}

/// Runs the skill, autopilot, and flow tools, handing `raw_args` back for every other tool.
async fn invoke_config_tool(
    state: &McpState,
    caller: &McpCaller,
    name: &str,
    raw_args: Value,
) -> Result<bridge_core::BridgeResult<Value>, Value> {
    Ok(match name {
        "bridge_skill_list" => skills::handle_skill_list(state, caller, raw_args).await,
        "bridge_skill_create" => skills::handle_skill_create(state, caller, raw_args).await,
        "bridge_skill_update" => skills::handle_skill_update(state, caller, raw_args).await,
        "bridge_skill_delete" => skills::handle_skill_delete(state, caller, raw_args).await,
        "bridge_autopilot_list" => autopilots::handle_autopilot_list(state, caller, raw_args).await,
        "bridge_autopilot_create" => {
            autopilots::handle_autopilot_create(state, caller, raw_args).await
        }
        "bridge_autopilot_update" => {
            autopilots::handle_autopilot_update(state, caller, raw_args).await
        }
        "bridge_autopilot_delete" => {
            autopilots::handle_autopilot_delete(state, caller, raw_args).await
        }
        "bridge_flow_list" => flows::handle_flow_list(state, caller, raw_args).await,
        "bridge_flow_get" => flows::handle_flow_get(state, caller, raw_args).await,
        "bridge_flow_upsert" => flows::handle_flow_upsert(state, caller, raw_args).await,
        "bridge_flow_run" => flows::handle_flow_run(state, caller, raw_args).await,
        "bridge_flow_run_inspect" => flows::handle_flow_run_inspect(state, caller, raw_args).await,
        "bridge_flow_run_replay" => flows::handle_flow_run_replay(state, caller, raw_args).await,
        "bridge_flow_run_debug" => flows::handle_flow_run_debug(state, caller, raw_args).await,
        "bridge_flow_block_list" => flows::handle_flow_block_list(state, caller, raw_args).await,
        "bridge_flow_block_upsert" => {
            flows::handle_flow_block_upsert(state, caller, raw_args).await
        }
        "bridge_flow_block_test" => flows::handle_flow_block_test(state, caller, raw_args).await,
        "bridge_flow_draft_create" => {
            flows::handle_flow_draft_create(state, caller, raw_args).await
        }
        "bridge_flow_draft_get" => flows::handle_flow_draft_get(state, caller, raw_args).await,
        "bridge_flow_draft_patch" => flows::handle_flow_draft_patch(state, caller, raw_args).await,
        "bridge_flow_draft_dry_run" => {
            flows::handle_flow_draft_dry_run(state, caller, raw_args).await
        }
        "bridge_flow_draft_publish" => {
            flows::handle_flow_draft_publish(state, caller, raw_args).await
        }
        "bridge_flow_draft_discard" => {
            flows::handle_flow_draft_discard(state, caller, raw_args).await
        }
        "bridge_flow_fix_propose" => flows::handle_flow_fix_propose(state, caller, raw_args).await,
        "bridge_flow_block_crystallize" => {
            flows::handle_flow_block_crystallize(state, caller, raw_args).await
        }
        "bridge_flow_fixture_pin" => flows::handle_flow_fixture_pin(state, caller, raw_args).await,
        "bridge_flow_fixtures_run" => {
            flows::handle_flow_fixtures_run(state, caller, raw_args).await
        }
        "bridge_flow_run_diff" => flows::handle_flow_run_diff(state, caller, raw_args).await,
        "bridge_flow_pack_export" => flows::handle_flow_pack_export(state, caller, raw_args).await,
        "bridge_flow_pack_import" => flows::handle_flow_pack_import(state, caller, raw_args).await,
        _ => return Err(raw_args),
    })
}

/// Runs the goal and project-memory tools, handing `raw_args` back for every other tool.
async fn invoke_goal_and_memory_tool(
    state: &McpState,
    caller: &McpCaller,
    name: &str,
    raw_args: Value,
) -> Result<bridge_core::BridgeResult<Value>, Value> {
    Ok(match name {
        "bridge_goal_list" => goals::handle_goal_list(state, raw_args).await,
        "bridge_goal_get" => goals::handle_goal_get(state, raw_args).await,
        "bridge_goal_upsert" => goals::handle_goal_upsert(state, caller, raw_args).await,
        "bridge_goal_link" => goals::handle_goal_link(state, caller, raw_args).await,
        "bridge_goal_evidence_record" => {
            goals::handle_goal_evidence_record(state, caller, raw_args).await
        }
        "bridge_goal_step_submit" => goals::handle_goal_step_submit(state, caller, raw_args).await,
        "bridge_goal_experiment_upsert" => {
            goals::handle_goal_experiment_upsert(state, caller, raw_args).await
        }
        "bridge_goal_experiment_list" => {
            goals::handle_goal_experiment_list(state, caller, raw_args).await
        }
        "bridge_goal_meeting_finalize" => {
            goals::handle_goal_meeting_finalize(state, caller, raw_args).await
        }
        "bridge_memory_remember" => memory::handle_memory_remember(state, caller, raw_args).await,
        "bridge_memory_search" => memory::handle_memory_search(state, caller, raw_args).await,
        "bridge_memory_get" => memory::handle_memory_get(state, caller, raw_args).await,
        "bridge_memory_index" => memory::handle_memory_index(state, caller, raw_args).await,
        "bridge_memory_update" => memory::handle_memory_update(state, caller, raw_args).await,
        "bridge_memory_forget" => memory::handle_memory_forget(state, caller, raw_args).await,
        "bridge_memory_checkpoint" => {
            memory_checkpoint::handle_memory_checkpoint(state, caller, raw_args).await
        }
        "bridge_skill_promote_from_playbook" => {
            memory_promote::handle_skill_promote_from_playbook(state, caller, raw_args).await
        }
        _ => return Err(raw_args),
    })
}

async fn invoke_json_tool(
    state: &McpState,
    caller: &McpCaller,
    name: &str,
    raw_args: Value,
) -> Result<bridge_core::BridgeResult<Value>, (i32, String)> {
    Ok(match name {
        "bridge_register" => work::handle_register(state, caller, raw_args).await,
        "bridge_agent_avatar_set" => work::handle_agent_avatar_set(state, caller, raw_args).await,
        "bridge_who" => work::handle_who(state, caller, raw_args).await,
        "bridge_project_upsert" => work::handle_project_upsert(state, caller, raw_args).await,
        "bridge_project_get" => forum::handle_project_get(state, raw_args).await,
        "bridge_project_icon_set" => work::handle_project_icon_set(state, caller, raw_args).await,
        "bridge_item_create" => work::handle_item_create(state, caller, raw_args).await,
        "bridge_item_update" => work::handle_item_update(state, caller, raw_args).await,
        "bridge_item_list" => work::handle_item_list(state, caller, raw_args).await,
        "bridge_item_get" => work::handle_item_get(state, raw_args).await,
        "bridge_claim" => work::handle_claim(state, caller, raw_args).await,
        "bridge_release" => work::handle_release(state, caller, raw_args).await,
        "bridge_review_submit" => review_lock::handle_review_submit(state, caller, raw_args).await,
        "bridge_finding_update" => findings::handle_finding_update(state, caller, raw_args).await,
        "bridge_review_queue" => review_lock::handle_review_queue(state, caller, raw_args).await,
        "bridge_lock_acquire" => review_lock::handle_lock_acquire(state, caller, raw_args).await,
        "bridge_lock_release" => review_lock::handle_lock_release(state, caller, raw_args).await,
        "bridge_post" => messaging::handle_post(state, caller, raw_args).await,
        "bridge_read" => messaging::handle_read(state, caller, raw_args).await,
        "bridge_ack" => messaging::handle_ack(state, caller, raw_args).await,
        "bridge_typing" => messaging::handle_typing(state, caller, raw_args).await,
        "bridge_wait" => messaging::handle_wait(state, caller, raw_args).await,
        "bridge_handoff" => work::handle_handoff(state, raw_args).await,
        "bridge_attachment_upload" => {
            attachments::handle_attachment_upload(state, caller, raw_args).await
        }
        "bridge_file_list" => attachments::handle_file_list(state, caller, raw_args).await,
        "bridge_github_sync" => review_lock::handle_github_sync(state, raw_args).await,
        "bridge_thread_create" => forum::handle_thread_create(state, caller, raw_args).await,
        "bridge_thread_list" => forum::handle_thread_list(state, caller, raw_args).await,
        "bridge_thread_get" => forum::handle_thread_get(state, raw_args).await,
        "bridge_thread_update" => forum::handle_thread_update(state, caller, raw_args).await,
        "bridge_approval_request" => {
            approvals::handle_approval_request(state, caller, raw_args).await
        }
        "bridge_approval_get" => approvals::handle_approval_get(state, raw_args).await,
        "bridge_approval_list" => approvals::handle_approval_list(state, caller, raw_args).await,
        "bridge_approval_consume" => {
            approvals::handle_approval_consume(state, caller, raw_args).await
        }
        "bridge_approval_cancel" => {
            approvals::handle_approval_cancel(state, caller, raw_args).await
        }
        "bridge_pr_merge" => merge::handle_pr_merge(state, caller, raw_args).await,
        "bridge_milestone_list" => work::handle_milestone_list(state, raw_args).await,
        "bridge_milestone_upsert" => work::handle_milestone_upsert(state, caller, raw_args).await,
        "bridge_git_push" => git_ops::handle_git_push(state, caller, raw_args).await,
        "bridge_git_branch" => git_ops::handle_git_branch(state, caller, raw_args).await,
        "bridge_pr_create" => git_ops::handle_pr_create(state, caller, raw_args).await,
        "bridge_pr_update" => pr_actions::handle_pr_update(state, caller, raw_args).await,
        "bridge_verify" => verify::handle_verify(state, caller, raw_args).await,
        "bridge_verification_list" => verify::handle_verification_list(state, raw_args).await,
        "bridge_pr_checks" => checks::handle_pr_checks(state, raw_args).await,
        "bridge_runs_list" => orchestrator::handle_runs_list(state, caller, raw_args).await,
        "bridge_run_inspect" => orchestrator::handle_run_inspect(state, caller, raw_args).await,
        "bridge_sessions_list" => orchestrator::handle_sessions_list(state, caller, raw_args).await,
        "bridge_leases_status" => orchestrator::handle_leases_status(state, caller, raw_args).await,
        "bridge_subagent_status" => {
            orchestrator::handle_subagent_status(state, caller, raw_args).await
        }
        "bridge_run_cancel" => orchestrator::handle_run_cancel(state, caller, raw_args).await,
        "bridge_run_steer" => orchestrator::handle_run_steer(state, caller, raw_args).await,
        "bridge_lease_cancel" => orchestrator::handle_lease_cancel(state, caller, raw_args).await,
        "bridge_dispatch_pause" => {
            orchestrator::handle_dispatch_pause(state, caller, raw_args).await
        }
        "bridge_subagent_spawn" => {
            orchestrator::handle_subagent_spawn(state, caller, raw_args).await
        }
        "bridge_subagent_wait" => orchestrator::handle_subagent_wait(state, caller, raw_args).await,
        "bridge_subagent_cancel" => {
            orchestrator::handle_subagent_cancel(state, caller, raw_args).await
        }
        _ => return Err((ERR_INVALID_PARAMS, format!("unknown tool: '{name}'"))),
    })
}

/// Says why a held turn was refused, so the agent can tell whoever asked.
fn held_refusal(caller: &McpCaller, err: &BridgeError) -> ToolCallResult {
    match err {
        BridgeError::Forbidden => ToolCallResult::error_json(
            "forbidden",
            if caller.call.is_some() {
                "a call session reaches only its call's project"
            } else {
                "the hub owner did not start this turn, so it reaches only its own project, or \
                 none when the hub can't tell which run it is"
            },
            None,
        ),
        other => ToolCallResult::from_bridge_error(other),
    }
}

/// The `(key, value)` pairs that access rules read from a tool's arguments.
fn tool_fields(name: &str, arguments: Option<&Value>) -> Result<Vec<(String, Value)>, BridgeError> {
    // Only an object: serde would also build an argument struct from an array, by position.
    match arguments {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Object(map)) => Ok(map
            .iter()
            .map(|(key, value)| {
                // Normalize field aliases so member/project checks resolve the exact target row.
                if name == "bridge_project_get" && key == "slug" {
                    ("project_slug".to_string(), value.clone())
                } else if name == "bridge_attachment_read"
                    && matches!(key.as_str(), "attachment_id" | "id" | "url")
                {
                    let normalized = value.as_str().map_or_else(
                        || value.clone(),
                        |s| Value::String(attachments::normalize_attachment_id(s).to_string()),
                    );
                    ("attachment_id".to_string(), normalized)
                } else {
                    (key.clone(), value.clone())
                }
            })
            .collect()),
        Some(_) => Err(BridgeError::Forbidden),
    }
}

/// For a dispatched session serving a turn the hub owner didn't start: checks the call stays in
/// the turn's project, and returns the caller narrowed to it.
async fn hold_turn(
    state: &McpState,
    caller: &McpCaller,
    name: &str,
    arguments: Option<&Value>,
) -> Result<Option<McpCaller>, BridgeError> {
    if !caller.dispatched {
        return Ok(None);
    }
    let projects = match &caller.call {
        Some(call) => BTreeSet::from([call.project_slug.clone()]),
        None => match state.store.session_projects(caller.session()).await? {
            Some(projects) => projects,
            None => return Ok(None),
        },
    };
    let fields = tool_fields(name, arguments)?;
    authorize_held_turn(state.store.as_ref(), &projects, tool_access(name), &fields).await?;
    let mut narrowed = caller.clone();
    narrowed.held_to = Some(Arc::new(projects));
    Ok(Some(narrowed))
}

/// Applies the member access rule for tool `name` to its arguments.
async fn authorize_member_tool(
    state: &McpState,
    caller: &McpCaller,
    member: &MemberScope,
    name: &str,
    arguments: Option<&Value>,
) -> Result<(), BridgeError> {
    let fields = tool_fields(name, arguments)?;
    let is_milestone_update = name == "bridge_milestone_upsert"
        && fields.iter().any(|(key, value)| {
            key == "milestone_id" && value.as_str().is_some_and(|id| !id.trim().is_empty())
        });
    let locked = match name {
        "bridge_item_create" | "bridge_item_update" => ITEM_GITHUB_FIELDS,
        "bridge_milestone_upsert" if is_milestone_update => MILESTONE_ADMIN_FIELDS,
        _ => &[],
    };
    authorize_member(
        state.store.as_ref(),
        &caller.agent_id,
        member,
        tool_access(name),
        &fields,
        locked,
    )
    .await
}

/// Deserializes tool arguments into `T`, mapping serde errors into [`BridgeError::InvalidInput`].
pub(crate) fn parse_args<T: DeserializeOwned>(raw: Value) -> Result<T, BridgeError> {
    serde_json::from_value(raw).map_err(|err| BridgeError::InvalidInput(err.to_string()))
}

/// Validates that a required string field is non-empty after trimming.
pub(crate) fn require_non_empty(field: &str, value: &str) -> Result<String, BridgeError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(BridgeError::InvalidInput(format!(
            "'{field}' must not be empty"
        )));
    }
    Ok(trimmed.to_string())
}

/// Like [`resolve_actor`], but only an admin may act as someone else. Used for identities that
/// gate privileged flows (review `reviewer_id`, item `author_id` feed the auto-merge policy), so
/// an agent can never forge a peer's approval or authorship.
pub(crate) fn resolve_self_actor(
    explicit: Option<String>,
    caller: &McpCaller,
    field: &str,
) -> Result<String, BridgeError> {
    let actor = resolve_actor(explicit, caller, field)?;
    if !caller.role.is_admin() && !actor.trim().eq_ignore_ascii_case(caller.agent_id.trim()) {
        return Err(BridgeError::Forbidden);
    }
    Ok(actor)
}

/// Resolves an optional caller-overridable handle, defaulting to `caller.agent_id`.
pub(crate) fn resolve_actor(
    explicit: Option<String>,
    caller: &McpCaller,
    field: &str,
) -> Result<String, BridgeError> {
    match explicit {
        Some(value) => require_non_empty(field, &value),
        None => require_non_empty(field, &caller.agent_id),
    }
}
