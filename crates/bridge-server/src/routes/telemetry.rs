//! REST handler for event-backed live agent telemetry (`GET /api/telemetry/agents`).

use std::collections::BTreeMap;

use axum::Json;
use axum::extract::{Extension, Query, State};
use bridge_core::{
    ActiveWaiter, AgentPresence, DispatchRouteFilter, ItemFilter, ReadMessagesFilter, ResourceLock,
    ReviewRecord, SessionRoute, TypingIndicator, WorkItem, format_timestamp, now_utc,
};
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

/// Groups a flat slice of reviews by `item_id` and computes every item's [`ReviewSummary`] in memory
/// (eliminating N+1 per-item SQLite queries).
pub(crate) fn compute_review_summaries_map(
    items: &[WorkItem],
    all_reviews: &[ReviewRecord],
) -> BTreeMap<String, ReviewSummary> {
    let mut by_item: BTreeMap<&str, Vec<ReviewRecord>> = BTreeMap::new();
    for review in all_reviews {
        by_item
            .entry(review.item_id.as_str())
            .or_default()
            .push(review.clone());
    }
    let mut summaries = BTreeMap::new();
    for item in items {
        let item_reviews = by_item.get(item.id.as_str()).map_or(&[][..], Vec::as_slice);
        summaries.insert(item.id.clone(), compute_review_summary(item, item_reviews));
    }
    summaries
}

/// Already-loaded store snapshots shared between `/api/bootstrap` and telemetry derivation.
pub(crate) struct LoadedTelemetryContext<'a> {
    pub agents: &'a [AgentPresence],
    pub items: &'a [WorkItem],
    pub reviews: &'a [ReviewRecord],
    pub review_summaries: &'a BTreeMap<String, ReviewSummary>,
    pub locks: &'a [ResourceLock],
    pub typing: &'a [TypingIndicator],
    pub routes: &'a [SessionRoute],
    pub project_slug: Option<&'a str>,
    pub waiters: &'a [ActiveWaiter],
}

/// Computes [`AgentTelemetry`] reusing data already queried by the caller (e.g. `/api/bootstrap`),
/// loading only the remaining telemetry-specific global windows (recent messages & dispatch runs).
pub(crate) async fn compute_agent_telemetry_with_loaded(
    state: &AppState,
    ctx: &LoadedTelemetryContext<'_>,
) -> ApiResult<Vec<AgentTelemetry>> {
    let now = now_utc();
    let messages = state
        .store
        .read_messages(ReadMessagesFilter {
            limit: Some(TELEMETRY_MESSAGE_WINDOW),
            ..Default::default()
        })
        .await?;
    let runs = state
        .store
        .list_dispatch_runs(None, None, TELEMETRY_RUN_WINDOW)
        .await?;

    Ok(compute_agent_telemetry(&TelemetryInputs {
        now,
        agents: ctx.agents,
        messages: &messages,
        items: ctx.items,
        review_summaries: ctx.review_summaries,
        reviews: ctx.reviews,
        locks: ctx.locks,
        typing: ctx.typing,
        routes: ctx.routes,
        runs: &runs,
        project_slug: ctx.project_slug,
        waiters: ctx.waiters,
    }))
}

/// Loads all authoritative server signals in O(1) queries (single batch review query) and computes
/// [`AgentTelemetry`] across registered agents.
pub(crate) async fn load_agent_telemetry(
    state: &AppState,
    project_slug: Option<&str>,
) -> ApiResult<Vec<AgentTelemetry>> {
    let agents = state.store.list_agents().await?;
    let items = state.store.list_items(ItemFilter::default()).await?;
    let reviews = state.store.list_all_reviews().await?;
    let review_summaries = compute_review_summaries_map(&items, &reviews);
    let locks = state.store.list_locks(None).await?;
    let typing = state.store.list_typing(None, None).await?;
    let routes = state
        .store
        .list_session_routes(DispatchRouteFilter::default())
        .await?;
    let waiters = state.store.list_active_waiters(None).await?;

    compute_agent_telemetry_with_loaded(
        state,
        &LoadedTelemetryContext {
            agents: &agents,
            items: &items,
            reviews: &reviews,
            review_summaries: &review_summaries,
            locks: &locks,
            typing: &typing,
            routes: &routes,
            project_slug,
            waiters: &waiters,
        },
    )
    .await
}

/// `GET /api/telemetry/agents`
pub async fn get_agent_telemetry(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Query(query): Query<ProjectQuery>,
) -> ApiResult<Json<AgentTelemetryResponse>> {
    let _caller = extract_caller(caller_ext)?;
    let project_slug = clean_opt(query.project);
    let agents = load_agent_telemetry(&state, project_slug.as_deref()).await?;
    Ok(Json(AgentTelemetryResponse {
        computed_at: format_timestamp(now_utc()),
        project_slug,
        agents,
    }))
}
