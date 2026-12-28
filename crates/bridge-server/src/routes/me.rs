//! The signed-in caller's own account. A member uses it to connect their own agents, and to say
//! who else may hand those agents work.

use axum::Json;
use axum::Router;
use axum::extract::{Extension, Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::{delete, get, post, put};
use bridge_core::{
    AgentRole, BridgeError, CreateToken, DISPATCHED_SESSION_HEADER, HUB_OWNER_GRANTEE,
    MAX_MEMBER_HANDLE_LEN, MemberRole, MemberWorkGrant, TokenRecord,
};
use bridge_mcp::{McpCaller, MemberScope};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::auth::{extract_bearer_token, extract_session_cookie_from_headers};
use crate::error::{ApiError, ApiResult};
use crate::routes::{clean_opt, extract_caller};
use crate::state::AppState;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/me", get(get_me))
        .route("/api/me/agents", post(create_agent_token))
        .route("/api/me/agents/{id}", delete(revoke_agent_token))
        .route("/api/me/work-grants", get(list_work_grants))
        .route(
            "/api/me/work-grants/{slug}/{grantee}",
            put(set_work_grant).delete(remove_work_grant),
        )
}

fn require_member(caller: &McpCaller) -> ApiResult<&MemberScope> {
    caller.member.as_deref().ok_or_else(|| {
        ApiError(BridgeError::InvalidInput(
            "only members have tokens here; the hub owner manages tokens in /api/tokens"
                .to_string(),
        ))
    })
}

async fn active_tokens(state: &AppState, member_id: &str) -> ApiResult<Vec<TokenRecord>> {
    let mut tokens = state.store.list_tokens().await?;
    tokens.retain(|t| t.revoked_at.is_none() && t.member_id.as_deref() == Some(member_id));
    Ok(tokens)
}

/// The ID of the token this request was made with. A web client only holds it in a cookie it
/// cannot read, so it cannot tell which of the member's tokens is its own.
async fn current_token_id(state: &AppState, headers: &HeaderMap) -> ApiResult<Option<String>> {
    let Some(token) = extract_bearer_token(headers.get(header::AUTHORIZATION))
        .or_else(|| extract_session_cookie_from_headers(headers))
    else {
        return Ok(None);
    };
    Ok(state
        .store
        .authenticate_token(token)
        .await?
        .map(|record| record.id))
}

/// Whether this request was made with the token the member got from their invite, as opposed to
/// one they made for an agent.
pub(crate) async fn made_with_sign_in_token(
    state: &AppState,
    member_id: &str,
    headers: &HeaderMap,
) -> ApiResult<bool> {
    let current = current_token_id(state, headers).await?;
    let sign_in = state.store.member_sign_in_token_id(member_id).await?;
    Ok(current.is_some() && current == sign_in)
}

/// `GET /api/me`. `member` is `null` for the hub owner's own tokens.
async fn get_me(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    let member = match caller.member.as_deref() {
        None => None,
        Some(scope) => Some(json!({
            "id": scope.member_id,
            "display_name": scope.display_name,
            "projects": state
                .store
                .list_project_memberships(Some(&scope.member_id), None)
                .await?,
            "tokens": active_tokens(&state, &scope.member_id).await?,
        })),
    };
    Ok(Json(json!({
        "agent_id": caller.agent_id,
        "role": caller.role,
        "current_token_id": current_token_id(&state, &headers).await?,
        "member": member,
    })))
}

#[derive(Debug, Deserialize)]
struct CreateAgentTokenRequest {
    handle: String,
    #[serde(default)]
    model: Option<String>,
}

/// `POST /api/me/agents` mints a token for one of the member's own agents. It reaches the same
/// projects they do, and the response is the only time it is shown.
async fn create_agent_token(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Json(body): Json<CreateAgentTokenRequest>,
) -> ApiResult<impl IntoResponse> {
    let caller = extract_caller(caller_ext)?;
    let scope = require_member(&caller)?;
    let handle = body.handle.trim().to_ascii_lowercase();
    if handle.len() > MAX_MEMBER_HANDLE_LEN {
        return Err(ApiError(BridgeError::InvalidInput(format!(
            "a handle can be at most {MAX_MEMBER_HANDLE_LEN} characters"
        ))));
    }
    let created = state
        .store
        .create_member_token(
            &scope.member_id,
            CreateToken {
                name: format!("{} ({handle})", scope.display_name),
                agent_id: handle,
                role: AgentRole::Agent,
                model: clean_opt(body.model),
            },
        )
        .await?;
    Ok((
        StatusCode::CREATED,
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({ "record": created.record, "token": created.plaintext })),
    ))
}

