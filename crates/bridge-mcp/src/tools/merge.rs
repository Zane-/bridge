//! `bridge_pr_merge`: the only path for an agent session to merge a pull request.
//!
//! The merge runs hub-side, never from the agent's shell. It requires an `approval` card that:
//! - the hub owner, or an Admin of the card's project, approved from their own sign-in (decide is
//!   REST only; consuming it checks that the Admin still holds the role);
//! - was raised by the caller and is still unused and unexpired;
//! - names a merge action (`merge_pr`) and a target naming this PR (`#N` or `/pull/N`) and a
//!   prefix (7+ hex chars) of the exact head SHA.
//!
//! The live PR is checked (open, non-draft, head == SHA) before the card is consumed, and the
//! merge itself is pinned with `--match-head-commit`, so a push after approval cannot ride along.
//!
//! **Auto-merge.** When `approval_id` is omitted, the merge is allowed only if a human admin
//! turned on `auto_merge` for the project (admin-only REST; agents cannot set it) and the PR's
//! work item passes [`check_auto_merge_policy`]: an `approved` review at the exact head from a
//! different agent on a different model *family* than the author, no reviewer whose latest
//! verdict at that head is `changes_requested`, no merge conflicts, checks not failing/pending,
//! and an item that is not blocked or draft. A global dispatch pause suspends auto-merge
//! entirely. When the admin configured `verify_suites`, every required suite must also have a
//! passing hub run at the exact head (see [`check_verification_gate`]). The live-PR check also
//! verifies live GitHub checks (failing closed whenever the repository uses CI) and pauses
//! auto-merge whenever the default branch's CI is failing, before the SHA-pinned merge and
//! `[PR Auto-Merged]` audit posted to `#merges`. Human `merge_pr` approval cards bypass the
//! red-default-branch pause so fix PRs can still be approved and merged.
//!
//! Goal PRs need a card unless the hub owner turned auto-merge on for the goal: if a task tied to
//! the PR, or its parent, was ever linked to a goal without it, or to a goal since deleted, only
//! the card path works (see `BridgeStore::goal_holding_pr`).
//!
//! Delegated work needs a card too: see `BridgeStore::is_delegated_pr`. Approvals from members'
//! agents, or from sessions acting for a member, don't count towards auto-merge, and such a
//! session can't auto-merge anything.

use std::collections::BTreeMap;

use bridge_core::{
    ApprovalKind, ApprovalRequest, ApprovalState, BridgeError, BridgeResult, ChecksStatusClass,
    ItemStatus, MessageSource, PostMessage, PrMergeMethod, ReviewRecord, ReviewVerdict,
    VerificationFilter, VerificationRun, VerifySuite, WorkItem, classify_checks_status, is_expired,
    model_family, now_utc,
};
use serde::Deserialize;
use serde_json::{Value, json};
use tracing::warn;

use crate::hooks::PullRequestState;
use crate::state::{McpCaller, McpState};
use crate::tools::{parse_args, require_non_empty};

/// `action_kind` values accepted as a merge approval (compared after lowercasing and `-` → `_`).
const MERGE_ACTION_KINDS: [&str; 3] = ["merge_pr", "pr_merge", "merge"];
/// Shortest SHA prefix accepted in an approval target.
const MIN_TARGET_SHA_LEN: usize = 7;

#[derive(Debug, Deserialize)]
struct PrMergeArgs {
    #[serde(default)]
    approval_id: Option<String>,
    pr_number: u64,
    head_sha: String,
    #[serde(default, alias = "project")]
    project_slug: Option<String>,
    #[serde(default)]
    merge_method: PrMergeMethod,
}

fn is_full_sha(sha: &str) -> bool {
    sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Returns `true` when `text` names PR `pr_number` as `#N` or `/pull/N` (not `#N0`, `#1N`, ...).
fn target_names_pr(text: &str, pr_number: u64) -> bool {
    let number = pr_number.to_string();
    ["#", "/pull/"].iter().any(|prefix| {
        let needle = format!("{prefix}{number}");
        text.match_indices(&needle).any(|(start, _)| {
            let end = start + needle.len();
            let digit_after = text[end..].starts_with(|c: char| c.is_ascii_digit());
            let digit_before =
                prefix.starts_with('#') && text[..start].ends_with(|c: char| c.is_ascii_digit());
            !digit_after && !digit_before
        })
    })
}

/// Returns `true` when `text` contains a 7–40 char hex token that is a prefix of `head_sha`.
fn target_names_sha(text: &str, head_sha: &str) -> bool {
    let head = head_sha.to_ascii_lowercase();
    text.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|tok| {
            (MIN_TARGET_SHA_LEN..=40).contains(&tok.len())
                && tok.bytes().all(|b| b.is_ascii_hexdigit())
        })
        .any(|tok| head.starts_with(&tok.to_ascii_lowercase()))
}

/// Verifies (without consuming) that `card` authorizes `caller_id` to merge `pr_number` at
/// `head_sha` right now.
pub(crate) fn check_merge_card(
    card: &ApprovalRequest,
    caller_id: &str,
    pr_number: u64,
    head_sha: &str,
) -> BridgeResult<()> {
    let id = &card.id;
    if card.kind != ApprovalKind::Approval {
        return Err(BridgeError::Conflict(format!(
            "'{id}' is a decision card; merges need an approval card"
        )));
    }
    if !card.requester_id.eq_ignore_ascii_case(caller_id) {
        return Err(BridgeError::Forbidden);
    }
    if card.state != ApprovalState::Approved || card.decision_approved != Some(true) {
        return Err(BridgeError::Conflict(format!(
            "approval '{id}' is not approved (state: {})",
            card.state
        )));
    }
    if card
        .decided_by
        .as_deref()
        .is_none_or(|d| d.trim().is_empty())
    {
        return Err(BridgeError::Conflict(format!(
            "approval '{id}' has no recorded admin decision"
        )));
    }
    if let Some(used_at) = card.used_at.as_deref() {
        return Err(BridgeError::Conflict(format!(
            "approval '{id}' was already used at {used_at}"
        )));
    }
    if let Some(expires_at) = card.expires_at.as_deref()
        && is_expired(expires_at, now_utc())?
    {
        return Err(BridgeError::Conflict(format!(
            "approval '{id}' has expired"
        )));
    }
    let action = card
        .action_kind
        .trim()
        .to_ascii_lowercase()
        .replace('-', "_");
    if !MERGE_ACTION_KINDS.contains(&action.as_str()) {
        return Err(BridgeError::Conflict(format!(
            "approval '{id}' is for action '{}', not a PR merge (use action_kind 'merge_pr')",
            card.action_kind
        )));
    }
    if !target_names_pr(&card.target, pr_number) {
        return Err(BridgeError::Conflict(format!(
            "approval '{id}' target '{}' does not name PR #{pr_number}",
            card.target
        )));
    }
    if !target_names_sha(&card.target, head_sha) {
        return Err(BridgeError::Conflict(format!(
            "approval '{id}' target '{}' does not name head {head_sha} (include at least {MIN_TARGET_SHA_LEN} hex chars)",
            card.target
        )));
    }
    Ok(())
}

