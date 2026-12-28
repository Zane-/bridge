//! REST handlers for the work queue. Only the hub owner starts or stops a shift.

use axum::Json;
use axum::extract::{Extension, State};
use bridge_core::{BridgeError, WorkQueueHandout, WorkQueueShift, format_timestamp};
use bridge_mcp::McpCaller;
use jiff::{Timestamp, ToSpan};
use serde::{Deserialize, Serialize};

use crate::auth::require_admin;
use crate::error::ApiResult;
use crate::routes::extract_caller;
use crate::state::AppState;
use crate::work_queue::blocked_reason;

/// A shift longer than this is more likely a mistyped date than a plan.
const MAX_SHIFT_HOURS: i64 = 168;

#[derive(Debug, Serialize)]
pub struct WorkQueueStatus {
    /// The running shift, or `None` once it has reached its stop time.
    pub shift: Option<WorkQueueShift>,
    /// Why nothing can be handed out on this hub.
    pub blocked: Option<&'static str>,
    /// This shift's handouts and any earlier ones still open.
    pub handouts: Vec<WorkQueueHandout>,
}

#[derive(Debug, Deserialize)]
pub struct StartShiftRequest {
    /// RFC 3339 timestamp.
    pub stop_at: String,
}

async fn status(state: &AppState) -> ApiResult<WorkQueueStatus> {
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
    Ok(WorkQueueStatus {
        blocked: blocked_reason(state.store.as_ref(), config.as_ref()).await?,
        handouts: state
            .store
            .list_work_queue_handouts(shift.as_ref().map(|s| s.id.as_str()))
            .await?,
        shift,
    })
}

/// `GET /api/dispatch/queue` (admin only)
pub async fn get_queue(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
) -> ApiResult<Json<WorkQueueStatus>> {
    require_admin(&extract_caller(caller_ext)?)?;
    Ok(Json(status(&state).await?))
}

/// `PUT /api/dispatch/queue` (admin only): starts a shift or moves its stop time.
pub async fn start_shift(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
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
    Ok(Json(status(&state).await?))
}

/// `DELETE /api/dispatch/queue` (admin only): ends the shift. Turns already handed out finish.
pub async fn stop_shift(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
) -> ApiResult<Json<WorkQueueStatus>> {
    require_admin(&extract_caller(caller_ext)?)?;
    state.store.stop_work_queue_shift().await?;
    Ok(Json(status(&state).await?))
}
