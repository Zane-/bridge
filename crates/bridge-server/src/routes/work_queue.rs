//! REST handlers for the work queue.
//!
//! Only the hub owner starts or stops a shift. Both the hub owner and project contributors can
//! inspect queue status, and each human counterpart can opt only their own agents in or out.

use std::collections::{BTreeMap, BTreeSet};

use axum::Json;
use axum::extract::{Extension, Path, State};
use axum::http::HeaderMap;
use bridge_core::{
    AgentPresence, AgentRole, BridgeError, DISPATCHED_SESSION_HEADER, MemberRole,
    PermissionProfile, WorkQueueAgentOptIn, WorkQueueHandout, WorkQueueShift, format_timestamp,
};
use bridge_dispatch::{DispatchConfig, effective_agent_config};
use bridge_mcp::McpCaller;
use jiff::{Timestamp, ToSpan};
use serde::{Deserialize, Serialize};

use crate::auth::require_admin;
use crate::error::{ApiError, ApiResult};
use crate::routes::extract_caller;
use crate::routes::me::made_with_sign_in_token;
use crate::state::AppState;
use crate::work_queue::blocked_reason;

/// A shift longer than this is more likely a mistyped date than a plan.
const MAX_SHIFT_HOURS: i64 = 168;

/// One agent entry in the Work Queue "Select Agents" roster.
#[derive(Debug, Serialize)]
pub struct WorkQueueAgentEntry {
    pub agent_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// Owning member ID, or `None` for the hub owner's agents.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner_id: Option<String>,
    /// Human counterpart's display name for attribution in the UI.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner_name: Option<String>,
    pub opted_in: bool,
    /// `true` only when the signed-in caller is this agent's human counterpart.
    pub can_toggle: bool,
    pub eligible: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub eligibility_note: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct WorkQueueStatus {
    /// The running shift, or `None` once it has reached its stop time.
    pub shift: Option<WorkQueueShift>,
    /// Why nothing can be handed out on this hub.
    pub blocked: Option<&'static str>,
    /// Whether the signed-in caller can start, extend, or stop a shift (hub owner only).
    pub can_manage_shift: bool,
    /// Whether this hub has any invited members.
    pub has_members: bool,
    /// Selectable agent roster with per-agent opt-in and counterpart ownership flags.
    pub agents: Vec<WorkQueueAgentEntry>,
    /// This shift's handouts and any earlier ones still open.
    pub handouts: Vec<WorkQueueHandout>,
}

#[derive(Debug, Deserialize)]
pub struct StartShiftRequest {
    /// RFC 3339 timestamp.
    pub stop_at: String,
}

#[derive(Debug, Deserialize)]
pub struct SetQueueAgentRequest {
    pub opted_in: bool,
}

async fn caller_can_toggle_own_agents(
    state: &AppState,
    caller: &McpCaller,
    headers: &HeaderMap,
) -> ApiResult<bool> {
    if headers.contains_key(DISPATCHED_SESSION_HEADER) {
        return Ok(false);
    }
    if let Some(scope) = caller.member.as_deref() {
        return made_with_sign_in_token(state, &scope.member_id, headers).await;
    }
    Ok(caller.role == AgentRole::Admin)
}

fn is_opted_in_for(
    agent_id: &str,
    owner: Option<&str>,
    opt_ins: &BTreeMap<String, WorkQueueAgentOptIn>,
    has_members: bool,
) -> bool {
    match opt_ins.get(&agent_id.to_ascii_lowercase()) {
        Some(rec) => rec.opted_in && rec.opted_in_member_id.as_deref() == owner,
        None => !has_members,
    }
}

#[allow(clippy::too_many_lines)]
async fn build_queue_agents(
    state: &AppState,
    caller: &McpCaller,
    headers: &HeaderMap,
    config: Option<&DispatchConfig>,
    has_members: bool,
) -> ApiResult<Vec<WorkQueueAgentEntry>> {
    let human_signed_in = caller_can_toggle_own_agents(state, caller, headers).await?;
    let caller_member_id = caller.member.as_deref().map(|m| m.member_id.as_str());
    let opt_ins: BTreeMap<String, WorkQueueAgentOptIn> = state
        .store
        .list_work_queue_agent_opt_ins()
        .await?
        .into_iter()
        .map(|rec| (rec.agent_id.to_ascii_lowercase(), rec))
        .collect();
    let presence_by_id: BTreeMap<String, AgentPresence> = state
        .store
        .list_agents()
        .await?
        .into_iter()
        .map(|a| (a.agent_id.to_ascii_lowercase(), a))
        .collect();
    let overrides = state.store.list_agent_dispatch_settings().await?;
    let tokens = state.store.list_tokens().await?;
    let members = state.store.list_members().await?;

    let mut owner_by_agent: BTreeMap<String, String> = BTreeMap::new();
    let mut sign_in_token_ids: BTreeSet<String> = BTreeSet::new();
    let mut member_names: BTreeMap<String, String> = BTreeMap::new();
    for m in &members {
        if m.revoked_at.is_none() {
            member_names.insert(m.id.clone(), m.display_name.clone());
            if let Some(tid) = state.store.member_sign_in_token_id(&m.id).await? {
                sign_in_token_ids.insert(tid);
            }
        }
    }
    for tok in &tokens {
        if let Some(ref mid) = tok.member_id {
            owner_by_agent
                .entry(tok.agent_id.to_ascii_lowercase())
                .or_insert_with(|| mid.clone());
        }
    }

    let hub_owner_name = resolve_hub_owner_name(state, &tokens).await?;
    let visible_members = visible_member_ids(state, caller).await?;
    let mut entries = Vec::new();
    let mut seen = BTreeSet::new();

    if let Some(cfg) = config {
        for base in &cfg.agents {
            let eff = effective_agent_config(base, &overrides);
            let agent_id = eff.agent_id.trim().to_string();
            let key = agent_id.to_ascii_lowercase();
            if key.is_empty() || !seen.insert(key.clone()) {
                continue;
            }
            let owner_id = owner_by_agent.get(&key).cloned();
            let (eligible, note) = if !eff.enabled {
                (false, Some("Disabled in dispatcher".to_string()))
            } else if eff.permission_profile != PermissionProfile::WorktreeEdit {
                (false, Some("Read-only profile".to_string()))
            } else {
                (true, None)
            };
            let pres = presence_by_id.get(&key);
            let owner_name = match owner_id.as_deref() {
                None => Some(hub_owner_name.clone()),
                Some(mid) => member_names.get(mid).cloned(),
            };
            entries.push(WorkQueueAgentEntry {
                opted_in: is_opted_in_for(&agent_id, owner_id.as_deref(), &opt_ins, has_members),
                can_toggle: human_signed_in && owner_id.as_deref() == caller_member_id,
                display_name: pres.map(|p| p.display_name.clone()),
                owner_id,
                owner_name,
                eligible,
                eligibility_note: note,
                agent_id,
            });
        }
    }

    // Add member-owned agents (minted via `/api/me/agents`, excluding human sign-in tokens).
    for tok in &tokens {
        if tok.revoked_at.is_some() || sign_in_token_ids.contains(&tok.id) {
            continue;
        }
        let Some(ref member_id) = tok.member_id else {
            continue;
        };
        if let Some(ref allowed) = visible_members
            && !allowed.contains(member_id)
        {
            continue;
        }
        let key = tok.agent_id.to_ascii_lowercase();
        if !seen.insert(key.clone()) {
            continue;
        }
        let pres = presence_by_id.get(&key);
        let online = pres.is_some_and(|p| p.online);
        entries.push(WorkQueueAgentEntry {
            opted_in: is_opted_in_for(&tok.agent_id, Some(member_id), &opt_ins, has_members),
            can_toggle: human_signed_in && caller_member_id == Some(member_id.as_str()),
            display_name: pres.map(|p| p.display_name.clone()),
            owner_id: Some(member_id.clone()),
            owner_name: member_names.get(member_id).cloned(),
            eligible: online,
            eligibility_note: (!online).then(|| "Offline".to_string()),
            agent_id: tok.agent_id.clone(),
        });
    }

    entries.sort_by(|a, b| {
        b.can_toggle
            .cmp(&a.can_toggle)
            .then_with(|| b.opted_in.cmp(&a.opted_in))
            .then_with(|| {
                a.display_name
                    .as_deref()
                    .unwrap_or(&a.agent_id)
                    .to_ascii_lowercase()
                    .cmp(
                        &b.display_name
                            .as_deref()
                            .unwrap_or(&b.agent_id)
                            .to_ascii_lowercase(),
                    )
            })
    });
    Ok(entries)
}

async fn resolve_hub_owner_name(
    state: &AppState,
    tokens: &[bridge_core::TokenRecord],
) -> ApiResult<String> {
    if let Some(admin_tok) = tokens
        .iter()
        .find(|t| t.revoked_at.is_none() && t.member_id.is_none() && t.role == AgentRole::Admin)
    {
        if let Some(profile) = state.store.get_user_profile(&admin_tok.agent_id).await?
            && let Some(name) = profile.display_name
            && !name.trim().is_empty()
        {
            return Ok(name);
        }
        return Ok(admin_tok.agent_id.clone());
    }
    Ok("Hub owner".to_string())
}

async fn visible_member_ids(
    state: &AppState,
    caller: &McpCaller,
) -> ApiResult<Option<BTreeSet<String>>> {
    let reach = caller.reach(MemberRole::Viewer);
    if reach.is_all() {
        return Ok(None);
    }
    let memberships = state.store.list_project_memberships(None, None).await?;
    let mut visible = BTreeSet::new();
    if let Some(scope) = caller.member.as_deref() {
        visible.insert(scope.member_id.clone());
    }
    for m in memberships {
        if reach.includes(&m.project_slug) {
            visible.insert(m.member_id);
        }
    }
    Ok(Some(visible))
}

async fn status(
    state: &AppState,
    caller: &McpCaller,
    headers: &HeaderMap,
) -> ApiResult<WorkQueueStatus> {
    let config = state
        .dispatch_baseline
        .reloader()
        .map(|r| r.current_config());
    let now = format_timestamp(Timestamp::now());
    let shift = state
        .store
        .get_work_queue_shift()
        .await?
        .filter(|s| s.is_active(&now));
    let has_members = state.store.hub_has_members().await?;
    let reach = caller.reach(MemberRole::Viewer);
    let handouts = state
        .store
        .list_work_queue_handouts(shift.as_ref().map(|s| s.id.as_str()))
        .await?
        .into_iter()
        .filter(|h| reach.includes(&h.project_slug))
        .collect();
    let agents = build_queue_agents(state, caller, headers, config.as_ref(), has_members).await?;
    Ok(WorkQueueStatus {
        blocked: blocked_reason(state.store.as_ref(), config.as_ref()).await?,
        can_manage_shift: caller.member.is_none() && caller.role == AgentRole::Admin,
        has_members,
        agents,
        handouts,
        shift,
    })
}

/// `GET /api/dispatch/queue` (hub owner and project contributors)
pub async fn get_queue(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    headers: HeaderMap,
) -> ApiResult<Json<WorkQueueStatus>> {
    let caller = extract_caller(caller_ext)?;
    if caller.member.is_none() && caller.role != AgentRole::Admin {
        return Err(ApiError(BridgeError::Forbidden));
    }
    Ok(Json(status(&state, &caller, &headers).await?))
}

/// `PUT /api/dispatch/queue` (admin only): starts a shift or moves its stop time.
pub async fn start_shift(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    headers: HeaderMap,
    Json(body): Json<StartShiftRequest>,
) -> ApiResult<Json<WorkQueueStatus>> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    let stop_at: Timestamp = body.stop_at.trim().parse().map_err(|_| {
        BridgeError::InvalidInput("stop_at must be an RFC 3339 timestamp".to_string())
    })?;
    let now = Timestamp::now();
    let latest = now.checked_add(MAX_SHIFT_HOURS.hours()).unwrap_or(now);
    if stop_at <= now || stop_at > latest {
        return Err(BridgeError::InvalidInput(format!(
            "stop_at must be in the future and at most {MAX_SHIFT_HOURS} hours away"
        ))
        .into());
    }
    let config = state
        .dispatch_baseline
        .reloader()
        .map(|r| r.current_config());
    if let Some(reason) = blocked_reason(state.store.as_ref(), config.as_ref()).await? {
        return Err(BridgeError::Conflict(reason.to_string()).into());
    }
    state
        .store
        .start_work_queue_shift(&format_timestamp(stop_at), &caller.agent_id)
        .await?;
    state.work_queue_wake.notify_one();
    Ok(Json(status(&state, &caller, &headers).await?))
}

