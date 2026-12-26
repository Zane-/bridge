//! REST handler for event-backed live agent telemetry (`GET /api/telemetry/agents`).

use std::collections::BTreeMap;

use axum::Json;
use axum::extract::{Extension, Query, State};
use bridge_core::{DispatchRouteFilter, ItemFilter, ReadMessagesFilter, format_timestamp, now_utc};
use bridge_mcp::McpCaller;
use serde::Serialize;

use crate::error::ApiResult;
use crate::review_summary::{ReviewSummary, compute_review_summary};
use crate::routes::workspace::ProjectQuery;
use crate::routes::{clean_opt, extract_caller};
use crate::state::AppState;
use crate::telemetry::{AgentTelemetry, TelemetryInputs, compute_agent_telemetry};

const TELEMETRY_MESSAGE_WINDOW: usize = 200;
const TELEMETRY_RUN_WINDOW: usize = 100;

/// Response payload for `GET /api/telemetry/agents`.
#[derive(Debug, Serialize)]
pub struct AgentTelemetryResponse {
    /// RFC 3339 server timestamp when states and ages were computed.
    pub computed_at: String,
    /// Optional project filter requested (telemetry evaluates global activity so cross-project work stays visible).
    pub project_slug: Option<String>,
    /// Event-backed telemetry records ordered by operational urgency.
    pub agents: Vec<AgentTelemetry>,
}

/// Loads all authoritative server signals and computes [`AgentTelemetry`] across registered agents.
pub(crate) async fn load_agent_telemetry(state: &AppState) -> ApiResult<Vec<AgentTelemetry>> {
    let now = now_utc();
    let agents = state.store.list_agents().await?;
    let items = state.store.list_items(ItemFilter::default()).await?;

    let mut reviews = Vec::new();
    let mut review_summaries: BTreeMap<String, ReviewSummary> = BTreeMap::new();
    for item in &items {
        let item_reviews = state.store.list_reviews(&item.id).await?;
        review_summaries.insert(item.id.clone(), compute_review_summary(item, &item_reviews));
        reviews.extend(item_reviews);
    }

    let messages = state
        .store
        .read_messages(ReadMessagesFilter {
            limit: Some(TELEMETRY_MESSAGE_WINDOW),
            ..Default::default()
        })
        .await?;
    let locks = state.store.list_locks(None).await?;
    let typing = state.store.list_typing(None, None).await?;
    let routes = state
        .store
        .list_session_routes(DispatchRouteFilter::default())
        .await?;
    let runs = state
        .store
        .list_dispatch_runs(None, None, TELEMETRY_RUN_WINDOW)
        .await?;
    let waiters = state.store.list_active_waiters(None).await?;

    Ok(compute_agent_telemetry(&TelemetryInputs {
        now,
        agents: &agents,
        messages: &messages,
        items: &items,
        review_summaries: &review_summaries,
        reviews: &reviews,
        locks: &locks,
        typing: &typing,
        routes: &routes,
        runs: &runs,
        waiters: &waiters,
    }))
}

/// `GET /api/telemetry/agents`
pub async fn get_agent_telemetry(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Query(query): Query<ProjectQuery>,
) -> ApiResult<Json<AgentTelemetryResponse>> {
    let _caller = extract_caller(caller_ext)?;
    let agents = load_agent_telemetry(&state).await?;
    Ok(Json(AgentTelemetryResponse {
        computed_at: format_timestamp(now_utc()),
        project_slug: clean_opt(query.project),
        agents,
    }))
}
