//! `bridge_pr_merge`: the only path for an agent session to merge a pull request.
//!
//! The merge runs hub-side, never from the agent's shell. It requires an `approval` card that:
//! - a signed-in admin approved (decide is admin-only REST);
//! - was raised by the caller and is still unused and unexpired;
//! - names a merge action (`merge_pr`) and a target naming this PR (`#N` or `/pull/N`) and a
//!   prefix (7+ hex chars) of the exact head SHA.
//!
//! The live PR is checked (open, non-draft, head == SHA) before the card is consumed, and the
//! merge itself is pinned with `--match-head-commit`, so a push after approval cannot ride along.

use bridge_core::{
    ApprovalKind, ApprovalRequest, ApprovalState, BridgeError, BridgeResult, MessageSource,
    PostMessage, PrMergeMethod, is_expired, now_utc,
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
    approval_id: String,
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
            "PR #{pr_number} is still a draft; mark it ready for review first"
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

pub(super) async fn handle_pr_merge(
    state: &McpState,
    caller: &McpCaller,
    raw_args: Value,
) -> BridgeResult<Value> {
    let args: PrMergeArgs = parse_args(raw_args)?;
    let approval_id = require_non_empty("approval_id", &args.approval_id)?;
    let head_sha = require_non_empty("head_sha", &args.head_sha)?.to_ascii_lowercase();
    if !is_full_sha(&head_sha) {
        return Err(BridgeError::InvalidInput(
            "head_sha must be the full 40-character commit SHA".to_string(),
        ));
    }
    if args.pr_number == 0 {
        return Err(BridgeError::InvalidInput(
            "pr_number must be greater than zero".to_string(),
        ));
    }

    let card = state
        .store
        .get_approval(&approval_id)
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
    check_merge_card(&card, &caller.agent_id, args.pr_number, &head_sha)?;

    // Check the live PR before spending the card, so a stale head doesn't burn the approval.
    let live = state
        .hooks
        .github_pr_state(&card.project_slug, args.pr_number)
        .await?;
    check_pr_ready(&live, args.pr_number, &head_sha)?;

    let consumed = state
        .store
        .consume_approval(&approval_id, &caller.agent_id)
        .await?;

    let source = if caller.dispatched {
        MessageSource::Dispatched
    } else {
        MessageSource::Mcp
    };
    let short = &head_sha[..12];
    let merged = match state
        .hooks
        .merge_github_pr(
            &card.project_slug,
            args.pr_number,
            &head_sha,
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
            post_audit(state, caller, &card, body, source).await;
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
    post_audit(state, caller, &card, body, source).await;

    let sync = match state
        .hooks
        .sync_github(&card.project_slug, Some(vec![args.pr_number]))
        .await
    {
        Ok(report) => report,
        Err(err) => {
            warn!(error = %err, pr = args.pr_number, "post-merge GitHub sync failed");
            json!({ "error": err.to_string() })
        }
    };

    Ok(json!({
        "merged": true,
        "pull_request": merged,
        "merge_method": args.merge_method,
        "approval": consumed,
        "sync": sync,
    }))
}

async fn post_audit(
    state: &McpState,
    caller: &McpCaller,
    card: &ApprovalRequest,
    body: String,
    source: MessageSource,
) {
    let posted = state
        .store
        .post_message(PostMessage {
            project_slug: card.project_slug.clone(),
            channel: card.channel.clone(),
            author_id: caller.agent_id.clone(),
            author_display: None,
            author_role: Some(caller.role),
            body,
            mentions: Vec::new(),
            source,
            external_ref: None,
        })
        .await;
    if let Err(err) = posted {
        warn!(error = %err, approval = %card.id, "failed to post merge audit message");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn live_pr_must_be_open_ready_and_at_the_approved_head() {
        let ready = PullRequestState {
            repo: "Zane-/bridge".to_string(),
            pr_number: 2,
            open: true,
            merged: false,
            is_draft: false,
            head_sha: SHA.to_uppercase(),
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
}
