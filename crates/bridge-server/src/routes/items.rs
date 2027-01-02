//! REST handlers for work items, atomic claim/release leases, and cross-model reviews.

use std::str::FromStr;

use axum::Json;
use axum::extract::{Extension, Path, Query, State};
use axum::http::StatusCode;
use bridge_core::{
    AcceptanceCriterion, BridgeError, ClaimItem, CreateItem, ItemChecks, ItemFilter, ItemKind,
    ItemStatus, MemberRole, Priority, ReleaseItem, ReviewFinding, ReviewQueueFilter, ReviewRecord,
    ReviewVerdict, SubmitReview, UpdateItem, WorkItem,
};
use bridge_mcp::{McpCaller, reach, read_item_checks};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::auth::require_write;
use crate::error::{ApiError, ApiResult};
use crate::review_summary::{ReviewSummary, compute_review_summary_with_dependency_state};
use crate::routes::{clean_opt, extract_caller, resolve_actor, resolve_self_actor};
use crate::state::AppState;

#[derive(Debug, Default, Deserialize)]
pub struct ListItemsQuery {
    #[serde(default, alias = "project_slug")]
    pub project: Option<String>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub priority: Option<String>,
    #[serde(default)]
    pub assignee_id: Option<String>,
    /// Milestone ID, or `none` for unscheduled items.
    #[serde(default)]
    pub milestone_id: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
}

/// `GET /api/items`
pub async fn list_items(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Query(query): Query<ListItemsQuery>,
) -> ApiResult<Json<Vec<WorkItem>>> {
    let caller = extract_caller(caller_ext)?;
    let kind = clean_opt(query.kind)
        .map(|s| ItemKind::from_str(&s))
        .transpose()?;
    let status = clean_opt(query.status)
        .map(|s| ItemStatus::from_str(&s))
        .transpose()?;
    let priority = clean_opt(query.priority)
        .map(|s| Priority::from_str(&s))
        .transpose()?;

    let filter = ItemFilter {
        project_slug: clean_opt(query.project),
        kind,
        status,
        priority,
        assignee_id: clean_opt(query.assignee_id),
        milestone_id: clean_opt(query.milestone_id),
        limit: query.limit,
    };
    let reach = caller.reach(MemberRole::Viewer);
    let items = reach::list_items(state.store.as_ref(), &reach, filter).await?;
    Ok(Json(items))
}

#[derive(Debug, Deserialize)]
pub struct CreateItemRequest {
    #[serde(alias = "project")]
    pub project_slug: String,
    #[serde(default)]
    pub external_id: Option<String>,
    pub title: String,
    pub kind: ItemKind,
    #[serde(default)]
    pub status: Option<ItemStatus>,
    #[serde(default)]
    pub priority: Priority,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub author_id: Option<String>,
    #[serde(default)]
    pub author_model: Option<String>,
    #[serde(default)]
    pub pr_number: Option<u64>,
    #[serde(default)]
    pub pr_url: Option<String>,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub head_sha: Option<String>,
    #[serde(default)]
    pub checks_status: Option<String>,
    #[serde(default)]
    pub parent_id: Option<String>,
    #[serde(default)]
    pub blocked_by: Vec<String>,
    #[serde(default)]
    pub acceptance_criteria: Vec<AcceptanceCriterion>,
    #[serde(default)]
    pub external_readonly: bool,
    #[serde(default)]
    pub needs_human: bool,
    #[serde(default)]
    pub milestone_id: Option<String>,
}

/// `POST /api/items`
pub async fn create_item(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Json(body): Json<CreateItemRequest>,
) -> ApiResult<(StatusCode, Json<WorkItem>)> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;
    let author_id = resolve_self_actor(body.author_id, &caller)?;

    let item = state
        .store
        .create_item(CreateItem {
            project_slug: body.project_slug,
            external_id: body.external_id,
            title: body.title,
            kind: body.kind,
            status: body.status,
            priority: body.priority,
            description: body.description,
            author_model: caller.effective_model(&author_id, body.author_model),
            author_id,
            pr_number: body.pr_number,
            pr_url: body.pr_url,
            branch: body.branch,
            head_sha: body.head_sha,
            checks_status: body.checks_status,
            is_draft: false,
            is_fork: false,
            parent_id: body.parent_id,
            blocked_by: body.blocked_by,
            acceptance_criteria: body.acceptance_criteria,
            external_readonly: body.external_readonly,
            needs_human: body.needs_human,
            milestone_id: body.milestone_id,
            from_github_sync: false,
            allow_checks_event: false,
        })
        .await?;
    Ok((StatusCode::CREATED, Json(item)))
}

