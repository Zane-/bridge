//! REST handler that marks review findings open, fixed or dismissed.

use axum::Json;
use axum::extract::{Extension, Path, State};
use bridge_core::{FindingState, ReviewRecord, UpdateFinding};
use bridge_mcp::McpCaller;
use serde::Deserialize;

use crate::auth::require_write;
use crate::error::ApiResult;
use crate::routes::{extract_caller, resolve_self_actor};
use crate::state::AppState;

#[derive(Debug, Deserialize)]
pub struct UpdateFindingRequest {
    pub state: FindingState,
    #[serde(default)]
    pub note: Option<String>,
}

/// `PATCH /api/items/{id}/reviews/{review_id}/findings/{index}`
pub async fn update_finding(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path((item_id, review_id, index)): Path<(String, String, usize)>,
    Json(body): Json<UpdateFindingRequest>,
) -> ApiResult<Json<ReviewRecord>> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;
    let updated_by = resolve_self_actor(None, &caller)?;
    let review = state
        .store
        .update_finding(UpdateFinding {
            item_id,
            review_id,
            index,
            state: body.state,
            note: body.note,
            updated_by,
        })
        .await?;
    Ok(Json(review))
}
