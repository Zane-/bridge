//! REST handlers for first-class approval/decision cards and forum thread following.

use std::cmp::{Ordering, Reverse};
use std::str::FromStr;

use axum::Json;
use axum::extract::{Extension, Path, Query, State};
use axum::http::HeaderMap;
use bridge_core::{
    AgentRole, ApprovalFilter, ApprovalKind, ApprovalOptionInput, ApprovalRequest, ApprovalState,
    BridgeError, CreateApproval, DecideApproval, MILESTONE_HUMAN_CHECK_ACTION_KIND,
    MILESTONE_HUMAN_CHECK_PAUSE_OPTION, MemberRole, MessageSource,
    PINNED_BUDGET_DECISION_ACTION_KIND, ProjectDispatchSettingsPatch, SYSTEM_AUTHOR_ID,
    TOOL_COMMAND_APPROVAL_ACTION_KIND, ThreadFollow, ToolCommandApprovalEffect, UpdateMilestone,
    normalize_toolchains, resolve_tool_command_approval_effect,
};
use bridge_mcp::McpCaller;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::auth::{require_admin, require_write};
use crate::error::ApiResult;
use crate::routes::me::require_signed_in;
use crate::routes::{clean_opt, extract_caller};
use crate::state::AppState;

const DEFAULT_APPROVAL_LIST_LIMIT: usize = 50;
const MAX_APPROVAL_LIST_LIMIT: usize = 200;

#[derive(Debug, Default, Deserialize)]
pub struct ListApprovalsQuery {
    #[serde(default, alias = "project_slug")]
    pub project: Option<String>,
    /// Optional channel/thread filter (`general`, `thread:<id>`, `item:<id>`, ...).
    #[serde(default)]
    pub channel: Option<String>,
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
}

fn approval_activity_ts(card: &ApprovalRequest) -> &str {
    card.decided_at
        .as_deref()
        .filter(|s| !s.is_empty())
        .or_else(|| (!card.updated_at.is_empty()).then_some(card.updated_at.as_str()))
        .unwrap_or(card.created_at.as_str())
}

/// Pending cards first, then newest activity (`decided_at`, else `updated_at`, else `created_at`),
/// matching `bridge_store::approvals::list_approvals_with_kind`.
fn approval_activity_order(a: &ApprovalRequest, b: &ApprovalRequest) -> Ordering {
    let pending_rank = |card: &ApprovalRequest| card.state != ApprovalState::Pending;
    pending_rank(a)
        .cmp(&pending_rank(b))
        .then_with(|| Reverse(approval_activity_ts(a)).cmp(&Reverse(approval_activity_ts(b))))
        .then_with(|| Reverse(a.created_at.as_str()).cmp(&Reverse(b.created_at.as_str())))
        .then_with(|| Reverse(a.id.as_str()).cmp(&Reverse(b.id.as_str())))
}

/// `GET /api/approvals`
pub async fn list_approvals(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Query(query): Query<ListApprovalsQuery>,
) -> ApiResult<Json<Vec<ApprovalRequest>>> {
    let caller = extract_caller(caller_ext)?;
    let parsed_state = clean_opt(query.state)
        .map(|s| ApprovalState::from_str(&s))
        .transpose()?;
    let parsed_kind = clean_opt(query.kind)
        .map(|k| ApprovalKind::from_str(&k))
        .transpose()?;
    let filter = ApprovalFilter {
        project_slug: clean_opt(query.project),
        channel: clean_opt(query.channel),
        state: parsed_state,
        limit: query.limit,
    };
    let reach = caller.reach(MemberRole::Viewer);
    let approvals = if reach.is_all() {
        state
            .store
            .list_approvals_with_kind(filter, parsed_kind)
            .await?
    } else {
        let mut cards = reach
            .gather(filter.project_slug.clone(), |project_slug| {
                state.store.list_approvals_with_kind(
                    ApprovalFilter {
                        project_slug,
                        ..filter.clone()
                    },
                    parsed_kind,
                )
            })
            .await?;
        reach.retain(&mut cards, |card| &card.project_slug);
        cards.sort_by(approval_activity_order);
        let effective_limit = filter
            .limit
            .unwrap_or(DEFAULT_APPROVAL_LIST_LIMIT)
            .clamp(1, MAX_APPROVAL_LIST_LIMIT);
        cards.truncate(effective_limit);
        cards
    };
    Ok(Json(approvals))
}

/// `GET /api/approvals/{id}` — canonical lookup by approval ID.
pub async fn get_approval(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
) -> ApiResult<Json<ApprovalRequest>> {
    let _caller = extract_caller(caller_ext)?;
    let approval = state
        .store
        .get_approval(id.trim())
        .await?
        .ok_or_else(|| BridgeError::NotFound(format!("approval '{}'", id.trim())))?;
    Ok(Json(approval))
}