/// `GET /api/items/{id}`
pub async fn get_item(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
) -> ApiResult<Json<WorkItem>> {
    let _caller = extract_caller(caller_ext)?;
    let item = state
        .store
        .get_item(id.trim())
        .await?
        .ok_or_else(|| ApiError::not_found(format!("work item '{id}'")))?;
    state.maybe_reconcile_pr_in_background(&item);
    Ok(Json(item))
}

/// `GET /api/items/{id}/checks`: the failed GitHub checks of the item's PR, read live.
pub async fn get_item_checks(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
) -> ApiResult<Json<ItemChecks>> {
    let _caller = extract_caller(caller_ext)?;
    let checks = read_item_checks(state.store.as_ref(), state.hooks.as_ref(), id.trim()).await?;
    Ok(Json(checks))
}

/// `PATCH /api/items/{id}`
pub async fn update_item(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
    Json(mut patch): Json<UpdateItem>,
) -> ApiResult<Json<WorkItem>> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;
    patch.actor = Some(caller.session());
    let updated = state.store.update_item(id.trim(), patch).await?;
    if updated.status == ItemStatus::Ready {
        state.work_queue_wake.notify_one();
    }
    Ok(Json(updated))
}

/// `DELETE /api/items/{id}` — permanently removes a work item (hub owner/admin only).
pub async fn delete_item(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    let caller = extract_caller(caller_ext)?;
    crate::auth::require_admin(&caller)?;
    state.store.delete_item(id.trim()).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Default, Deserialize)]
pub struct ClaimItemRequest {
    #[serde(default)]
    pub agent_id: Option<String>,
    #[serde(default)]
    pub lease_secs: Option<u64>,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub force: bool,
}

/// `POST /api/items/{id}/claim`
pub async fn claim_item(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
    payload: Option<Json<ClaimItemRequest>>,
) -> ApiResult<Json<WorkItem>> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;
    let req = payload.map_or_else(ClaimItemRequest::default, |Json(v)| v);
    let agent_id = resolve_actor(req.agent_id, &caller)?;

    let item = state
        .store
        .claim_item(ClaimItem {
            item_id: id.trim().to_string(),
            agent_id,
            lease_secs: req.lease_secs,
            note: req.note,
            force: req.force,
            claim_scope: None,
            claim_session: None,
            actor: Some(caller.session()),
            stale_claim_session: None,
        })
        .await?;
    Ok(Json(item))
}

#[derive(Debug, Default, Deserialize)]
pub struct ReleaseItemRequest {
    #[serde(default)]
    pub agent_id: Option<String>,
    #[serde(default)]
    pub next_status: Option<ItemStatus>,
    #[serde(default)]
    pub force: bool,
}

/// `POST /api/items/{id}/release`
pub async fn release_item(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
    payload: Option<Json<ReleaseItemRequest>>,
) -> ApiResult<Json<WorkItem>> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;
    let req = payload.map_or_else(ReleaseItemRequest::default, |Json(v)| v);
    let agent_id = resolve_actor(req.agent_id, &caller)?;

    let item = state
        .store
        .release_item(ReleaseItem {
            item_id: id.trim().to_string(),
            agent_id,
            next_status: req.next_status,
            force: req.force,
            actor: Some(caller.session()),
            claim_session: None,
            stale_claim_session: None,
        })
        .await?;
    if item.status == ItemStatus::Ready {
        state.work_queue_wake.notify_one();
    }
    Ok(Json(item))
}