fn same_handle(a: &str, b: &str) -> bool {
    a.trim().eq_ignore_ascii_case(b.trim())
}

/// Verifies that `item` may be merged at `head_sha` by `caller_id` under the project
/// auto-merge policy, returning the qualifying cross-model approval.
///
/// Rules: the item is not draft/blocked/closed/merged and (when recorded) sits at `head_sha`;
/// **any** `changes_requested` review at exact `head_sha` blocks card-less auto-merge (even if a
/// parallel session sharing the same `reviewer_id` later posted `approved` on that unchanged SHA —
/// push a new commit or use an explicit human approval card); and at least one `approved` at exact
/// `head_sha`, submitted in Bridge and not synced from GitHub, must come from a reviewer who is
/// neither the author nor the caller, on a known model whose family (vendor) differs from the
/// author's.
pub(crate) fn check_auto_merge_policy(
    item: &WorkItem,
    reviews: &[ReviewRecord],
    caller_id: &str,
    head_sha: &str,
) -> BridgeResult<ReviewRecord> {
    let pr = item.pr_number.unwrap_or_default();
    if item.is_draft {
        return Err(BridgeError::Conflict(format!(
            "auto-merge: PR #{pr} item is a draft; mark it ready for review first (call bridge_pr_create with draft=false on your branch or run `gh pr ready`)"
        )));
    }
    if matches!(
        item.status,
        ItemStatus::Blocked | ItemStatus::Closed | ItemStatus::Merged
    ) {
        return Err(BridgeError::Conflict(format!(
            "auto-merge: PR #{pr} item is {}",
            item.status
        )));
    }
    if item.has_conflicts == Some(true) {
        return Err(BridgeError::Conflict(format!(
            "auto-merge: PR #{pr} has merge conflicts with its base branch; resolve conflicts first"
        )));
    }
    if let Some(item_head) = item.head_sha.as_deref().filter(|h| !h.trim().is_empty())
        && !item_head.trim().eq_ignore_ascii_case(head_sha)
    {
        return Err(BridgeError::Conflict(format!(
            "auto-merge: PR #{pr} item is at {item_head}, not {head_sha}; sync and re-review the new head"
        )));
    }
    match classify_checks_status(item.checks_status.as_deref()) {
        ChecksStatusClass::Failed | ChecksStatusClass::Pending => {
            let status = item
                .checks_status
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("not green");
            return Err(BridgeError::Conflict(format!(
                "auto-merge: PR #{pr} checks are not green ({status})"
            )));
        }
        ChecksStatusClass::Green | ChecksStatusClass::Unknown => {}
    }
    let Some(author_family) = model_family(item.author_model.as_deref()) else {
        return Err(BridgeError::Conflict(format!(
            "auto-merge: PR #{pr} item has no author_model, so cross-model review can't be verified; raise a merge_pr approval card instead"
        )));
    };

    let head_reviews: Vec<&ReviewRecord> = reviews
        .iter()
        .filter(|r| r.head_sha.trim().eq_ignore_ascii_case(head_sha))
        .collect();

    // Fail closed on conflicting reviews at the exact same `head_sha`: two parallel sessions of
    // the same reviewer handle can otherwise race (`changes_requested` then `approved` on the same
    // unchanged commit) and merge known defects. A new commit starts a fresh review slate; an
    // unchanged commit with any `changes_requested` requires a human `merge_pr` approval card.
    if let Some(blocking) = head_reviews
        .iter()
        .rev()
        .find(|r| r.verdict == ReviewVerdict::ChangesRequested)
    {
        return Err(BridgeError::Conflict(format!(
            "auto-merge: {} requested changes at this head (review {}); push a new commit for re-review or raise a merge_pr approval card",
            blocking.reviewer_id, blocking.id
        )));
    }

    // Latest verdict per reviewer at exactly this head (reviews arrive chronologically). A
    // GitHub-synced review names its reviewer in free text, not through a token-bound Bridge
    // identity, so it can block a merge but never approve one.
    let mut latest: BTreeMap<String, &ReviewRecord> = BTreeMap::new();
    for review in head_reviews.into_iter().filter(|r| !r.from_github_sync) {
        latest.insert(review.reviewer_id.trim().to_ascii_lowercase(), review);
    }
    latest
        .values()
        .find(|r| {
            r.verdict == ReviewVerdict::Approved
                && !same_handle(&r.reviewer_id, &item.author_id)
                && !same_handle(&r.reviewer_id, caller_id)
                && model_family(r.reviewer_model.as_deref()).is_some_and(|f| f != author_family)
        })
        .map(|r| (*r).clone())
        .ok_or_else(|| {
            BridgeError::Conflict(format!(
                "auto-merge: PR #{pr} has no cross-model approval at {head_sha} from an agent other than the author and caller (approvals synced from GitHub, or recorded before Bridge stored where reviews came from, don't count; submit one with bridge_review_submit)"
            ))
        })
}

