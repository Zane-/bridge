//! REST handlers for screenshots shared in a call and the summary written after it
//! (`docs/voice-protocol.md`).

use std::time::{Duration, Instant};

use axum::Json;
use axum::Router;
use axum::extract::{Extension, Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use bridge_core::{Call, CallLine, NewCallSummary, SUMMARY_CLAIM_SECS, SummaryProposal, UsdCost};
use bridge_mcp::McpCaller;
use serde::{Deserialize, Serialize};

use crate::error::{ApiError, ApiResult};
use crate::routes::calls::{person, runner, voice};
use crate::state::AppState;
use crate::voice::sessions::CallGrant;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/calls/{id}/screenshots", post(share_screenshot))
        .route("/api/calls/{id}/summary/claim", post(claim_summary))
        .route("/api/calls/{id}/summary", post(save_summary))
}

#[derive(Debug, Deserialize)]
struct ScreenshotRequest {
    attachment_id: String,
    #[serde(default)]
    caption: String,
}

/// `POST /api/calls/{id}/screenshots`: a person in the call shares an uploaded image.
async fn share_screenshot(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
    Json(body): Json<ScreenshotRequest>,
) -> ApiResult<(StatusCode, Json<CallLine>)> {
    voice(&state)?;
    let caller = person(caller_ext)?;
    let line = state
        .store
        .share_call_screenshot(&id, &caller.agent_id, &body.attachment_id, &body.caption)
        .await?;
    Ok((StatusCode::CREATED, Json(line)))
}

#[derive(Debug, Serialize)]
struct SummaryJob {
    call: Call,
    /// Credential of the read-only session that writes it.
    token: String,
}

/// `POST /api/calls/{id}/summary/claim`: the runner of an agent that was in an ended call takes the
/// job of summarizing it, with a read-only credential that lasts as long as the job does.
async fn claim_summary(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Json<SummaryJob>> {
    let voice = voice(&state)?;
    let caller = runner(caller_ext, &headers)?;
    let call = state
        .store
        .claim_call_summary(&id, &caller.agent_id)
        .await?;
    let lasts = Duration::from_secs(SUMMARY_CLAIM_SECS.unsigned_abs());
    let token = voice.sessions.mint(CallGrant {
        call_id: call.id.clone(),
        project_slug: call.project_slug.clone(),
        agent_id: caller.agent_id,
        wrap_up_until: Instant::now().checked_add(lasts),
    });
    Ok(Json(SummaryJob { call, token }))
}

#[derive(Debug, Deserialize)]
struct SummaryRequest {
    text: String,
    #[serde(default)]
    proposals: Vec<SummaryProposal>,
    session_id: String,
    session_cost_usd: Option<f64>,
}

/// `POST /api/calls/{id}/summary`: the claiming agent's runner hands in the summary and what was
/// missed. Nothing is filed: what was missed waits for a person, like any proposal.
async fn save_summary(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<SummaryRequest>,
) -> ApiResult<Json<Call>> {
    let voice = voice(&state)?;
    let caller = runner(caller_ext, &headers)?;
    let session_cost_usd = match body.session_cost_usd {
        None => None,
        Some(usd) if usd.is_finite() && (0.0..=1.0e9).contains(&usd) => {
            Some(UsdCost::from_usd(usd))
        }
        Some(_) => {
            return Err(ApiError::bad_request(
                "session_cost_usd must be a finite non-negative number",
            ));
        }
    };
    let call = state
        .store
        .save_call_summary(
            &id,
            &caller.agent_id,
            NewCallSummary {
                text: body.text,
                proposals: body.proposals,
                session_id: body.session_id,
                session_cost_usd,
            },
        )
        .await?;
    voice.sessions.revoke(&call.id, &caller.agent_id);
    Ok(Json(call))
}
