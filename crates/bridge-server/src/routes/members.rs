//! REST handlers for project invites, members and work grants. All of them require the hub admin.
//! Redeeming an invite is public and lives in `join.rs`.

use axum::Json;
use axum::Router;
use axum::extract::{Extension, Path, Query, State};
use axum::http::StatusCode;
use axum::routing::{delete, get, put};
use bridge_core::{
    CreateInvite, CreatedInvite, DelegationGrant, Member, MemberRole, ProjectInvite,
    ProjectMembership,
};
use bridge_mcp::McpCaller;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::auth::require_admin;
use crate::error::{ApiError, ApiResult};
use crate::routes::{clean_opt, extract_caller};
use crate::state::AppState;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/projects/{slug}/invites",
            get(list_invites).post(create_invite),
        )
        .route("/api/invites/{id}", delete(revoke_invite))
        .route("/api/members", get(list_members))
        .route("/api/members/{id}", delete(revoke_member))
        .route(
            "/api/members/{id}/daily-turn-limit",
            put(set_turn_limit).delete(remove_turn_limit),
        )
        .route("/api/projects/{slug}/delegation", get(list_grants))
        .route(
            "/api/projects/{slug}/delegation/{member_id}",
            put(set_grant).delete(remove_grant),
        )
        .route(
            "/api/projects/{slug}/members/{member_id}",
            put(set_membership).delete(remove_membership),
        )
}

fn require_owner(caller_ext: Option<Extension<McpCaller>>) -> ApiResult<McpCaller> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    Ok(caller)
}

async fn require_project(state: &AppState, slug: &str) -> ApiResult<()> {
    match state.store.get_project(slug).await? {
        Some(_) => Ok(()),
        None => Err(ApiError::not_found(format!("project '{slug}'"))),
    }
}

/// `GET /api/projects/{slug}/invites`
async fn list_invites(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(slug): Path<String>,
) -> ApiResult<Json<Vec<ProjectInvite>>> {
    require_owner(caller_ext)?;
    require_project(&state, slug.trim()).await?;
    Ok(Json(state.store.list_invites(slug.trim()).await?))
}

#[derive(Debug, Deserialize)]
struct CreateInviteRequest {
    role: MemberRole,
    #[serde(default)]
    expires_in_secs: Option<u64>,
}

/// `POST /api/projects/{slug}/invites`. The response is the only time the code is shown.
async fn create_invite(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(slug): Path<String>,
    Json(body): Json<CreateInviteRequest>,
) -> ApiResult<(StatusCode, Json<CreatedInvite>)> {
    let caller = require_owner(caller_ext)?;
    let created = state
        .store
        .create_invite(CreateInvite {
            project_slug: slug.trim().to_string(),
            role: body.role,
            created_by: caller.agent_id,
            expires_in_secs: body.expires_in_secs,
        })
        .await?;
    Ok((StatusCode::CREATED, Json(created)))
}

/// `DELETE /api/invites/{id}`
async fn revoke_invite(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
) -> ApiResult<Json<ProjectInvite>> {
    require_owner(caller_ext)?;
    Ok(Json(state.store.revoke_invite(id.trim()).await?))
}

#[derive(Debug, Deserialize)]
struct MembersQuery {
    #[serde(default)]
    project: Option<String>,
}

/// A member with their project roles and the agent handles they own.
#[derive(Debug, Serialize)]
struct MemberSummary {
    #[serde(flatten)]
    member: Member,
    projects: Vec<ProjectMembership>,
    agent_ids: Vec<String>,
}

