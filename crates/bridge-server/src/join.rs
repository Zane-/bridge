//! Joining with an invite code. These two routes need no token: the code is the credential. It is
//! sent in the body, never the URL, so it stays out of request logs.

use axum::Json;
use axum::extract::State;
use axum::http::{StatusCode, header};
use axum::response::IntoResponse;
use bridge_core::{
    AgentRole, BridgeError, MemberRole, MessageSource, PostMessage, RedeemInvite, SYSTEM_AUTHOR_ID,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tracing::warn;

use crate::error::ApiResult;
use crate::state::AppState;

/// Body of `POST /api/invites/preview`.
#[derive(Deserialize)]
pub struct PreviewInviteRequest {
    code: String,
}

/// What an invite offers, shown before someone accepts it.
#[derive(Debug, Serialize)]
pub struct InvitePreview {
    project_slug: String,
    project_name: String,
    role: MemberRole,
    expires_at: String,
}

/// `POST /api/invites/preview`
///
/// # Errors
/// `404` for a code that is unknown, used, expired or revoked.
pub async fn preview_invite(
    State(state): State<AppState>,
    Json(body): Json<PreviewInviteRequest>,
) -> ApiResult<Json<InvitePreview>> {
    let invite = state
        .store
        .find_active_invite(body.code.trim())
        .await?
        .ok_or_else(|| {
            BridgeError::NotFound("invite (it may be used, expired or revoked)".to_string())
        })?;
    let project_name = state
        .store
        .get_project(&invite.project_slug)
        .await?
        .map_or_else(|| invite.project_slug.clone(), |project| project.name);
    Ok(Json(InvitePreview {
        project_slug: invite.project_slug,
        project_name,
        role: invite.role,
        expires_at: invite.expires_at,
    }))
}

/// `POST /api/invites/redeem` creates the member and returns their token, the only time it is
/// shown.
///
/// # Errors
/// `404` for an unusable code, `409` for a handle that is taken, `400` for a malformed one.
pub async fn redeem_invite(
    State(state): State<AppState>,
    Json(body): Json<RedeemInvite>,
) -> ApiResult<impl IntoResponse> {
    let joined = state.store.redeem_invite(body).await?;
    let handle = joined.token.record.agent_id;
    let project_slug = joined.membership.project_slug;
    let role = joined.membership.role;

    // Tells the project someone new can see it. The name is theirs to choose, so it is stripped
    // of anything that would mention an agent or form a link.
    let name: String = joined
        .member
        .display_name
        .chars()
        .filter(|c| !matches!(c, '@' | '`' | '[' | ']' | '<' | '>' | '*' | '_'))
        .collect();
    let name = match name.trim() {
        "" => handle.as_str(),
        kept => kept,
    };
    let announced = state
        .store
        .post_message(PostMessage {
            project_slug: project_slug.clone(),
            channel: "general".to_string(),
            author_id: SYSTEM_AUTHOR_ID.to_string(),
            author_display: Some("Bridge".to_string()),
            // The router starts turns only for hub messages with the `Agent` role.
            author_role: Some(AgentRole::ReadOnly),
            body: format!(
                "**{name}** joined as {} with the handle `{handle}`.",
                role.as_str()
            ),
            mentions: Vec::new(),
            source: MessageSource::System,
            external_ref: None,
        })
        .await;
    if let Err(err) = announced {
        // They have joined either way, and their token must still reach them.
        warn!(error = %err, project = %project_slug, "could not announce a new member");
    }

    Ok((
        StatusCode::CREATED,
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({
            "member": joined.member,
            "project_slug": project_slug,
            "role": role,
            "handle": handle,
            "token": joined.token.plaintext,
        })),
    ))
}