fn check_pr_ready(pr: &PullRequestState, pr_number: u64, head_sha: &str) -> BridgeResult<()> {
    if pr.merged {
        return Err(BridgeError::Conflict(format!(
            "PR #{pr_number} is already merged"
        )));
    }
    if !pr.open {
        return Err(BridgeError::Conflict(format!("PR #{pr_number} is closed")));
    }
    if pr.is_draft {
        return Err(BridgeError::Conflict(format!(
            "PR #{pr_number} is still a draft; mark it ready for review first (call bridge_pr_create with draft=false on your branch or run `gh pr ready`)"
        )));
    }
    if !pr.head_sha.eq_ignore_ascii_case(head_sha) {
        return Err(BridgeError::Conflict(format!(
            "PR #{pr_number} head moved: approved {head_sha}, GitHub has {}; raise a new card for the new head",
            pr.head_sha
        )));
    }
    Ok(())
}

pub(super) fn validate_merge_target(pr_number: u64, head_sha: &str) -> BridgeResult<String> {
    let head_sha = require_non_empty("head_sha", head_sha)?.to_ascii_lowercase();
    if !is_full_sha(&head_sha) {
        return Err(BridgeError::InvalidInput(
            "head_sha must be the full 40-character commit SHA".to_string(),
        ));
    }
    if pr_number == 0 {
        return Err(BridgeError::InvalidInput(
            "pr_number must be greater than zero".to_string(),
        ));
    }
    Ok(head_sha)
}

/// Executes the hub-side auto-merge gate and SHA-pinned GitHub merge for one pull request.
///
/// Delegates directly to the same internal `auto_merge` gate used by card-less `bridge_pr_merge`:
/// project `auto_merge` opt-in, global dispatch pause, delegation/acting-for-others check, goal
/// hold check, item policy (non-draft, unblocked, no merge conflicts, cross-model Bridge approval
/// with no `changes_requested` at `head_sha`), required hub verification suites, and fail-closed
/// live GitHub PR + CI checks.
///
/// # Errors
///
/// Returns [`BridgeError::Forbidden`] if `caller` cannot write or is scoped to a member or voice
/// call, [`BridgeError::InvalidInput`] for an invalid `project_slug`, `pr_number`, or `head_sha`,
/// [`BridgeError::NotFound`] when no synced work item exists for the PR, [`BridgeError::Conflict`]
/// when any auto-merge gate fails, or any underlying store/connector error.
pub async fn execute_auto_merge_for_pr(
    state: &McpState,
    caller: &McpCaller,
    project_slug: &str,
    pr_number: u64,
    head_sha: &str,
    merge_method: PrMergeMethod,
    source: MessageSource,
) -> BridgeResult<Value> {
    if !caller.role.can_write() || caller.member.is_some() || caller.call.is_some() {
        return Err(BridgeError::Forbidden);
    }
    let project_slug = require_non_empty("project_slug", project_slug)?;
    let head_sha = validate_merge_target(pr_number, head_sha)?;
    let args = PrMergeArgs {
        approval_id: None,
        pr_number,
        head_sha: head_sha.clone(),
        project_slug: Some(project_slug),
        merge_method,
    };
    auto_merge(state, caller, &args, &head_sha, source).await
}

pub(super) async fn handle_pr_merge(
    state: &McpState,
    caller: &McpCaller,
    raw_args: Value,
) -> BridgeResult<Value> {
    let args: PrMergeArgs = parse_args(raw_args)?;
    let head_sha = validate_merge_target(args.pr_number, &args.head_sha)?;

    let source = caller.message_source();
    match args
        .approval_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
    {
        Some(approval_id) => {
            merge_with_card(state, caller, &args, approval_id, &head_sha, source).await
        }
        None => auto_merge(state, caller, &args, &head_sha, source).await,
    }
}

async fn merge_with_card(
    state: &McpState,
    caller: &McpCaller,
    args: &PrMergeArgs,
    approval_id: &str,
    head_sha: &str,
    source: MessageSource,
) -> BridgeResult<Value> {
    let card = state
        .store
        .get_approval(approval_id)
        .await?
        .ok_or_else(|| BridgeError::NotFound(format!("approval '{approval_id}'")))?;
    if let Some(project) = args.project_slug.as_deref().map(str::trim)
        && !project.is_empty()
        && !project.eq_ignore_ascii_case(&card.project_slug)
    {
        return Err(BridgeError::Conflict(format!(
            "approval '{approval_id}' belongs to project '{}', not '{project}'",
            card.project_slug
        )));
    }
    check_merge_card(&card, &caller.agent_id, args.pr_number, head_sha)?;

    // Check the live PR before spending the card, so a stale head doesn't burn the approval.
    let live = state
        .hooks
        .github_pr_state(&card.project_slug, args.pr_number)
        .await?;
    check_pr_ready(&live, args.pr_number, head_sha)?;

    let consumed = state
        .store
        .consume_approval(approval_id, &caller.agent_id)
        .await?;

    let short = &head_sha[..12];
    let merged = match state
        .hooks
        .merge_github_pr(
            &card.project_slug,
            args.pr_number,
            head_sha,
            args.merge_method,
        )
        .await
    {
        Ok(merged) => merged,
        Err(err) => {
            let body = format!(
                "[Merge Failed] PR #{} @ {short}: {err}\nApproval `{approval_id}` was consumed; raise a new card to retry.",
                args.pr_number
            );
            post_audit(
                state,
                caller,
                &card.project_slug,
                &card.channel,
                body,
                source,
            )
            .await;
            return Err(err);
        }
    };

    let body = format!(
        "[PR Merged] {}#{} @ {short} ({}) by {} under approval `{approval_id}` (approved by {}).",
        merged.repo,
        args.pr_number,
        args.merge_method,
        caller.agent_id,
        consumed.decided_by.as_deref().unwrap_or("admin"),
    );
    post_audit(
        state,
        caller,
        &card.project_slug,
        &card.channel,
        body,
        source,
    )
    .await;
    let sync = sync_after_merge(state, &card.project_slug, args.pr_number).await;

    Ok(json!({
        "merged": true,
        "pull_request": merged,
        "merge_method": args.merge_method,
        "approval": consumed,
        "sync": sync,
    }))
}