#[derive(Debug, Deserialize)]
pub struct CreateApprovalBody {
    #[serde(alias = "project")]
    pub project_slug: String,
    #[serde(default = "default_channel")]
    pub channel: String,
    #[serde(default)]
    pub kind: ApprovalKind,
    #[serde(default)]
    pub action_kind: String,
    pub title: String,
    #[serde(default)]
    pub target: String,
    #[serde(default)]
    pub multi_select: bool,
    #[serde(default)]
    pub min_selections: Option<u32>,
    #[serde(default)]
    pub max_selections: Option<u32>,
    #[serde(default)]
    pub allow_other: bool,
    #[serde(default)]
    pub details: String,
    #[serde(default)]
    pub options: Vec<ApprovalOptionInput>,
    #[serde(default)]
    pub ttl_secs: Option<u64>,
    #[serde(default = "default_true")]
    pub post_message: bool,
}

fn default_channel() -> String {
    "general".to_string()
}

const fn default_true() -> bool {
    true
}

/// `POST /api/approvals`
pub async fn create_approval(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Json(body): Json<CreateApprovalBody>,
) -> ApiResult<Json<ApprovalRequest>> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;
    if body
        .action_kind
        .trim()
        .eq_ignore_ascii_case(PINNED_BUDGET_DECISION_ACTION_KIND)
    {
        return Err(BridgeError::Forbidden.into());
    }

    let created = state
        .store
        .create_approval(CreateApproval {
            project_slug: body.project_slug,
            channel: body.channel,
            requester_id: caller.agent_id,
            requester_role: Some(caller.role),
            kind: body.kind,
            action_kind: body.action_kind,
            title: body.title,
            target: body.target,
            multi_select: body.multi_select,
            min_selections: body.min_selections,
            max_selections: body.max_selections,
            allow_other: body.allow_other,
            details: body.details,
            options: body.options,
            ttl_secs: body.ttl_secs,
            post_message: body.post_message,
            source: if caller.dispatched {
                MessageSource::Dispatched
            } else {
                MessageSource::Web
            },
            session_run_id: caller.dispatched_run_id.clone(),
        })
        .await?;
    Ok(Json(created))
}

#[derive(Debug, Deserialize)]
pub struct DecideApprovalBody {
    /// Single chosen label (approval cards, or single-pick decision cards).
    #[serde(default)]
    pub decision: String,
    /// Decision cards: every picked option label.
    #[serde(default)]
    pub selected_options: Vec<String>,
    /// Decision cards with `allow_other`: free-form answer. `decision_text` (the response field
    /// name) is accepted as an alias so clients can echo the stored shape.
    #[serde(default, alias = "decision_text")]
    pub other_text: Option<String>,
    /// Tool-command approval cards: optional validated granular command prefix override
    /// (e.g. `"python3 scripts/check-filenames.py"` instead of blanket `"python3"`).
    #[serde(default)]
    pub allowed_command: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
}

/// `POST /api/approvals/{id}/decide`: the hub owner, or a signed-in member who is Admin on the
/// card's project (see [`bridge_core::BridgeStore::list_member_approval_projects`]).
///
/// Atomically records the operator decision AND appends the immutable audit message inside the
/// same database transaction.
pub async fn decide_approval(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<DecideApprovalBody>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    if caller.member.is_some() {
        require_signed_in(&state, &caller, &headers).await?;
    } else {
        require_admin(&caller)?;
    }

    let (decided, audit_msg) = state
        .store
        .decide_approval(DecideApproval {
            approval_id: id.trim().to_string(),
            decision: body.decision,
            selected_options: body.selected_options,
            other_text: body.other_text,
            allowed_command: body.allowed_command,
            note: body.note,
            decided_by: caller.agent_id.clone(),
            decided_by_role: Some(caller.role),
            source: MessageSource::Web,
        })
        .await?;

    let is_owner_web_admin =
        caller.member.is_none() && caller.held_to.is_none() && !caller.dispatched;
    let mut applied_project_settings = false;
    if is_owner_web_admin
        && decided.action_kind == TOOL_COMMAND_APPROVAL_ACTION_KIND
        && decided.decision_approved == Some(true)
        && let Some(decision) = decided.decision.as_deref()
        && let Some(effect) = resolve_tool_command_approval_effect(&decided.target, decision)?
        && matches!(
            effect,
            ToolCommandApprovalEffect::EnableToolchain(_)
                | ToolCommandApprovalEffect::AllowCommandAlways(_)
        )
    {
        apply_permanent_tool_command_approval(&state, &decided, effect, &caller.agent_id).await?;
        applied_project_settings = true;
    }

    if is_owner_web_admin
        && decided.action_kind == MILESTONE_HUMAN_CHECK_ACTION_KIND
        && decided.requester_id == SYSTEM_AUTHOR_ID
    {
        apply_milestone_human_check_decision(&state, &decided).await?;
    }

    if is_owner_web_admin && decided.action_kind == PINNED_BUDGET_DECISION_ACTION_KIND {
        crate::memory::reconcile_pinned_budget_decision(&state, &decided).await;
    }

    Ok(Json(json!({
        "approval": decided,
        "audit_message_seq": audit_msg.seq,
        "applied_project_settings": applied_project_settings,
    })))
}

