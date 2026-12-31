//! Closing, readying, drafting and hand-merging pull requests from the hub.
//!
//! Two callers share this module:
//! - **A signed-in person** on the PR page (REST). Their click is the human decision, so
//!   [`execute_person_merge`] needs no approval card. The route in front of it must refuse anything
//!   but a person; nothing here can tell a person from their agent.
//! - **An agent** through `bridge_pr_update`, which closes, readies or drafts but never merges
//!   (`bridge_pr_merge` keeps its own policy). A non-admin may only touch a PR from its own
//!   `bridge/<agent_id>/` branch.

use bridge_core::{BridgeError, BridgeResult, MessageSource, PrMergeMethod, PrStateAction};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::hooks::PullRequestState;
use crate::state::{McpCaller, McpState};
use crate::tools::git_ops::validate_agent_owned_bridge_branch;
use crate::tools::merge::{post_audit, sync_after_merge, validate_merge_target};
use crate::tools::{parse_args, require_non_empty};

/// Channel that receives merge audits.
const MERGE_AUDIT_CHANNEL: &str = "merges";

fn past_tense(action: PrStateAction) -> &'static str {
    match action {
        PrStateAction::Close => "Closed",
        PrStateAction::Ready => "Ready for Review",
        PrStateAction::Draft => "Back to Draft",
    }
}

async fn read_open_pr(
    state: &McpState,
    project: &str,
    pr_number: u64,
) -> BridgeResult<PullRequestState> {
    let live = state.hooks.github_pr_state(project, pr_number).await?;
    require_open(state, project, pr_number, live).await
}

async fn require_open(
    state: &McpState,
    project: &str,
    pr_number: u64,
    live: PullRequestState,
) -> BridgeResult<PullRequestState> {
    if live.open {
        return Ok(live);
    }
    // Bridge was behind GitHub, so catch up before saying no.
    sync_after_merge(state, project, pr_number).await;
    let how = if live.merged { "merged" } else { "closed" };
    Err(BridgeError::Conflict(format!(
        "PR #{pr_number} is already {how}"
    )))
}

/// Closes, readies or drafts an open PR, then audits it in `channel` and syncs the PR item.
///
/// Readying a ready PR (or drafting a draft) changes nothing and only syncs. Authorization is the
/// caller's job.
///
/// # Errors
///
/// Returns [`BridgeError::Conflict`] when the PR is already merged or closed, or any connector or
/// store error.
pub async fn execute_pr_state_change(
    state: &McpState,
    caller: &McpCaller,
    project: &str,
    pr_number: u64,
    action: PrStateAction,
    channel: &str,
    source: MessageSource,
) -> BridgeResult<Value> {
    let target = OpenPr {
        project,
        number: pr_number,
        live: read_open_pr(state, project, pr_number).await?,
    };
    apply_state_change(state, caller, &target, action, channel, source).await
}

/// A PR just read from GitHub and found open.
struct OpenPr<'a> {
    project: &'a str,
    number: u64,
    live: PullRequestState,
}

async fn apply_state_change(
    state: &McpState,
    caller: &McpCaller,
    target: &OpenPr<'_>,
    action: PrStateAction,
    channel: &str,
    source: MessageSource,
) -> BridgeResult<Value> {
    let &OpenPr {
        project,
        number: pr_number,
        ref live,
    } = target;
    let changed = match action {
        PrStateAction::Close => true,
        PrStateAction::Ready => live.is_draft,
        PrStateAction::Draft => !live.is_draft,
    };
    if changed {
        match action {
            PrStateAction::Close => state.hooks.close_github_pr(project, pr_number).await?,
            PrStateAction::Ready | PrStateAction::Draft => {
                state
                    .hooks
                    .set_github_pr_draft(project, pr_number, action == PrStateAction::Draft)
                    .await?;
            }
        }
        let body = format!(
            "[PR {}] {}#{pr_number} by {}.",
            past_tense(action),
            live.repo,
            caller.agent_id
        );
        post_audit(state, caller, project, channel, body, source).await;
    }
    let sync = sync_after_merge(state, project, pr_number).await;
    Ok(json!({
        "action": action,
        "changed": changed,
        "pr_number": pr_number,
        "repo": live.repo,
        "sync": sync,
    }))
}

