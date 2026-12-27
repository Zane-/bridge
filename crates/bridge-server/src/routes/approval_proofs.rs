//! REST handlers for the optional passkey proof on approval cards.

use axum::Json;
use axum::extract::{Extension, Path, State};
use bridge_core::{
    ApprovalProofChallenge, ApprovalProofInfo, ApprovalProofKeyConfig, StartApprovalProof,
    describe_proof_key, proof_key_toml,
};
use bridge_mcp::McpCaller;
use serde::{Deserialize, Serialize};

use crate::auth::require_admin;
use crate::error::ApiResult;
use crate::routes::extract_caller;
use crate::state::AppState;

/// `GET /api/approval-proof`: the policy from the startup config.
pub async fn get_proof_info(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
) -> ApiResult<Json<ApprovalProofInfo>> {
    let _caller = extract_caller(caller_ext)?;
    Ok(Json(state.store.approval_proof_info()))
}

#[derive(Debug, Deserialize)]
pub struct StartProofBody {
    pub decision: String,
    #[serde(default)]
    pub note: Option<String>,
}

/// `POST /api/approvals/{id}/proof/start` (signed-in `Admin` only): a single-use challenge.
pub async fn start_proof(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
    Json(body): Json<StartProofBody>,
) -> ApiResult<Json<ApprovalProofChallenge>> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    let challenge = state
        .store
        .start_approval_proof(StartApprovalProof {
            approval_id: id,
            decision: body.decision,
            note: body.note,
        })
        .await?;
    Ok(Json(challenge))
}

#[derive(Debug, Deserialize)]
pub struct DescribeKeyBody {
    pub label: String,
    pub credential_id: String,
    pub public_key: String,
    pub rp_id: String,
    pub origin: String,
}

#[derive(Debug, Serialize)]
pub struct DescribeKeyResponse {
    pub key: ApprovalProofKeyConfig,
    pub config_toml: String,
}

/// `POST /api/approval-proof/describe-key` (signed-in `Admin` only).
///
/// Checks a new passkey and returns the text for the config file. It stores and activates nothing:
/// the key counts only after a person has added it to the file on the hub's computer and restarted
/// the hub.
pub async fn describe_key(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Json(body): Json<DescribeKeyBody>,
) -> ApiResult<Json<DescribeKeyResponse>> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    let key = describe_proof_key(&body.label, &body.credential_id, &body.public_key)?;
    let already_on = state.store.approval_proof_info().enabled;
    let site = (!already_on).then_some((body.rp_id.as_str(), body.origin.as_str()));
    let config_toml = proof_key_toml(&key, site)?;
    Ok(Json(DescribeKeyResponse { key, config_toml }))
}