/// Channel that receives `[PR Auto-Merged]` audits.
const AUTO_MERGE_AUDIT_CHANNEL: &str = "merges";

/// Resolves the auto-merge project and verifies the human-controlled gates: the project's
/// admin-only `auto_merge` opt-in is on, global dispatch is not paused, the session is not acting
/// for someone else, and the PR is not a goal's.
async fn auto_merge_project(
    state: &McpState,
    caller: &McpCaller,
    args: &PrMergeArgs,
) -> BridgeResult<(String, Vec<VerifySuite>)> {
    let project = args
        .project_slug
        .as_deref()
        .map(|p| p.trim().to_ascii_lowercase())
        .filter(|p| !p.is_empty())
        .ok_or_else(|| {
            BridgeError::InvalidInput(
                "approval_id is required (or pass project_slug to auto-merge on a project with auto_merge enabled)"
                    .to_string(),
            )
        })?;
    let settings = state
        .store
        .list_project_dispatch_settings()
        .await?
        .into_iter()
        .find(|s| s.project_slug.eq_ignore_ascii_case(&project))
        .unwrap_or_default();
    if settings.auto_merge != Some(true) {
        return Err(BridgeError::Conflict(format!(
            "auto-merge is off for project '{project}'; raise a merge_pr approval card and pass its approval_id"
        )));
    }
    // The global dispatch pause is the human's kill switch: it halts autonomous merges too.
    if state.store.get_dispatch_control().await?.paused {
        return Err(BridgeError::Conflict(
            "auto-merge is suspended while dispatch is paused; raise a merge_pr approval card instead"
                .to_string(),
        ));
    }
    // Asking for a merge is work too: whoever the session serves must not get one without a card.
    if state.store.is_acting_for_others(caller.session()).await? {
        return Err(BridgeError::Conflict(
            "auto-merge: this session is acting for someone other than the hub owner; raise a merge_pr approval card and pass its approval_id"
                .to_string(),
        ));
    }
    refuse_goal_pr(state, &project, args.pr_number).await?;
    Ok((project, settings.verify_suites.unwrap_or_default()))
}

/// Goal PRs are the human's call unless they opted the goal into auto-merge.
async fn refuse_goal_pr(state: &McpState, project: &str, pr_number: u64) -> BridgeResult<()> {
    match state.store.goal_holding_pr(project, pr_number).await? {
        None => Ok(()),
        Some(goal_id) => Err(BridgeError::Conflict(format!(
            "auto-merge: PR #{pr_number} is for goal '{goal_id}', which does not allow auto-merge; raise a merge_pr approval card and pass its approval_id"
        ))),
    }
}

/// Delegated work is the human's call.
async fn refuse_delegated_pr(
    state: &McpState,
    project: &str,
    pr_number: u64,
    head_branch: &str,
) -> BridgeResult<()> {
    if state
        .store
        .is_delegated_pr(project, pr_number, head_branch)
        .await?
    {
        return Err(BridgeError::Conflict(format!(
            "auto-merge: PR #{pr_number} includes work done for someone other than the hub owner; raise a merge_pr approval card and pass its approval_id"
        )));
    }
    Ok(())
}

/// Verifies live GitHub CI check status for auto-merge, failing closed whenever the repository
/// uses CI.
async fn check_live_ci_status(
    state: &McpState,
    project: &str,
    pr_number: u64,
    live: &PullRequestState,
    item_had_checks: bool,
    default_branch_had_checks: bool,
) -> BridgeResult<()> {
    match classify_checks_status(live.checks_status.as_deref()) {
        ChecksStatusClass::Green => Ok(()),
        ChecksStatusClass::Failed => Err(BridgeError::Conflict(format!(
            "auto-merge: PR #{pr_number} live GitHub checks are not green ({})",
            live.checks_status.as_deref().unwrap_or("failing")
        ))),
        ChecksStatusClass::Pending => Err(BridgeError::Conflict(format!(
            "auto-merge: PR #{pr_number} live GitHub checks are still running ({}); wait for CI to finish",
            live.checks_status.as_deref().unwrap_or("pending")
        ))),
        ChecksStatusClass::Unknown => {
            let live_has_status = live
                .checks_status
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty());
            let repo_uses_ci = live.checks_count > 0
                || live_has_status
                || item_had_checks
                || default_branch_had_checks
                || state.store.project_has_observed_ci_checks(project).await?;
            if repo_uses_ci {
                let status = live
                    .checks_status
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("none");
                return Err(BridgeError::Conflict(format!(
                    "auto-merge: PR #{pr_number} live GitHub checks have not reported green yet (status: {status}); wait for CI to finish or raise a merge_pr approval card"
                )));
            }
            Ok(())
        }
    }
}

/// Reads the live PR and checks it is ready at `head_sha`, still not a goal's and not delegated
/// work, the repository's default branch CI is not failing, and the PR's live GitHub checks are
/// green (failing closed whenever the repository uses CI). The PR may name a task that no sync
/// has recorded yet, so its live branch and body decide.
async fn check_live_auto_merge(
    state: &McpState,
    project: &str,
    pr_number: u64,
    head_sha: &str,
    item_had_checks: bool,
) -> BridgeResult<()> {
    let live = state.hooks.github_pr_state(project, pr_number).await?;
    check_pr_ready(&live, pr_number, head_sha)?;
    state
        .store
        .record_pr_task_refs(project, pr_number, &live.task_refs)
        .await?;
    refuse_goal_pr(state, project, pr_number).await?;
    refuse_delegated_pr(state, project, pr_number, &live.head_branch).await?;

    let main_checks = state.hooks.default_branch_checks_status(project).await?;
    if let Some(ref main) = main_checks
        && classify_checks_status(Some(&main.status)) == ChecksStatusClass::Failed
    {
        let branch = main.branch.trim();
        let branch = if branch.is_empty() { "main" } else { branch };
        let short_sha: String = main.sha.trim().chars().take(7).collect();
        let failed_detail = if main.failed_checks.is_empty() {
            String::new()
        } else {
            format!(" (failed: {})", main.failed_checks.join(", "))
        };
        return Err(BridgeError::Conflict(format!(
            "auto-merge paused: default branch '{branch}' CI is failing @ {short_sha}{failed_detail}; wait until '{branch}' turns green, fix '{branch}', or raise a human merge_pr approval card"
        )));
    }
    check_live_ci_status(
        state,
        project,
        pr_number,
        &live,
        item_had_checks,
        main_checks.is_some(),
    )
    .await
}