/// Merges a PR a signed-in person chose to merge, pinned to the `head_sha` they were shown.
///
/// Branch protection still applies. Authorization is the caller's job: this must only be reached
/// by a person, never by an agent session.
///
/// # Errors
///
/// Returns [`BridgeError::InvalidInput`] for a bad `pr_number` or `head_sha`,
/// [`BridgeError::Conflict`] when the PR is not open, is a draft or has moved past `head_sha`, or
/// any connector or store error.
pub async fn execute_person_merge(
    state: &McpState,
    caller: &McpCaller,
    project: &str,
    pr_number: u64,
    head_sha: &str,
    method: PrMergeMethod,
    source: MessageSource,
) -> BridgeResult<Value> {
    let head_sha = validate_merge_target(pr_number, head_sha)?;
    let live = read_open_pr(state, project, pr_number).await?;
    if live.is_draft {
        sync_after_merge(state, project, pr_number).await;
        return Err(BridgeError::Conflict(format!(
            "PR #{pr_number} is still a draft; mark it ready for review first"
        )));
    }
    if !live.head_sha.eq_ignore_ascii_case(&head_sha) {
        // Bring the page up to the new head, so the next click is made knowing what's there.
        sync_after_merge(state, project, pr_number).await;
        return Err(BridgeError::Conflict(format!(
            "PR #{pr_number} has new commits: you were looking at {}, GitHub has {}. Review the new head, then merge",
            short(&head_sha),
            short(&live.head_sha)
        )));
    }
    let merged = state
        .hooks
        .merge_github_pr(project, pr_number, &head_sha, method)
        .await?;
    let body = format!(
        "[PR Merged] {}#{pr_number} @ {} ({method}) by {} from the PR page.",
        merged.repo,
        short(&head_sha),
        caller.agent_id
    );
    post_audit(state, caller, project, MERGE_AUDIT_CHANNEL, body, source).await;
    let sync = sync_after_merge(state, project, pr_number).await;
    Ok(json!({
        "action": "merge",
        "changed": true,
        "pr_number": pr_number,
        "repo": merged.repo,
        "merge_method": method,
        "sync": sync,
    }))
}

fn short(sha: &str) -> &str {
    sha.get(..12).unwrap_or(sha)
}

#[derive(Debug, Deserialize)]
struct PrUpdateArgs {
    #[serde(alias = "project")]
    project_slug: String,
    pr_number: u64,
    action: PrStateAction,
}

/// `bridge_pr_update`: an agent closes, readies or drafts a PR.
pub(super) async fn handle_pr_update(
    state: &McpState,
    caller: &McpCaller,
    raw_args: Value,
) -> BridgeResult<Value> {
    let args: PrUpdateArgs = parse_args(raw_args)?;
    let slug = require_non_empty("project_slug", &args.project_slug)?;
    let project = state
        .store
        .get_project(&slug)
        .await?
        .ok_or_else(|| BridgeError::NotFound(format!("project '{slug}'")))?
        .slug;
    let pr_number = args.pr_number;
    if pr_number == 0 {
        return Err(BridgeError::InvalidInput(
            "pr_number must be greater than zero".to_string(),
        ));
    }
    // This uses the hub's GitHub login, which work done for someone else doesn't get.
    if state.store.is_acting_for_others(caller.session()).await? {
        return Err(BridgeError::Conflict(
            "this session is acting for someone other than the hub owner; ask the owner to do it from the PR page"
                .to_string(),
        ));
    }
    let live = state.hooks.github_pr_state(&project, pr_number).await?;
    if !caller.role.is_admin() {
        // A fork may name its branch anything, this agent's namespace included. Ask GitHub, not
        // the work item: an agent can create an item that says whatever it likes.
        if live.is_fork {
            return Err(BridgeError::Forbidden);
        }
        validate_agent_owned_bridge_branch(&live.head_branch, caller)
            .map_err(|_| BridgeError::Forbidden)?;
    }
    let target = OpenPr {
        project: &project,
        number: pr_number,
        live: require_open(state, &project, pr_number, live).await?,
    };
    let channel = state
        .store
        .find_item_by_pr(&project, pr_number)
        .await?
        .map_or_else(
            || MERGE_AUDIT_CHANNEL.to_string(),
            |item| format!("item:{}", item.id),
        );
    apply_state_change(
        state,
        caller,
        &target,
        args.action,
        &channel,
        caller.message_source(),
    )
    .await
}