/// `DELETE /api/dispatch/queue` (admin only): ends the shift. Turns already handed out finish.
pub async fn stop_shift(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    headers: HeaderMap,
) -> ApiResult<Json<WorkQueueStatus>> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    state.store.stop_work_queue_shift().await?;
    Ok(Json(status(&state, &caller, &headers).await?))
}

/// `PUT /api/dispatch/queue/agents/{id}`: opts one agent in or out of the work queue.
///
/// Strictly enforces that the caller is a signed-in human (not an agent token or dispatched run)
/// and is this agent's human counterpart.
pub async fn set_agent_opt_in(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    headers: HeaderMap,
    Path(agent_id): Path<String>,
    Json(body): Json<SetQueueAgentRequest>,
) -> ApiResult<Json<WorkQueueStatus>> {
    let caller = extract_caller(caller_ext)?;
    if !caller_can_toggle_own_agents(&state, &caller, &headers).await? {
        return Err(ApiError(BridgeError::Forbidden));
    }
    let actor_member_id = caller.member.as_deref().map(|m| m.member_id.as_str());
    state
        .store
        .set_work_queue_agent_opt_in(&agent_id, body.opted_in, &caller.agent_id, actor_member_id)
        .await?;
    if body.opted_in {
        state.work_queue_wake.notify_one();
    }
    Ok(Json(status(&state, &caller, &headers).await?))
}
