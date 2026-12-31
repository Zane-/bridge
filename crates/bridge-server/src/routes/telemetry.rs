//! REST handler for event-backed live agent telemetry (`GET /api/telemetry/agents`).

use std::collections::{BTreeMap, BTreeSet};

use axum::Json;
use axum::extract::{Extension, Query, State};
use bridge_core::{
    ActiveWaiter, AgentPresence, DispatchRouteFilter, DispatchRunFilter, ItemFilter, MemberRole,
    ReadMessagesFilter, ResourceLock, ReviewRecord, SessionRoute, TypingIndicator, WorkItem,
    format_timestamp, now_utc,
};
use bridge_mcp::{McpCaller, reach};
use serde::Serialize;

use crate::error::ApiResult;
use crate::review_summary::{
    ReviewSummary, compute_review_summary_with_dependency_state, has_open_dependency_blocker,
};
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
    /// Optional project filter requested (when set, all telemetry signals are strictly project-scoped).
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
    let status_by_id: BTreeMap<&str, bridge_core::ItemStatus> =
        items.iter().map(|it| (it.id.as_str(), it.status)).collect();
    let mut summaries = BTreeMap::new();
    for item in items {
        let item_reviews = by_item.get(item.id.as_str()).map_or(&[][..], Vec::as_slice);
        let has_open_dep = has_open_dependency_blocker(item, &status_by_id);
        summaries.insert(
            item.id.clone(),
            compute_review_summary_with_dependency_state(item, item_reviews, has_open_dep),
        );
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
    /// Whose activity may be counted: the caller's.
    pub caller: &'a McpCaller,
}

/// Filters out member-owned agents whose owning member does not belong to `project_slug` so
/// collaborator agents from unrelated projects never bleed into another project's telemetry.
async fn filter_agents_for_project(
    state: &AppState,
    agents: &[AgentPresence],
    project_slug: Option<&str>,
) -> ApiResult<Vec<AgentPresence>> {
    let Some(slug) = project_slug else {
        return Ok(agents.to_vec());
    };
    let tokens = state.store.list_tokens().await?;
    let mut owner_by_agent: BTreeMap<String, String> = BTreeMap::new();
    for tok in tokens {
        if let Some(member_id) = tok.member_id {
            owner_by_agent
                .entry(tok.agent_id.to_ascii_lowercase())
                .or_insert(member_id);
        }
    }
    if owner_by_agent.is_empty() {
        return Ok(agents.to_vec());
    }
    let project_members: BTreeSet<String> = state
        .store
        .list_project_memberships(None, Some(slug))
        .await?
        .into_iter()
        .map(|m| m.member_id)
        .collect();
    Ok(agents
        .iter()
        .filter(|agent| {
            let key = agent.agent_id.to_ascii_lowercase();
            owner_by_agent
                .get(&key)
                .is_none_or(|member_id| project_members.contains(member_id))
        })
        .cloned()
        .collect())
}