/// `DELETE /api/me/agents/{id}` revokes one of the member's own tokens.
async fn revoke_agent_token(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
) -> ApiResult<Json<TokenRecord>> {
    let caller = extract_caller(caller_ext)?;
    let scope = require_member(&caller)?;
    let id = id.trim();
    // Someone else's token reads as missing.
    if !active_tokens(&state, &scope.member_id)
        .await?
        .iter()
        .any(|t| t.id == id)
    {
        return Err(ApiError::not_found(format!("token '{id}'")));
    }
    Ok(Json(state.store.revoke_token(id).await?))
}

/// The caller as a member signed in as themselves, for what a person alone may do, like deciding a
/// card or opening their machine to someone else: the tokens they made for their agents don't
/// count, and nor does a dispatched session.
pub(crate) async fn require_signed_in<'a>(
    state: &AppState,
    caller: &'a McpCaller,
    headers: &HeaderMap,
) -> ApiResult<&'a MemberScope> {
    let scope = require_member(caller)?;
    // Only `/mcp` fills in `McpCaller::dispatched`, so REST reads the header.
    if headers.contains_key(DISPATCHED_SESSION_HEADER)
        || !made_with_sign_in_token(state, &scope.member_id, headers).await?
    {
        return Err(ApiError(BridgeError::Forbidden));
    }
    Ok(scope)
}

/// Someone a member can let hand work to their agents.
#[derive(Debug, Serialize)]
struct WorkGrantee {
    /// A member ID, or `owner` for the hub owner.
    id: String,
    /// `None` for the hub owner.
    display_name: Option<String>,
    allowed: bool,
}

#[derive(Debug, Serialize)]
struct ProjectWorkGrants {
    project_slug: String,
    people: Vec<WorkGrantee>,
}

/// `GET /api/me/work-grants`: for each project the member can contribute to, who else works on it
/// and whether they may hand work to the member's agents there.
async fn list_work_grants(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    headers: HeaderMap,
) -> ApiResult<Json<Vec<ProjectWorkGrants>>> {
    let caller = extract_caller(caller_ext)?;
    let scope = require_signed_in(&state, &caller, &headers).await?;
    let memberships = state.store.list_project_memberships(None, None).await?;
    let members = state.store.list_members().await?;
    let grants = state
        .store
        .list_member_work_grants(&scope.member_id)
        .await?;

    let works = |role: MemberRole| role != MemberRole::Viewer;
    let projects = memberships
        .iter()
        .filter(|mine| mine.member_id == scope.member_id && works(mine.role))
        .map(|mine| {
            let grantee = |id: &str, display_name: Option<String>| WorkGrantee {
                allowed: grants
                    .iter()
                    .any(|g| g.project_slug == mine.project_slug && g.grantee_id == id),
                id: id.to_string(),
                display_name,
            };
            let others = memberships
                .iter()
                .filter(|other| {
                    other.project_slug == mine.project_slug
                        && other.member_id != scope.member_id
                        && works(other.role)
                })
                .filter_map(|other| {
                    members
                        .iter()
                        .find(|m| m.id == other.member_id && m.revoked_at.is_none())
                })
                .map(|member| grantee(&member.id, Some(member.display_name.clone())));
            ProjectWorkGrants {
                project_slug: mine.project_slug.clone(),
                people: std::iter::once(grantee(HUB_OWNER_GRANTEE, None))
                    .chain(others)
                    .collect(),
            }
        })
        .collect();
    Ok(Json(projects))
}

/// `PUT /api/me/work-grants/{slug}/{grantee}`
async fn set_work_grant(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    headers: HeaderMap,
    Path((slug, grantee)): Path<(String, String)>,
) -> ApiResult<Json<MemberWorkGrant>> {
    let caller = extract_caller(caller_ext)?;
    let scope = require_signed_in(&state, &caller, &headers).await?;
    Ok(Json(
        state
            .store
            .set_member_work_grant(&scope.member_id, grantee.trim(), slug.trim())
            .await?,
    ))
}

/// `DELETE /api/me/work-grants/{slug}/{grantee}` puts the person back to talk only.
async fn remove_work_grant(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    headers: HeaderMap,
    Path((slug, grantee)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    let scope = require_signed_in(&state, &caller, &headers).await?;
    let (slug, grantee) = (slug.trim(), grantee.trim());
    if !state
        .store
        .remove_member_work_grant(&scope.member_id, grantee, slug)
        .await?
    {
        return Err(ApiError::not_found(format!(
            "work grant for '{grantee}' in project '{slug}'"
        )));
    }
    Ok(Json(json!({ "removed": true })))
}