/// Verifies that every `required` configured suite has a hub verification run at exactly
/// `head_sha` whose **latest** attempt passed (or was skipped under the suite's current path
/// filters) with the currently configured argv. Returns the
/// verified suite names (empty when no suites are configured, which leaves the gate open).
pub(crate) fn check_verification_gate(
    suites: &[VerifySuite],
    runs: &[VerificationRun],
    head_sha: &str,
    pr_number: u64,
) -> BridgeResult<Vec<String>> {
    let mut verified = Vec::new();
    for suite in suites.iter().filter(|s| s.required) {
        // `runs` is newest-first, so the first match is the latest attempt.
        let latest = runs.iter().find(|r| {
            r.suite == suite.name
                && r.sha.eq_ignore_ascii_case(head_sha)
                && r.command == suite.command
        });
        match latest {
            Some(run) if suite.satisfied_by(run) => verified.push(suite.name.clone()),
            Some(run) => {
                return Err(BridgeError::Conflict(format!(
                    "auto-merge: PR #{pr_number} verification suite '{}' is {} at {head_sha}; fix it and run bridge_verify again",
                    suite.name, run.state
                )));
            }
            None => {
                return Err(BridgeError::Conflict(format!(
                    "auto-merge: PR #{pr_number} has no hub verification for required suite '{}' at {head_sha}; run bridge_verify first",
                    suite.name
                )));
            }
        }
    }
    Ok(verified)
}

/// Loads the synced PR item, filters out disqualified approvers' approvals (keeping their
/// `changes_requested` blocks), and verifies [`check_auto_merge_policy`].
async fn load_auto_merge_item_and_approval(
    state: &McpState,
    project: &str,
    pr_number: u64,
    caller_id: &str,
    head_sha: &str,
) -> BridgeResult<(WorkItem, ReviewRecord)> {
    let item = state
        .store
        .find_item_by_pr(project, pr_number)
        .await?
        .ok_or_else(|| {
            BridgeError::NotFound(format!(
                "work item for PR #{pr_number} in project '{project}' (run bridge_github_sync first)"
            ))
        })?;
    let mut reviews = state.store.list_reviews(&item.id).await?;
    // Only their approvals are set aside: a change request from them still blocks.
    let disqualified = state
        .store
        .disqualified_approvers(&item.id, head_sha)
        .await?;
    reviews.retain(|r| {
        r.verdict != ReviewVerdict::Approved
            || !disqualified
                .iter()
                .any(|handle| same_handle(handle, &r.reviewer_id))
    });
    let approval = check_auto_merge_policy(&item, &reviews, caller_id, head_sha)?;
    Ok((item, approval))
}

async fn auto_merge(
    state: &McpState,
    caller: &McpCaller,
    args: &PrMergeArgs,
    head_sha: &str,
    source: MessageSource,
) -> BridgeResult<Value> {
    let (project, suites) = auto_merge_project(state, caller, args).await?;
    let (item, approval) = load_auto_merge_item_and_approval(
        state,
        &project,
        args.pr_number,
        &caller.agent_id,
        head_sha,
    )
    .await?;
    let runs = if suites.is_empty() {
        Vec::new()
    } else {
        state
            .store
            .list_verification_runs(VerificationFilter {
                project_slug: Some(project.clone()),
                sha: Some(head_sha.to_string()),
                suite: None,
                limit: Some(200),
            })
            .await?
    };
    let verified = check_verification_gate(&suites, &runs, head_sha, args.pr_number)?;

    let item_had_checks = item
        .checks_status
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());
    check_live_auto_merge(state, &project, args.pr_number, head_sha, item_had_checks).await?;

    let short = &head_sha[..12];
    let merged = match state
        .hooks
        .merge_github_pr(&project, args.pr_number, head_sha, args.merge_method)
        .await
    {
        Ok(merged) => merged,
        Err(err) => {
            let body = format!(
                "[Merge Failed] PR #{} @ {short} (auto-merge): {err}",
                args.pr_number
            );
            post_audit(
                state,
                caller,
                &project,
                AUTO_MERGE_AUDIT_CHANNEL,
                body,
                source,
            )
            .await;
            return Err(err);
        }
    };

    let body = format!(
        "[PR Auto-Merged] {}#{} @ {short} ({}) by {} under the project auto-merge policy: cross-model approval `{}` by {} ({}) on work by {} ({}).",
        merged.repo,
        args.pr_number,
        args.merge_method,
        caller.agent_id,
        approval.id,
        approval.reviewer_id,
        approval.reviewer_model.as_deref().unwrap_or("?"),
        item.author_id,
        item.author_model.as_deref().unwrap_or("?"),
    );
    let body = if verified.is_empty() {
        body
    } else {
        format!("{body} Hub-verified at this head: {}.", verified.join(", "))
    };
    post_audit(
        state,
        caller,
        &project,
        AUTO_MERGE_AUDIT_CHANNEL,
        body,
        source,
    )
    .await;
    let sync = sync_after_merge(state, &project, args.pr_number).await;

    Ok(json!({
        "merged": true,
        "auto_merge": true,
        "pull_request": merged,
        "merge_method": args.merge_method,
        "review": approval,
        "verified_suites": verified,
        "sync": sync,
    }))
}