/// Computes [`AgentTelemetry`] reusing data already queried by the caller (e.g. `/api/bootstrap`),
/// loading only the remaining telemetry-specific windows (recent messages & dispatch runs),
/// strictly scoped to `ctx.project_slug` when present.
pub(crate) async fn compute_agent_telemetry_with_loaded(
    state: &AppState,
    ctx: &LoadedTelemetryContext<'_>,
) -> ApiResult<Vec<AgentTelemetry>> {
    let now = now_utc();
    let messages = reach::read_messages(
        state.store.as_ref(),
        &ctx.caller.reach(MemberRole::Viewer),
        ReadMessagesFilter {
            project_slug: ctx.project_slug.map(ToString::to_string),
            limit: Some(TELEMETRY_MESSAGE_WINDOW),
            ..Default::default()
        },
    )
    .await?;
    let runs = reach::query_dispatch_runs(
        state.store.as_ref(),
        &ctx.caller.reach(MemberRole::Contributor),
        DispatchRunFilter {
            project_slug: ctx.project_slug.map(ToString::to_string),
            limit: Some(TELEMETRY_RUN_WINDOW),
            ..Default::default()
        },
    )
    .await?;
    let scoped_agents = filter_agents_for_project(state, ctx.agents, ctx.project_slug).await?;

    Ok(compute_agent_telemetry(&TelemetryInputs {
        now,
        agents: &scoped_agents,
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

/// The signals a telemetry snapshot is derived from, limited to what one caller may see.
pub(crate) struct TelemetrySignals {
    pub agents: Vec<AgentPresence>,
    pub items: Vec<WorkItem>,
    pub reviews: Vec<ReviewRecord>,
    pub review_summaries: BTreeMap<String, ReviewSummary>,
    pub locks: Vec<ResourceLock>,
    pub typing: Vec<TypingIndicator>,
    pub routes: Vec<SessionRoute>,
    pub waiters: Vec<ActiveWaiter>,
}

/// Loads all authoritative server signals in O(1) queries (single batch review query). The
/// dispatcher's sessions and waiters are the owner's, so a member gets none.
pub(crate) async fn load_signals(
    state: &AppState,
    caller: &McpCaller,
) -> ApiResult<TelemetrySignals> {
    let reach = caller.reach(MemberRole::Viewer);
    let agents = state.store.list_agents().await?;
    let items = reach::list_items(state.store.as_ref(), &reach, ItemFilter::default()).await?;
    let mut reviews = state.store.list_all_reviews().await?;
    if !reach.is_all() {
        let visible: BTreeSet<&str> = items.iter().map(|item| item.id.as_str()).collect();
        reviews.retain(|review| visible.contains(review.item_id.as_str()));
    }
    let review_summaries = compute_review_summaries_map(&items, &reviews);
    let mut locks = state.store.list_locks(None).await?;
    reach.retain(&mut locks, |lock| &lock.project_slug);
    let mut typing = state.store.list_typing(None, None).await?;
    reach.retain(&mut typing, |indicator| &indicator.project_slug);
    let (routes, waiters) = if reach.is_all() {
        (
            state
                .store
                .list_session_routes(DispatchRouteFilter::default())
                .await?,
            state.store.list_active_waiters(None).await?,
        )
    } else {
        (Vec::new(), Vec::new())
    };

    Ok(TelemetrySignals {
        agents,
        items,
        reviews,
        review_summaries,
        locks,
        typing,
        routes,
        waiters,
    })
}

/// Computes [`AgentTelemetry`] across registered agents from what `caller` may see.
pub(crate) async fn load_agent_telemetry(
    state: &AppState,
    caller: &McpCaller,
    project_slug: Option<&str>,
) -> ApiResult<Vec<AgentTelemetry>> {
    let signals = load_signals(state, caller).await?;
    compute_agent_telemetry_with_loaded(state, &signals.context(caller, project_slug)).await
}

impl TelemetrySignals {
    pub(crate) fn context<'a>(
        &'a self,
        caller: &'a McpCaller,
        project_slug: Option<&'a str>,
    ) -> LoadedTelemetryContext<'a> {
        LoadedTelemetryContext {
            agents: &self.agents,
            items: &self.items,
            reviews: &self.reviews,
            review_summaries: &self.review_summaries,
            locks: &self.locks,
            typing: &self.typing,
            routes: &self.routes,
            project_slug,
            waiters: &self.waiters,
            caller,
        }
    }
}

/// `GET /api/telemetry/agents`
pub async fn get_agent_telemetry(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Query(query): Query<ProjectQuery>,
) -> ApiResult<Json<AgentTelemetryResponse>> {
    let caller = extract_caller(caller_ext)?;
    let project_slug = clean_opt(query.project);
    let agents = load_agent_telemetry(&state, &caller, project_slug.as_deref()).await?;
    Ok(Json(AgentTelemetryResponse {
        computed_at: format_timestamp(now_utc()),
        project_slug,
        agents,
    }))
}