/// `GET /api/members?project=<slug>`. Without `project`, everyone including revoked members.
async fn list_members(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Query(query): Query<MembersQuery>,
) -> ApiResult<Json<Vec<MemberSummary>>> {
    require_owner(caller_ext)?;
    let project = clean_opt(query.project);
    if let Some(slug) = project.as_deref() {
        require_project(&state, slug).await?;
    }
    let members = state.store.list_members().await?;
    let memberships = state.store.list_project_memberships(None, None).await?;
    let tokens = state.store.list_tokens().await?;

    let summaries = members
        .into_iter()
        .filter_map(|member| {
            let projects: Vec<ProjectMembership> = memberships
                .iter()
                .filter(|m| m.member_id == member.id)
                .cloned()
                .collect();
            if let Some(slug) = project.as_deref()
                && !projects.iter().any(|m| m.project_slug == slug)
            {
                return None;
            }
            let mut agent_ids: Vec<String> = tokens
                .iter()
                .filter(|t| t.revoked_at.is_none() && t.member_id.as_ref() == Some(&member.id))
                .map(|t| t.agent_id.clone())
                .collect();
            agent_ids.sort();
            agent_ids.dedup();
            Some(MemberSummary {
                member,
                projects,
                agent_ids,
            })
        })
        .collect();
    Ok(Json(summaries))
}

#[derive(Debug, Deserialize)]
struct SetMembershipRequest {
    role: MemberRole,
}

/// `PUT /api/projects/{slug}/members/{member_id}` changes a role, or adds an existing member.
async fn set_membership(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path((slug, member_id)): Path<(String, String)>,
    Json(body): Json<SetMembershipRequest>,
) -> ApiResult<Json<ProjectMembership>> {
    require_owner(caller_ext)?;
    Ok(Json(
        state
            .store
            .set_project_membership(member_id.trim(), slug.trim(), body.role)
            .await?,
    ))
}

/// `DELETE /api/projects/{slug}/members/{member_id}` removes access to one project.
async fn remove_membership(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path((slug, member_id)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    require_owner(caller_ext)?;
    let (slug, member_id) = (slug.trim(), member_id.trim());
    if !state
        .store
        .remove_project_membership(member_id, slug)
        .await?
    {
        return Err(ApiError::not_found(format!(
            "member '{member_id}' in project '{slug}'"
        )));
    }
    Ok(Json(json!({ "removed": true })))
}

/// `GET /api/projects/{slug}/delegation`: who may hand work to the hub owner's agents here.
async fn list_grants(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(slug): Path<String>,
) -> ApiResult<Json<Vec<DelegationGrant>>> {
    require_owner(caller_ext)?;
    require_project(&state, slug.trim()).await?;
    Ok(Json(state.store.list_delegation_grants(slug.trim()).await?))
}

/// `PUT /api/projects/{slug}/delegation/{member_id}`
async fn set_grant(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path((slug, member_id)): Path<(String, String)>,
) -> ApiResult<Json<DelegationGrant>> {
    require_owner(caller_ext)?;
    require_project(&state, slug.trim()).await?;
    Ok(Json(
        state
            .store
            .set_delegation_grant(member_id.trim(), slug.trim())
            .await?,
    ))
}

/// `DELETE /api/projects/{slug}/delegation/{member_id}` puts the person back to talk only.
async fn remove_grant(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path((slug, member_id)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    require_owner(caller_ext)?;
    let (slug, member_id) = (slug.trim(), member_id.trim());
    if !state.store.remove_delegation_grant(member_id, slug).await? {
        return Err(ApiError::not_found(format!(
            "work grant for member '{member_id}' in project '{slug}'"
        )));
    }
    Ok(Json(json!({ "removed": true })))
}

#[derive(Debug, Deserialize)]
struct SetTurnLimitRequest {
    limit: u32,
}

/// `PUT /api/members/{id}/daily-turn-limit` caps the turns a person may start each day on the hub
/// owner's agents, across every project. The day is UTC.
async fn set_turn_limit(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
    Json(body): Json<SetTurnLimitRequest>,
) -> ApiResult<Json<Member>> {
    require_owner(caller_ext)?;
    Ok(Json(
        state
            .store
            .set_member_daily_turn_limit(id.trim(), Some(body.limit))
            .await?,
    ))
}

/// `DELETE /api/members/{id}/daily-turn-limit`
async fn remove_turn_limit(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Member>> {
    require_owner(caller_ext)?;
    Ok(Json(
        state
            .store
            .set_member_daily_turn_limit(id.trim(), None)
            .await?,
    ))
}

/// `DELETE /api/members/{id}` revokes a person: their tokens and every project role.
async fn revoke_member(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Member>> {
    require_owner(caller_ext)?;
    Ok(Json(state.store.revoke_member(id.trim()).await?))
}
