//! REST handler for `GET /api/stalled` — stalled open work items scoped to the caller's reach.

use axum::Json;
use axum::Router;
use axum::extract::{Extension, Query, State};
use axum::routing::get;
use bridge_core::{MemberRole, StalledItem};
use bridge_mcp::McpCaller;
use jiff::Timestamp;
use serde::Deserialize;

use crate::error::ApiResult;
use crate::routes::{clean_opt, extract_caller};
use crate::stall_watchdog::{detect_stalled_items, sort_stalled_items};
use crate::state::AppState;

pub fn routes() -> Router<AppState> {
    Router::new().route("/api/stalled", get(list_stalled))
}

#[derive(Debug, Default, Deserialize)]
pub struct ListStalledQuery {
    #[serde(default, alias = "project_slug")]
    pub project: Option<String>,
    #[serde(default)]
    pub milestone_id: Option<String>,
}

/// `GET /api/stalled`
async fn list_stalled(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Query(query): Query<ListStalledQuery>,
) -> ApiResult<Json<Vec<StalledItem>>> {
    let caller = extract_caller(caller_ext)?;
    let reach = caller.reach(MemberRole::Viewer);
    let project = clean_opt(query.project);
    let milestone_id = clean_opt(query.milestone_id);
    let now = Timestamp::now();

    let store = state.store.as_ref();
    let mut stalled = reach
        .gather(project, |slug| async move {
            detect_stalled_items(store, slug.as_deref(), now).await
        })
        .await?;
    reach.retain(&mut stalled, |item| &item.project_slug);

    if let Some(ref mid) = milestone_id {
        if mid.eq_ignore_ascii_case("none") {
            stalled.retain(|item| item.milestone_id.is_none());
        } else {
            stalled.retain(|item| item.milestone_id.as_deref() == Some(mid.as_str()));
        }
    }

    sort_stalled_items(&mut stalled);
    Ok(Json(stalled))
}
