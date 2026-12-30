//! REST handlers for the tasks proposed in a call (`docs/voice-protocol.md`).
//!
//! People and the agents in a call propose. Only a person decides, and only an agent's own runner
//! posts that agent's new version.

use axum::Json;
use axum::Router;
use axum::extract::{Extension, Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, patch, post};
use bridge_core::{
    BridgeError, CallProposal, DISPATCHED_SESSION_HEADER, NewProposal, ParticipantKind,
    ProposalChange, ProposalKind, request_by_person,
};
use bridge_mcp::McpCaller;
use serde::Deserialize;

use crate::auth::require_write;
use crate::error::{ApiError, ApiResult};
use crate::routes::calls::{find, person, voice};
use crate::routes::extract_caller;
use crate::state::AppState;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/calls/{id}/proposals", get(list).post(add))
        .route("/api/calls/{id}/proposals/{proposal_id}", patch(edit))
        .route(
            "/api/calls/{id}/proposals/{proposal_id}/feedback",
            post(feedback),
        )
        .route(
            "/api/calls/{id}/proposals/{proposal_id}/revise",
            post(revise),
        )
        .route(
            "/api/calls/{id}/proposals/{proposal_id}/approve",
            post(approve),
        )
        .route("/api/calls/{id}/proposals/{proposal_id}/deny", post(deny))
}

/// An agent's runner, using that agent's own token. A call session only reads, so what its agent
/// proposes reaches the hub this way, as data. Dispatched sessions and members are refused, as for
/// `POST /api/calls/{id}/session`.
fn runner(caller_ext: Option<Extension<McpCaller>>, headers: &HeaderMap) -> ApiResult<McpCaller> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;
    if headers.contains_key(DISPATCHED_SESSION_HEADER) || caller.member.is_some() {
        return Err(ApiError(BridgeError::Forbidden));
    }
    Ok(caller)
}

/// `GET /api/calls/{id}/proposals`
async fn list(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Vec<CallProposal>>> {
    let _caller = extract_caller(caller_ext)?;
    voice(&state)?;
    Ok(Json(state.store.list_call_proposals(&id).await?))
}

#[derive(Debug, Deserialize)]
struct AddRequest {
    kind: ProposalKind,
    title: String,
    #[serde(default)]
    description: String,
}

/// `POST /api/calls/{id}/proposals`: from a person in the call, or an agent in it.
async fn add(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<AddRequest>,
) -> ApiResult<(StatusCode, Json<CallProposal>)> {
    voice(&state)?;
    let (caller, kind) = if request_by_person() {
        (person(caller_ext)?, ParticipantKind::Human)
    } else {
        let caller = runner(caller_ext, &headers)?;
        if !find(&state, &id)
            .await?
            .has_present(&caller.agent_id, ParticipantKind::Agent)
        {
            return Err(ApiError(BridgeError::Forbidden));
        }
        (caller, ParticipantKind::Agent)
    };
    let proposal = state
        .store
        .add_call_proposal(
            &id,
            NewProposal {
                kind: body.kind,
                title: body.title,
                description: body.description,
                proposed_by: caller.agent_id,
                proposed_by_kind: kind,
            },
        )
        .await?;
    Ok((StatusCode::CREATED, Json(proposal)))
}

#[derive(Debug, Deserialize)]
struct ContentRequest {
    version: i64,
    kind: Option<ProposalKind>,
    title: Option<String>,
    description: Option<String>,
}

#[derive(Debug, Deserialize)]
struct FeedbackRequest {
    version: i64,
    feedback: String,
}

#[derive(Debug, Deserialize)]
struct DecisionRequest {
    version: i64,
}

async fn change(
    state: &AppState,
    (id, proposal_id): (String, String),
    version: i64,
    caller: McpCaller,
    change: ProposalChange,
) -> ApiResult<Json<CallProposal>> {
    Ok(Json(
        state
            .store
            .change_call_proposal(&id, &proposal_id, version, &caller.agent_id, change)
            .await?,
    ))
}

/// `PATCH /api/calls/{id}/proposals/{proposal_id}`: a person rewrites it.
async fn edit(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(path): Path<(String, String)>,
    Json(body): Json<ContentRequest>,
) -> ApiResult<Json<CallProposal>> {
    voice(&state)?;
    let caller = person(caller_ext)?;
    let edit = ProposalChange::Edit {
        kind: body.kind,
        title: body.title,
        description: body.description,
    };
    change(&state, path, body.version, caller, edit).await
}

/// `POST …/feedback`: a person asks the agent that proposed it for changes.
async fn feedback(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(path): Path<(String, String)>,
    Json(body): Json<FeedbackRequest>,
) -> ApiResult<Json<CallProposal>> {
    voice(&state)?;
    let caller = person(caller_ext)?;
    let ask = ProposalChange::Feedback {
        feedback: body.feedback,
    };
    change(&state, path, body.version, caller, ask).await
}

/// `POST …/revise`: the proposing agent's runner posts its new version.
async fn revise(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    headers: HeaderMap,
    Path(path): Path<(String, String)>,
    Json(body): Json<ContentRequest>,
) -> ApiResult<Json<CallProposal>> {
    voice(&state)?;
    let caller = runner(caller_ext, &headers)?;
    let revision = ProposalChange::Revise {
        agent_id: caller.agent_id.clone(),
        kind: body.kind,
        title: body.title,
        description: body.description,
    };
    change(&state, path, body.version, caller, revision).await
}

/// `POST …/approve`: a person's decision, which files a backlog item.
async fn approve(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(path): Path<(String, String)>,
    Json(body): Json<DecisionRequest>,
) -> ApiResult<Json<CallProposal>> {
    voice(&state)?;
    let caller = person(caller_ext)?;
    change(&state, path, body.version, caller, ProposalChange::Approve).await
}

/// `POST …/deny`: a person's decision.
async fn deny(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(path): Path<(String, String)>,
    Json(body): Json<DecisionRequest>,
) -> ApiResult<Json<CallProposal>> {
    voice(&state)?;
    let caller = person(caller_ext)?;
    change(&state, path, body.version, caller, ProposalChange::Deny).await
}