async fn apply_milestone_human_check_decision(
    state: &AppState,
    card: &ApprovalRequest,
) -> ApiResult<()> {
    let pause_chosen = card
        .decision
        .as_deref()
        .is_some_and(|d| d.eq_ignore_ascii_case(MILESTONE_HUMAN_CHECK_PAUSE_OPTION))
        || card
            .selected_options
            .iter()
            .any(|s| s.eq_ignore_ascii_case(MILESTONE_HUMAN_CHECK_PAUSE_OPTION));
    if pause_chosen {
        if let Some(milestone_id) = card
            .target
            .strip_prefix("milestone:")
            .map(str::trim)
            .filter(|id| !id.is_empty())
            && let Some(milestone) = state.store.get_milestone(milestone_id).await?
            && milestone
                .project_slug
                .eq_ignore_ascii_case(&card.project_slug)
        {
            state
                .store
                .update_milestone(
                    milestone_id,
                    UpdateMilestone {
                        auto_drive: Some(false),
                        ..Default::default()
                    },
                )
                .await?;
        }
    } else {
        state.work_queue_wake.notify_one();
    }
    Ok(())
}

/// Applies a permanent "Allow always" tool-command approval card to the project's live dispatch
/// settings (enabling the matching toolchain preset when chosen, or appending the validated command
/// prefix to `allowed_commands`) and marks the card consumed so it is not reused as a one-time grant.
async fn apply_permanent_tool_command_approval(
    state: &AppState,
    card: &ApprovalRequest,
    effect: ToolCommandApprovalEffect,
    actor_id: &str,
) -> ApiResult<()> {
    let current = state
        .store
        .list_project_dispatch_settings()
        .await?
        .into_iter()
        .find(|row| row.project_slug.eq_ignore_ascii_case(&card.project_slug));

    let patch = match effect {
        ToolCommandApprovalEffect::EnableToolchain(preset) => {
            let mut next = state
                .dispatch_baseline
                .effective_toolchains_for(&card.project_slug, current.as_ref());
            next.push(preset);
            ProjectDispatchSettingsPatch {
                toolchains: Some(Some(normalize_toolchains(next))),
                ..Default::default()
            }
        }
        ToolCommandApprovalEffect::AllowCommandAlways(command) => {
            let mut next = current
                .and_then(|row| row.allowed_commands)
                .unwrap_or_default();
            if !next.iter().any(|existing| existing == &command) {
                next.push(command);
            }
            ProjectDispatchSettingsPatch {
                allowed_commands: Some(Some(next)),
                ..Default::default()
            }
        }
        ToolCommandApprovalEffect::AllowCommandOnce(_) => return Ok(()),
    };

    state
        .store
        .patch_project_dispatch_settings(&card.project_slug, patch, actor_id)
        .await?;
    let _ = state
        .store
        .consume_approval(&card.id, &card.requester_id)
        .await;
    Ok(())
}

/// `POST /api/approvals/{id}/consume` — atomically marks an approved card as used (one-time).
pub async fn consume_approval(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
) -> ApiResult<Json<ApprovalRequest>> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;
    let consumed = state
        .store
        .consume_approval(id.trim(), &caller.agent_id)
        .await?;
    Ok(Json(consumed))
}

/// `POST /api/approvals/{id}/cancel` (requester or admin)
pub async fn cancel_approval(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
) -> ApiResult<Json<ApprovalRequest>> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;
    let cancelled = state
        .store
        .cancel_approval(id.trim(), &caller.agent_id, caller.role == AgentRole::Admin)
        .await?;
    Ok(Json(cancelled))
}

#[derive(Debug, Deserialize)]
pub struct ThreadFollowBody {
    pub following: bool,
}

/// `POST /api/threads/{id}/follow`
pub async fn set_thread_follow(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
    Json(body): Json<ThreadFollowBody>,
) -> ApiResult<Json<ThreadFollow>> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;
    let pref = state
        .store
        .set_thread_follow(id.trim(), &caller.agent_id, body.following)
        .await?;
    Ok(Json(pref))
}