/// `GET /api/items/{id}/reviews`
pub async fn list_reviews(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Vec<ReviewRecord>>> {
    let _caller = extract_caller(caller_ext)?;
    let item_id = id.trim();
    if state.store.get_item(item_id).await?.is_none() {
        return Err(ApiError::not_found(format!("work item '{item_id}'")));
    }
    let reviews = state.store.list_reviews(item_id).await?;
    Ok(Json(reviews))
}

#[derive(Debug, Deserialize)]
pub struct SubmitReviewRequest {
    #[serde(default)]
    pub item_id: Option<String>,
    #[serde(default)]
    pub reviewer_id: Option<String>,
    #[serde(default)]
    pub reviewer_model: Option<String>,
    pub head_sha: String,
    pub verdict: ReviewVerdict,
    pub summary: String,
    #[serde(default)]
    pub findings: Vec<ReviewFinding>,
    #[serde(default)]
    pub post_to_github: bool,
}

/// `POST /api/items/{id}/reviews`
pub async fn submit_review(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
    Json(body): Json<SubmitReviewRequest>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;

    let item_id = id.trim().to_string();
    if let Some(body_id) = clean_opt(body.item_id)
        && body_id != item_id
    {
        return Err(ApiError::bad_request(
            "body item_id does not match URL path item id",
        ));
    }

    let head_sha = clean_opt(Some(body.head_sha))
        .ok_or_else(|| ApiError::bad_request("head_sha must not be empty"))?;
    let reviewer_id = resolve_self_actor(body.reviewer_id, &caller)?;
    let item = state
        .store
        .get_item(&item_id)
        .await?
        .ok_or_else(|| ApiError::not_found(format!("work item '{item_id}'")))?;

    // Recorded first, so the approval is never countable without it.
    state
        .store
        .note_delegated_review(&item.id, &head_sha, &reviewer_id, caller.session())
        .await?;
    let mut review = state
        .store
        .submit_review(SubmitReview {
            item_id: item_id.clone(),
            reviewer_model: caller.effective_model(&reviewer_id, body.reviewer_model),
            reviewer_id,
            head_sha,
            verdict: body.verdict,
            summary: body.summary,
            findings: body.findings,
            github_comment_url: None,
            from_github_sync: false,
        })
        .await?;

    let mut posted_to_github = false;
    if body.post_to_github {
        match state.hooks.post_github_review(&item, &review).await {
            Ok(Some(url)) => {
                review.github_comment_url = Some(url);
                posted_to_github = true;
            }
            Ok(None) => {}
            Err(err) => {
                return Err(ApiError(BridgeError::Connector(format!(
                    "review '{}' recorded in Bridge, but GitHub comment failed: {err}",
                    review.id
                ))));
            }
        }
    }

    let updated_item = state.store.get_item(&item_id).await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "review": review,
            "item": updated_item,
            "posted_to_github": posted_to_github,
            "github_comment_url": review.github_comment_url,
        })),
    ))
}

#[derive(Debug, Default, Deserialize)]
pub struct ReviewQueueQuery {
    #[serde(default, alias = "project_slug")]
    pub project: Option<String>,
    #[serde(default)]
    pub reviewer_id: Option<String>,
    #[serde(default)]
    pub reviewer_model: Option<String>,
    #[serde(default)]
    pub prefer_cross_model: Option<bool>,
    #[serde(default)]
    pub limit: Option<usize>,
}

/// Work item enriched with server-computed exact-`head_sha` review outcome and marks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReviewQueueEntry {
    /// Underlying work item fields serialized at the top level.
    #[serde(flatten)]
    pub item: WorkItem,
    /// Server-computed `review_status`, `review_bucket`, and `review_marks`.
    #[serde(flatten)]
    pub summary: ReviewSummary,
}

/// `GET /api/review-queue`
pub async fn get_review_queue(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Query(query): Query<ReviewQueueQuery>,
) -> ApiResult<Json<Vec<ReviewQueueEntry>>> {
    let caller = extract_caller(caller_ext)?;
    let reviewer_model = clean_opt(query.reviewer_model);
    let prefer_cross_model = query
        .prefer_cross_model
        .unwrap_or_else(|| reviewer_model.is_some());

    let filter = ReviewQueueFilter {
        project_slug: clean_opt(query.project),
        reviewer_id: clean_opt(query.reviewer_id),
        reviewer_model,
        prefer_cross_model,
        limit: query.limit,
    };
    let reach = caller.reach(MemberRole::Viewer);
    let items = reach::review_queue(state.store.as_ref(), &reach, filter).await?;

    let mut entries = Vec::with_capacity(items.len());
    for item in items {
        let reviews = state.store.list_reviews(&item.id).await?;
        let mut has_open_dep = false;
        if item.status == ItemStatus::Blocked && !item.blocked_by.is_empty() {
            for bid in &item.blocked_by {
                if let Some(blocker) = state.store.get_item(bid).await?
                    && !matches!(blocker.status, ItemStatus::Merged | ItemStatus::Closed)
                {
                    has_open_dep = true;
                    break;
                }
            }
        }
        let summary = compute_review_summary_with_dependency_state(&item, &reviews, has_open_dep);
        entries.push(ReviewQueueEntry { item, summary });
    }

    entries.sort_by(|a, b| {
        a.summary
            .review_bucket
            .cmp(&b.summary.review_bucket)
            .then_with(|| a.item.priority.cmp(&b.item.priority))
            .then_with(|| b.item.updated_at.cmp(&a.item.updated_at))
            .then_with(|| a.item.id.cmp(&b.item.id))
    });

    Ok(Json(entries))
}