pub(super) async fn sync_after_merge(state: &McpState, project: &str, pr_number: u64) -> Value {
    let report = match state
        .hooks
        .sync_github(project, Some(vec![pr_number]))
        .await
    {
        Ok(report) => report,
        Err(err) => {
            warn!(error = %err, pr = pr_number, "post-merge GitHub sync failed");
            json!({ "error": err.to_string() })
        }
    };
    if let Err(err) = state
        .store
        .reconcile_stale_merge_approvals(Some(project))
        .await
    {
        warn!(error = %err, project, pr = pr_number, "failed to reconcile stale merge approvals after merge");
    }
    report
}

pub(super) async fn post_audit(
    state: &McpState,
    caller: &McpCaller,
    project_slug: &str,
    channel: &str,
    body: String,
    source: MessageSource,
) {
    let posted = state
        .post_as(
            caller,
            PostMessage {
                project_slug: project_slug.to_string(),
                channel: channel.to_string(),
                author_id: caller.agent_id.clone(),
                author_display: None,
                author_role: Some(caller.role),
                body,
                mentions: Vec::new(),
                source,
                external_ref: None,
            },
        )
        .await;
    if let Err(err) = posted {
        warn!(error = %err, channel, "failed to post merge audit message");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bridge_core::VerificationState;

    const SHA: &str = "e413050aa1b2c3d4e5f60718293a4b5c6d7e8f90";

    fn card() -> ApprovalRequest {
        ApprovalRequest {
            id: "apr-1".to_string(),
            project_slug: "bridge".to_string(),
            channel: "general".to_string(),
            message_seq: None,
            requester_id: "opus-mac".to_string(),
            kind: ApprovalKind::Approval,
            action_kind: "merge_pr".to_string(),
            title: "Merge PR #2".to_string(),
            target: "Zane-/bridge PR #2 @ e413050aa1b2".to_string(),
            details: String::new(),
            options: vec!["Approve".to_string(), "Reject".to_string()],
            option_specs: Vec::new(),
            multi_select: false,
            min_selections: 1,
            max_selections: 1,
            allow_other: false,
            state: ApprovalState::Approved,
            decision: Some("Approve".to_string()),
            selected_options: Vec::new(),
            decision_text: None,
            decision_approved: Some(true),
            decision_note: None,
            decided_by: Some("zane".to_string()),
            decided_at: None,
            used_at: None,
            used_by: None,
            expires_at: None,
            created_at: String::new(),
            updated_at: String::new(),
        }
    }

    fn check(card: &ApprovalRequest, caller: &str, pr: u64) -> BridgeResult<()> {
        check_merge_card(card, caller, pr, SHA)
    }

    #[test]
    fn approved_card_for_exact_pr_and_sha_authorizes_requester() {
        assert!(check(&card(), "opus-mac", 2).is_ok());
        assert!(check(&card(), "OPUS-MAC", 2).is_ok());
        let mut url_target = card();
        url_target.target = format!("https://github.com/Zane-/bridge/pull/2 head {SHA}");
        assert!(check(&url_target, "opus-mac", 2).is_ok());
    }

    #[test]
    fn other_callers_and_other_prs_are_rejected() {
        assert!(matches!(
            check(&card(), "neon-mac", 2),
            Err(BridgeError::Forbidden)
        ));
        for pr in [1, 20, 12, 3] {
            assert!(
                check(&card(), "opus-mac", pr).is_err(),
                "PR #{pr} must not match"
            );
        }
        let mut twenty = card();
        twenty.target = "PR #20 @ e413050".to_string();
        assert!(check(&twenty, "opus-mac", 2).is_err());
    }

    #[test]
    fn sha_must_be_named_and_match() {
        let mut no_sha = card();
        no_sha.target = "Zane-/bridge PR #2".to_string();
        assert!(check(&no_sha, "opus-mac", 2).is_err());
        let mut short = card();
        short.target = "PR #2 @ e4130".to_string();
        assert!(check(&short, "opus-mac", 2).is_err());
        let mut wrong = card();
        wrong.target = "PR #2 @ deadbeef".to_string();
        assert!(check(&wrong, "opus-mac", 2).is_err());
    }

    #[test]
    fn unapproved_used_expired_decision_and_non_merge_cards_are_rejected() {
        let mut pending = card();
        pending.state = ApprovalState::Pending;
        pending.decision_approved = None;
        let mut rejected = card();
        rejected.decision_approved = Some(false);
        let mut used = card();
        used.used_at = Some("2026-12-27T00:00:00Z".to_string());
        let mut expired = card();
        expired.expires_at = Some("2020-01-01T00:00:00Z".to_string());
        let mut decision = card();
        decision.kind = ApprovalKind::Decision;
        let mut deploy = card();
        deploy.action_kind = "deploy_hub".to_string();
        let mut undecided = card();
        undecided.decided_by = None;
        for (name, bad) in [
            ("pending", pending),
            ("rejected", rejected),
            ("used", used),
            ("expired", expired),
            ("decision", decision),
            ("deploy", deploy),
            ("undecided", undecided),
        ] {
            assert!(
                check(&bad, "opus-mac", 2).is_err(),
                "{name} card must not authorize"
            );
        }
        let mut dashed = card();
        dashed.action_kind = "Merge-PR".to_string();
        assert!(check(&dashed, "opus-mac", 2).is_ok());
    }

    fn pr_item() -> WorkItem {
        serde_json::from_value(json!({
            "id": "item-1",
            "project_slug": "bridge",
            "title": "PR",
            "kind": "pr",
            "status": "in_review",
            "priority": "P2",
            "author_id": "neon-mac",
            "author_model": "gemini-3-pro",
            "pr_number": 2,
            "head_sha": SHA,
            "created_at": "",
            "updated_at": ""
        }))
        .expect("work item fixture")
    }

    fn review(
        id: &str,
        reviewer: &str,
        model: Option<&str>,
        verdict: ReviewVerdict,
    ) -> ReviewRecord {
        serde_json::from_value(json!({
            "id": id,
            "item_id": "item-1",
            "reviewer_id": reviewer,
            "reviewer_model": model,
            "head_sha": SHA,
            "verdict": verdict,
            "summary": "",
            "created_at": ""
        }))
        .expect("review fixture")
    }

    fn policy(
        item: &WorkItem,
        reviews: &[ReviewRecord],
        caller: &str,
    ) -> BridgeResult<ReviewRecord> {
        check_auto_merge_policy(item, reviews, caller, SHA)
    }

    #[test]
    fn auto_merge_accepts_cross_model_approval_at_exact_head() {
        let ok = review(
            "r1",
            "opus-mac",
            Some("claude-opus-5-5"),
            ReviewVerdict::Approved,
        );
        let got = policy(&pr_item(), &[ok], "neon-mac").expect("policy passes");
        assert_eq!(got.id, "r1");

        // Conflicting changes_requested + approved on the EXACT SAME head_sha MUST fail closed
        // so parallel review sessions under the same agent handle cannot auto-merge known defects.
        let conflicting_same_head = [
            review(
                "r0",
                "opus-mac",
                Some("claude-opus-5-5"),
                ReviewVerdict::ChangesRequested,
            ),
            review(
                "r1",
                "opus-mac",
                Some("claude-opus-5-5"),
                ReviewVerdict::Approved,
            ),
        ];
        let conflict_err = policy(&pr_item(), &conflicting_same_head, "neon-mac").unwrap_err();
        assert!(conflict_err.to_string().contains("requested changes"));

        // A changes_requested on an OLDER head_sha does NOT block approval on a new head_sha.
        let mut prior_head_changes = review(
            "r0",
            "opus-mac",
            Some("claude-opus-5-5"),
            ReviewVerdict::ChangesRequested,
        );
        prior_head_changes.head_sha = "1111111111111111111111111111111111111111".to_string();
        let new_head_ok = review(
            "r1",
            "opus-mac",
            Some("claude-opus-5-5"),
            ReviewVerdict::Approved,
        );
        assert!(policy(&pr_item(), &[prior_head_changes, new_head_ok], "neon-mac").is_ok());

        let mut passing = pr_item();
        passing.checks_status = Some("passing".to_string());
        let ok = review(
            "r1",
            "opus-mac",
            Some("claude-opus-5-5"),
            ReviewVerdict::Approved,
        );
        assert!(policy(&passing, &[ok], "neon-mac").is_ok());
    }

    #[test]
    fn model_families_group_vendors() {
        let fam = |m: &str| model_family(Some(m));
        assert_eq!(fam("claude-opus-5-5"), fam("claude-sonnet-5-5"));
        assert_eq!(fam("Gemini-3-Pro"), fam("gemini-2.5-flash"));
        assert_eq!(fam("gpt-5"), fam("o3-mini"));
        assert_ne!(fam("claude-opus-5-5"), fam("gemini-3-pro"));
        assert_ne!(fam("gpt-5"), fam("gemini-3-pro"));
        assert_eq!(fam("acme-1").as_deref(), Some("acme-1"));
        assert_eq!(model_family(Some("  ")), None);
        assert_eq!(model_family(None), None);
    }

    #[test]
    fn auto_merge_rejects_same_family_self_and_unknown_model_reviews() {
        let other_gemini = review(
            "r0",
            "gem-flash",
            Some("gemini-2.5-flash"),
            ReviewVerdict::Approved,
        );
        assert!(
            policy(&pr_item(), &[other_gemini], "neon-mac").is_err(),
            "same-family (different gemini model) must not qualify"
        );
        let same_model = review("r1", "gem-2", Some("Gemini-3-Pro"), ReviewVerdict::Approved);
        let by_author = review(
            "r2",
            "neon-mac",
            Some("claude-opus-5-5"),
            ReviewVerdict::Approved,
        );
        let by_caller = review(
            "r3",
            "opus-mac",
            Some("claude-opus-5-5"),
            ReviewVerdict::Approved,
        );
        let no_model = review("r4", "opus-mac", None, ReviewVerdict::Approved);
        let comment = review(
            "r5",
            "opus-mac",
            Some("claude-opus-5-5"),
            ReviewVerdict::Commented,
        );
        for (name, r, caller) in [
            ("same model", same_model, "neon-mac"),
            ("author self-review", by_author, "opus-mac"),
            ("caller self-review", by_caller, "opus-mac"),
            ("unknown reviewer model", no_model, "neon-mac"),
            ("comment only", comment, "neon-mac"),
        ] {
            assert!(
                policy(&pr_item(), &[r], caller).is_err(),
                "{name} must not qualify"
            );
        }
        let mut no_author_model = pr_item();
        no_author_model.author_model = None;
        let ok = review(
            "r1",
            "opus-mac",
            Some("claude-opus-5-5"),
            ReviewVerdict::Approved,
        );
        assert!(policy(&no_author_model, &[ok], "neon-mac").is_err());
    }

    #[test]
    fn auto_merge_rejects_open_changes_requested_stale_heads_and_bad_item_state() {
        let ok = || {
            review(
                "r1",
                "opus-mac",
                Some("claude-opus-5-5"),
                ReviewVerdict::Approved,
            )
        };
        let changes = review(
            "r2",
            "sonnet",
            Some("claude-sonnet-5-5"),
            ReviewVerdict::ChangesRequested,
        );
        assert!(policy(&pr_item(), &[ok(), changes], "neon-mac").is_err());

        let mut stale = ok();
        stale.head_sha = "0".repeat(40);
        assert!(policy(&pr_item(), &[stale], "neon-mac").is_err());

        let mut moved = pr_item();
        moved.head_sha = Some("1".repeat(40));
        let mut draft = pr_item();
        draft.is_draft = true;
        let mut blocked = pr_item();
        blocked.status = ItemStatus::Blocked;
        let mut failing = pr_item();
        failing.checks_status = Some("FAILING".to_string());
        let mut pending = pr_item();
        pending.checks_status = Some("pending".to_string());
        let mut timed_out = pr_item();
        timed_out.checks_status = Some("timed_out".to_string());
        let mut in_progress = pr_item();
        in_progress.checks_status = Some("in_progress".to_string());
        let mut conflicts = pr_item();
        conflicts.has_conflicts = Some(true);
        for (name, item) in [
            ("moved head", moved),
            ("draft", draft),
            ("blocked", blocked),
            ("failing checks", failing),
            ("pending checks", pending),
            ("timed_out checks", timed_out),
            ("in_progress checks", in_progress),
            ("merge conflicts", conflicts),
        ] {
            let err = policy(&item, &[ok()], "neon-mac")
                .expect_err(&format!("{name} must not auto-merge"));
            if name == "merge conflicts" {
                assert!(
                    err.to_string().contains("has merge conflicts"),
                    "unexpected conflict error: {err}"
                );
            }
        }
        let mut clean_conflicts = pr_item();
        clean_conflicts.has_conflicts = Some(false);
        assert!(policy(&clean_conflicts, &[ok()], "neon-mac").is_ok());
    }

    #[test]
    fn github_synced_reviews_can_block_an_auto_merge_but_never_approve_one() {
        let bridge = |verdict| review("r1", "opus-mac", Some("claude-opus-5-5"), verdict);
        let synced = |verdict| ReviewRecord {
            id: "r2".to_string(),
            from_github_sync: true,
            ..bridge(verdict)
        };
        let approved = ReviewVerdict::Approved;

        assert!(policy(&pr_item(), &[synced(approved)], "neon-mac").is_err());
        // It neither stands in for nor hides the approval submitted in Bridge.
        let got = policy(
            &pr_item(),
            &[bridge(approved), synced(approved)],
            "neon-mac",
        )
        .expect("Bridge approval counts");
        assert_eq!(got.id, "r1");
        let changes = synced(ReviewVerdict::ChangesRequested);
        assert!(policy(&pr_item(), &[bridge(approved), changes], "neon-mac").is_err());
    }

    #[test]
    fn live_pr_must_be_open_ready_and_at_the_approved_head() {
        let ready = PullRequestState {
            repo: "Zane-/bridge".to_string(),
            pr_number: 2,
            open: true,
            merged: false,
            is_draft: false,
            is_fork: false,
            head_sha: SHA.to_uppercase(),
            task_refs: Vec::new(),
            head_branch: "feature".to_string(),
            checks_status: None,
            checks_count: 0,
        };
        assert!(check_pr_ready(&ready, 2, SHA).is_ok());
        for bad in [
            PullRequestState {
                is_draft: true,
                ..ready.clone()
            },
            PullRequestState {
                open: false,
                ..ready.clone()
            },
            PullRequestState {
                open: false,
                merged: true,
                ..ready.clone()
            },
            PullRequestState {
                head_sha: "0".repeat(40),
                ..ready.clone()
            },
        ] {
            assert!(check_pr_ready(&bad, 2, SHA).is_err());
        }
    }

    fn vsuite(name: &str, cmd: &str, required: bool) -> VerifySuite {
        VerifySuite {
            name: name.to_string(),
            command: vec![cmd.to_string()],
            timeout_secs: None,
            required,
            env: BTreeMap::new(),
            link_paths: Vec::new(),
            paths: Vec::new(),
            npm_dirs: Vec::new(),
        }
    }

    fn vrun(suite: &str, cmd: &str, sha: &str, state: VerificationState) -> VerificationRun {
        VerificationRun {
            id: format!("{suite}-{state}"),
            project_slug: "bridge".to_string(),
            sha: sha.to_string(),
            suite: suite.to_string(),
            command: vec![cmd.to_string()],
            required: true,
            state,
            exit_code: None,
            duration_ms: None,
            log_tail: String::new(),
            requested_by: "opus".to_string(),
            created_at: String::new(),
            started_at: None,
            finished_at: None,
        }
    }

    #[test]
    fn verification_gate_accepts_skips_only_under_the_current_path_filters() {
        let mut app = vsuite("app", "npm", true);
        app.paths = vec!["app/**".to_string()];
        let mut skipped = vrun("app", "npm", SHA, VerificationState::Skipped);
        skipped.log_tail = app.skip_note();
        let runs = [skipped];
        assert_eq!(
            check_verification_gate(std::slice::from_ref(&app), &runs, SHA, 1).unwrap(),
            ["app"]
        );
        // Widening or removing the filters invalidates the recorded skip.
        app.paths.push("scripts/**".to_string());
        assert!(check_verification_gate(std::slice::from_ref(&app), &runs, SHA, 1).is_err());
        app.paths.clear();
        assert!(check_verification_gate(std::slice::from_ref(&app), &runs, SHA, 1).is_err());
    }

    #[test]
    fn verification_gate_requires_latest_passing_run_per_required_suite() {
        let suites = [
            vsuite("rust", "cargo", true),
            vsuite("docs", "mdbook", false),
        ];
        // No suites configured -> open gate.
        assert_eq!(
            check_verification_gate(&[], &[], SHA, 1).unwrap(),
            Vec::<String>::new()
        );
        // Missing run for a required suite.
        assert!(check_verification_gate(&suites, &[], SHA, 1).is_err());
        // Passing run -> verified; optional suite ignored even with no run.
        let pass = [vrun("rust", "cargo", SHA, VerificationState::Passed)];
        assert_eq!(
            check_verification_gate(&suites, &pass, SHA, 1).unwrap(),
            ["rust"]
        );
        // Newer failure shadows an older pass (newest-first ordering).
        let shadowed = [
            vrun("rust", "cargo", SHA, VerificationState::Failed),
            vrun("rust", "cargo", SHA, VerificationState::Passed),
        ];
        assert!(check_verification_gate(&suites, &shadowed, SHA, 1).is_err());
        // A pass with a since-changed argv or at another SHA doesn't count.
        let stale_cmd = [vrun("rust", "make", SHA, VerificationState::Passed)];
        assert!(check_verification_gate(&suites, &stale_cmd, SHA, 1).is_err());
        let other_sha = [vrun(
            "rust",
            "cargo",
            &"f".repeat(40),
            VerificationState::Passed,
        )];
        assert!(check_verification_gate(&suites, &other_sha, SHA, 1).is_err());
        // Still running is not passed.
        let running = [vrun("rust", "cargo", SHA, VerificationState::Running)];
        assert!(check_verification_gate(&suites, &running, SHA, 1).is_err());
    }
}
