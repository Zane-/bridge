//! Tool handlers for cross-model reviews, resource locks, and GitHub synchronization.

use bridge_core::{
    AcquireLock, BridgeError, BridgeResult, MemberRole, ReleaseLock, ReviewFinding,
    ReviewQueueFilter, ReviewVerdict, SubmitReview,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::reach;
use crate::state::{McpCaller, McpState};
use crate::tools::{parse_args, require_non_empty, resolve_actor, resolve_self_actor};

const fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize)]
struct ReviewSubmitArgs {
    item_id: String,
    #[serde(default)]
    reviewer_id: Option<String>,
    #[serde(default)]
    reviewer_model: Option<String>,
    head_sha: String,
    verdict: ReviewVerdict,
    summary: String,
    #[serde(default)]
    findings: Vec<ReviewFinding>,
    #[serde(default)]
    post_to_github: bool,
}

pub(crate) async fn handle_review_submit(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: ReviewSubmitArgs = parse_args(raw)?;
    let item_id = require_non_empty("item_id", &args.item_id)?;
    let head_sha = require_non_empty("head_sha", &args.head_sha)?;
    let summary = require_non_empty("summary", &args.summary)?;
    let reviewer_id = resolve_self_actor(args.reviewer_id, caller, "reviewer_id")?;
    let reviewer_model = caller.effective_model(&reviewer_id, args.reviewer_model);

    let item = state
        .store
        .get_item(&item_id)
        .await?
        .ok_or_else(|| BridgeError::NotFound(format!("work item '{item_id}'")))?;

    // Recorded first, so the approval is never countable without it.
    state
        .store
        .note_delegated_review(&item.id, &head_sha, &reviewer_id, caller.session())
        .await?;
    let mut review = state
        .store
        .submit_review(SubmitReview {
            item_id,
            reviewer_id,
            reviewer_model,
            head_sha,
            verdict: args.verdict,
            summary,
            findings: args.findings,
            github_comment_url: None,
            from_github_sync: false,
        })
        .await?;

    let mut posted_to_github = false;
    if args.post_to_github {
        match state.hooks.post_github_review(&item, &review).await {
            Ok(Some(url)) => {
                review.github_comment_url = Some(url);
                posted_to_github = true;
            }
            Ok(None) => {}
            Err(err) => {
                return Err(BridgeError::Connector(format!(
                    "review '{}' recorded in Bridge, but GitHub comment failed: {err}",
                    review.id
                )));
            }
        }
    }

    Ok(json!({
        "review": review,
        "posted_to_github": posted_to_github,
        "github_comment_url": review.github_comment_url,
    }))
}

#[derive(Debug, Deserialize)]
struct ReviewQueueArgs {
    #[serde(default, alias = "project")]
    project_slug: Option<String>,
    #[serde(default)]
    reviewer_id: Option<String>,
    #[serde(default)]
    reviewer_model: Option<String>,
    #[serde(default = "default_true")]
    prefer_cross_model: bool,
    #[serde(default)]
    limit: Option<usize>,
}

pub(crate) async fn handle_review_queue(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: ReviewQueueArgs = parse_args(raw)?;
    let filter = ReviewQueueFilter {
        project_slug: args.project_slug,
        reviewer_id: args.reviewer_id,
        reviewer_model: args.reviewer_model,
        prefer_cross_model: args.prefer_cross_model,
        limit: args.limit,
    };
    let reach = caller.reach(MemberRole::Viewer);
    let items = reach::review_queue(state.store.as_ref(), &reach, filter).await?;

    Ok(json!({
        "count": items.len(),
        "items": items,
    }))
}

#[derive(Debug, Deserialize)]
struct LockAcquireArgs {
    #[serde(alias = "project")]
    project_slug: String,
    resource: String,
    #[serde(default, alias = "agent_id")]
    holder_id: Option<String>,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    ttl_secs: Option<u64>,
    #[serde(default)]
    force: bool,
}

pub(crate) async fn handle_lock_acquire(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: LockAcquireArgs = parse_args(raw)?;
    let project_slug = require_non_empty("project_slug", &args.project_slug)?;
    let resource = require_non_empty("resource", &args.resource)?;
    let holder_id = resolve_actor(args.holder_id, caller, "holder_id")?;

    let lock = state
        .store
        .acquire_lock(AcquireLock {
            project_slug,
            resource,
            holder_id,
            reason: args.reason,
            ttl_secs: args.ttl_secs,
            force: args.force,
        })
        .await?;

    serde_json::to_value(lock).map_err(|err| BridgeError::Storage(err.to_string()))
}

#[derive(Debug, Deserialize)]
struct LockReleaseArgs {
    #[serde(alias = "project")]
    project_slug: String,
    resource: String,
    #[serde(default, alias = "agent_id")]
    holder_id: Option<String>,
    #[serde(default)]
    force: bool,
}

pub(crate) async fn handle_lock_release(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: LockReleaseArgs = parse_args(raw)?;
    let project_slug = require_non_empty("project_slug", &args.project_slug)?;
    let resource = require_non_empty("resource", &args.resource)?;
    let holder_id = resolve_actor(args.holder_id, caller, "holder_id")?;

    let released = state
        .store
        .release_lock(ReleaseLock {
            project_slug: project_slug.clone(),
            resource: resource.clone(),
            holder_id,
            force: args.force,
        })
        .await?;

    Ok(json!({
        "released": released,
        "project_slug": project_slug,
        "resource": resource,
    }))
}

#[derive(Debug, Deserialize)]
struct GitHubSyncArgs {
    #[serde(alias = "project")]
    project_slug: String,
    #[serde(default)]
    pr_numbers: Option<Vec<u64>>,
}

pub(crate) async fn handle_github_sync(state: &McpState, raw: Value) -> BridgeResult<Value> {
    let args: GitHubSyncArgs = parse_args(raw)?;
    let project_slug = require_non_empty("project_slug", &args.project_slug)?;
    state
        .hooks
        .sync_github(&project_slug, args.pr_numbers)
        .await
}
