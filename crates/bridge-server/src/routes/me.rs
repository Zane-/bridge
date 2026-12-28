//! The signed-in caller's own account. A member uses it to connect their own agents.

use axum::Json;
use axum::Router;
use axum::extract::{Extension, Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::{delete, get, post};
use bridge_core::{AgentRole, BridgeError, CreateToken, MAX_MEMBER_HANDLE_LEN, TokenRecord};
use bridge_mcp::{McpCaller, MemberScope};
use serde::Deserialize;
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
