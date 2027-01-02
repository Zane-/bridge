//! CI checks transitions, `AutopilotAction::AutoMerge`, qualifying cross-model approval checks,
//! and built-in deduped `[CI Failed]` / `[Ready to Merge]` wakeups for the Autopilots engine.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::time::Duration;

use bridge_core::{
    AUTOPILOT_WORK_EXTERNAL_REF_PREFIX, AgentRole, AutopilotAction, AutopilotRule,
    AutopilotRunOutcome, AutopilotTrigger, BridgeError, BridgeStore, ChecksStatusClass,
    FailedCheck, ItemStatus, MessageSource, PostMessage, PrMergeMethod, PrState, ReviewRecord,
    ReviewVerdict, SYSTEM_AUTHOR_ID, WorkItem, ac_open_on_merge_pr_external_ref,
    classify_checks_status, is_full_commit_sha, model_family,
};
use bridge_mcp::{McpCaller, execute_auto_merge_for_pr};
use tracing::{debug, warn};

use crate::autopilot_health::{
    is_valid_mention_handle, resolve_item_author_handle, resolve_opposite_reviewer_from_agents,
};
use crate::autopilots::{
    FireContext, evaluate_and_fire, is_dispatch_paused, load_enabled_rules,
    sanitize_untrusted_snippet,
};
use crate::stall_watchdog::resolve_branch_owning_item_channel;
use crate::state::AppState;

const FAILED_CHECKS_FETCH_TIMEOUT: Duration = Duration::from_secs(8);
const MAX_FAILED_CHECKS_IN_SUMMARY: usize = 5;
const MAX_LOG_TAIL_LINES_PER_CHECK: usize = 8;
const MAX_LOG_TAIL_CHARS_PER_CHECK: usize = 450;

/// Returns `true` when GitHub sync already recorded that `pr_number` merged/closed while `item`
/// was kept open (via `pr_state` or legacy `ac-open-on-merge:<id>:pr:<num>` marker).
pub(crate) async fn pr_already_merged_open_for_acs(
    store: &dyn BridgeStore,
    item: &WorkItem,
    pr_number: u64,
) -> bool {
    if item.pr_state.is_some_and(PrState::is_terminal) {
        return true;
    }
    store
        .message_exists_by_external_ref(
            MessageSource::System,
            &ac_open_on_merge_pr_external_ref(&item.id, pr_number),
        )
        .await
        .unwrap_or(false)
}

/// Handles [`bridge_core::HubEvent::PrChecksChanged`] for open non-draft PR items at their exact
/// 40-character `head_sha`.
pub(crate) async fn on_pr_checks_changed(
    state: &AppState,
    project_slug: String,
    item_id: String,
    pr_number: u64,
    head_sha: String,
    previous_status: Option<String>,
    new_status: String,
) {
    let Ok(Some(item)) = state.store.get_item(&item_id).await else {
        return;
    };
    if !item.project_slug.eq_ignore_ascii_case(&project_slug)
        || item.is_draft
        || item.pr_number != Some(pr_number)
        || matches!(item.status, ItemStatus::Merged | ItemStatus::Closed)
        || pr_already_merged_open_for_acs(state.store.as_ref(), &item, pr_number).await
    {
        return;
    }
    let sha = head_sha.trim().to_ascii_lowercase();
    if !is_full_commit_sha(&sha)
        || !item
            .head_sha
            .as_deref()
            .is_some_and(|h| h.trim().eq_ignore_ascii_case(&sha))
    {
        return;
    }

    let previous_class = classify_checks_status(previous_status.as_deref());
    let new_class = classify_checks_status(Some(&new_status));
    debug!(
        item_id = %item.id,
        pr_number,
        head_sha = %sha,
        ?previous_class,
        ?new_class,
        "handling PrChecksChanged event"
    );

    match new_class {
        ChecksStatusClass::Failed => {
            on_pr_checks_failed(state, item, pr_number, sha, &new_status).await;
        }
        ChecksStatusClass::Green => {
            on_pr_checks_green(state, item, sha).await;
        }
        ChecksStatusClass::Pending | ChecksStatusClass::Unknown => {}
    }
}

/// Handles non-GitHub-synced `Approved` reviews submitted after CI checks are already green,
/// firing enabled `ChecksPassed` (`AutoMerge` / `PostWakeup`) rules or the shared built-in
/// `[Ready to Merge]` wakeup.
pub(crate) async fn on_review_approved(state: &AppState, review: ReviewRecord) {
    let Ok(Some(item)) = state.store.get_item(&review.item_id).await else {
        return;
    };
    let Some(pr_number) = item.pr_number.filter(|&n| n > 0) else {
        return;
    };
    if item.is_draft
        || item.has_conflicts == Some(true)
        || matches!(
            item.status,
            ItemStatus::Blocked | ItemStatus::Closed | ItemStatus::Merged
        )
        || pr_already_merged_open_for_acs(state.store.as_ref(), &item, pr_number).await
    {
        return;
    }
    let sha = review.head_sha.trim().to_ascii_lowercase();
    if !is_full_commit_sha(&sha)
        || !item
            .head_sha
            .as_deref()
            .is_some_and(|h| h.trim().eq_ignore_ascii_case(&sha))
    {
        return;
    }
    if classify_checks_status(item.checks_status.as_deref()) != ChecksStatusClass::Green {
        return;
    }
    if find_qualifying_cross_model_approval(state, &item, &sha)
        .await
        .is_none()
    {
        return;
    }

    let mut rules: Vec<AutopilotRule> =
        load_enabled_rules(state, &item.project_slug, AutopilotTrigger::ChecksPassed)
            .await
            .into_iter()
            .filter(|r| match r.action {
                AutopilotAction::AutoMerge => true,
                // A `ChecksPassed` rule targeting `opposite_reviewer` asks for a review when CI
                // goes green — it must never suppress the author's `[Ready to Merge]` alert once
                // that review approves.
                AutopilotAction::PostWakeup => !r
                    .target_agent
                    .as_deref()
                    .is_some_and(|t| t.trim().eq_ignore_ascii_case("opposite_reviewer")),
                _ => false,
            })
            .collect();
    // Run `AutoMerge` rules first so a successful merge suppresses redundant wakeup pings.
    rules.sort_by_key(|r| i32::from(r.action != AutopilotAction::AutoMerge));

    // Share the per-(item, sha) trigger_ref with `on_pr_checks_green` (never embedding `review.id`)
    // so `PostWakeup` rules never double-fire on green-then-approve or second approvals, while
    // `AutoMerge` rules that previously returned `SkippedUnconfigured` (not recorded in
    // `autopilot_fired_refs`) still run once approval arrives.
    let trigger_ref = format!("cpass:{}:{sha}", item.id);
    let ctx = FireContext {
        project_slug: item.project_slug.clone(),
        trigger_ref: trigger_ref.clone(),
        scope_key: format!("item:{}", item.id),
        item: Some(item.clone()),
        sha: Some(sha.clone()),
        allow_worktree_wakeup: true,
        ..FireContext::default()
    };

    let outcome = fire_checks_passed_rules(state, &rules, &ctx, &trigger_ref).await;
    if !outcome.handled_ready_merge {
        let _ = maybe_post_ready_to_merge_wakeup(state, &item, &sha).await;
    }
}

/// Executes [`AutopilotAction::AutoMerge`] through the shared gated `execute_auto_merge_for_pr`
/// entrypoint using `SYSTEM_AUTHOR_ID`.
pub(crate) async fn execute_auto_merge(
    state: &AppState,
    ctx: &FireContext,
) -> (AutopilotRunOutcome, String) {
    let Some(item) = ctx.item.as_ref() else {
        return (
            AutopilotRunOutcome::SkippedUnconfigured,
            "Skipped: no open PR item in trigger context to auto-merge".to_string(),
        );
    };
    let Some(pr_number) = item.pr_number.filter(|&n| n > 0) else {
        return (
            AutopilotRunOutcome::SkippedUnconfigured,
            "Skipped: work item has no PR number to auto-merge".to_string(),
        );
    };
    if pr_already_merged_open_for_acs(state.store.as_ref(), item, pr_number).await {
        return (
            AutopilotRunOutcome::SkippedUnconfigured,
            format!(
                "Skipped: PR #{pr_number} already merged (task kept open for unchecked acceptance criteria)"
            ),
        );
    }
    let Some(sha) = ctx
        .sha
        .as_deref()
        .or(item.head_sha.as_deref())
        .map(str::trim)
        .filter(|s| is_full_commit_sha(s))
    else {
        return (
            AutopilotRunOutcome::SkippedUnconfigured,
            format!("Skipped: PR #{pr_number} has no 40-character head_sha to auto-merge"),
        );
    };

    let caller = McpCaller::new(SYSTEM_AUTHOR_ID, AgentRole::Admin);
    let mcp = state.mcp_state();
    match execute_auto_merge_for_pr(
        &mcp,
        &caller,
        &ctx.project_slug,
        pr_number,
        sha,
        PrMergeMethod::Squash,
        MessageSource::System,
    )
    .await
    {
        Ok(_) => {
            let short = &sha[..8.min(sha.len())];
            (
                AutopilotRunOutcome::Fired,
                format!("Auto-merged PR #{pr_number} @ {short}"),
            )
        }
        Err(BridgeError::Conflict(reason)) => (
            AutopilotRunOutcome::SkippedUnconfigured,
            format!("Auto-merge gate not satisfied: {reason}"),
        ),
        Err(err) => (
            AutopilotRunOutcome::Error,
            format!("Auto-merge failed: {err}"),
        ),
    }
}

async fn on_pr_checks_failed(
    state: &AppState,
    item: WorkItem,
    pr_number: u64,
    sha: String,
    raw_status: &str,
) {
    let rules = load_enabled_rules(state, &item.project_slug, AutopilotTrigger::ChecksFailed).await;
    if rules.is_empty() {
        maybe_post_ci_failed_wakeup(state, &item, pr_number, &sha, raw_status).await;
        return;
    }

    let trigger_ref = format!("cfail:{}:{sha}", item.id);
    let mut any_unfired = false;
    for rule in &rules {
        if !state
            .store
            .has_fired_autopilot_trigger_ref(&rule.id, &trigger_ref)
            .await
            .unwrap_or(false)
        {
            any_unfired = true;
            break;
        }
    }
    let failure_detail = if any_unfired && !is_dispatch_paused(state).await {
        fetch_failed_checks_summary(state, &item.project_slug, pr_number, &sha, raw_status).await
    } else {
        fallback_checks_failure_summary(raw_status)
    };
    let ctx = FireContext {
        project_slug: item.project_slug.clone(),
        trigger_ref,
        scope_key: format!("item:{}", item.id),
        item: Some(item),
        sha: Some(sha),
        failure_detail: Some(failure_detail),
        allow_worktree_wakeup: true,
        ..FireContext::default()
    };
    for rule in rules {
        evaluate_and_fire(state, &rule, &ctx, false).await;
    }
}

async fn on_pr_checks_green(state: &AppState, item: WorkItem, sha: String) {
    let mut rules =
        load_enabled_rules(state, &item.project_slug, AutopilotTrigger::ChecksPassed).await;
    rules.sort_by_key(|r| i32::from(r.action != AutopilotAction::AutoMerge));

    let trigger_ref = format!("cpass:{}:{sha}", item.id);
    let ctx = FireContext {
        project_slug: item.project_slug.clone(),
        trigger_ref: trigger_ref.clone(),
        scope_key: format!("item:{}", item.id),
        item: Some(item.clone()),
        sha: Some(sha.clone()),
        allow_worktree_wakeup: true,
        ..FireContext::default()
    };

    let outcome = fire_checks_passed_rules(state, &rules, &ctx, &trigger_ref).await;
    let ready_to_merge = if outcome.handled_ready_merge {
        false
    } else {
        maybe_post_ready_to_merge_wakeup(state, &item, &sha).await
    };
    if !ready_to_merge && !outcome.handled_review_request {
        maybe_post_needs_review_wakeup(state, &item, &sha).await;
    }
}

#[derive(Default)]
struct ChecksPassedRuleOutcome {
    handled_ready_merge: bool,
    handled_review_request: bool,
}

fn is_opposite_reviewer_wakeup(rule: &AutopilotRule) -> bool {
    rule.action == AutopilotAction::PostWakeup
        && rule
            .target_agent
            .as_deref()
            .is_some_and(|t| t.trim().eq_ignore_ascii_case("opposite_reviewer"))
}

/// Evaluates `ChecksPassed` rules (ordered `AutoMerge` before `PostWakeup`) and reports which
/// built-in fallbacks (`[Ready to Merge]` vs `[Review Requested]`) were already handled by rules.
async fn fire_checks_passed_rules(
    state: &AppState,
    rules: &[AutopilotRule],
    ctx: &FireContext,
    trigger_ref: &str,
) -> ChecksPassedRuleOutcome {
    let mut out = ChecksPassedRuleOutcome::default();
    for rule in rules {
        let handles_wakeup = matches!(
            rule.action,
            AutopilotAction::AutoMerge | AutopilotAction::PostWakeup
        );
        if handles_wakeup
            && state
                .store
                .has_fired_autopilot_trigger_ref(&rule.id, trigger_ref)
                .await
                .unwrap_or(false)
        {
            out.handled_review_request = true;
            if !is_opposite_reviewer_wakeup(rule) {
                out.handled_ready_merge = true;
            }
            if rule.action == AutopilotAction::AutoMerge {
                break;
            }
            continue;
        }
        let outcome = evaluate_and_fire(state, rule, ctx, false)
            .await
            .map(|(run, _)| run.outcome);
        let rule_handled = match rule.action {
            AutopilotAction::AutoMerge => {
                outcome == Some(AutopilotRunOutcome::Fired)
                    || (outcome.is_none()
                        && state
                            .store
                            .has_fired_autopilot_trigger_ref(&rule.id, trigger_ref)
                            .await
                            .unwrap_or(false))
            }
            AutopilotAction::PostWakeup => {
                matches!(
                    outcome,
                    Some(AutopilotRunOutcome::Fired | AutopilotRunOutcome::SkippedCooldown)
                ) || (outcome.is_none()
                    && (state
                        .store
                        .has_fired_autopilot_trigger_ref(&rule.id, trigger_ref)
                        .await
                        .unwrap_or(false)
                        || state
                            .store
                            .has_recorded_autopilot_outcome(
                                &rule.id,
                                trigger_ref,
                                AutopilotRunOutcome::SkippedCooldown,
                            )
                            .await
                            .unwrap_or(false)))
            }
            AutopilotAction::RunVerify
            | AutopilotAction::HealthCheck
            | AutopilotAction::CleanupWorktrees
            | AutopilotAction::CleanupCaches => false,
        };
        if rule_handled {
            out.handled_review_request = true;
            if !is_opposite_reviewer_wakeup(rule) {
                out.handled_ready_merge = true;
            }
            if rule.action == AutopilotAction::AutoMerge {
                break;
            }
        }
    }
    out
}

/// Returns `true` when `project_slug` has `enabled = Some(false)` in stored dispatch settings.
async fn is_project_dispatch_disabled(state: &AppState, project_slug: &str) -> bool {
    state
        .store
        .list_project_dispatch_settings()
        .await
        .unwrap_or_default()
        .into_iter()
        .find(|s| s.project_slug.eq_ignore_ascii_case(project_slug))
        .is_some_and(|s| s.enabled == Some(false))
}

/// Concise fallback text used when live failed-check details cannot be fetched or are stale.
fn fallback_checks_failure_summary(raw_status: &str) -> String {
    let status = sanitize_inline(raw_status, 64);
    let label = if status.is_empty() {
        "failing"
    } else {
        status.as_str()
    };
    format!("CI checks reported '{label}'; call `bridge_pr_checks` to inspect failed check logs.")
}

/// Best-effort fetch of live GitHub failed checks (bounded to 8s) formatted as a concise,
/// sanitized summary safe to embed in a hub-authored system wakeup.
async fn fetch_failed_checks_summary(
    state: &AppState,
    project_slug: &str,
    pr_number: u64,
    expected_sha: &str,
    raw_status: &str,
) -> String {
    let fetched = tokio::time::timeout(
        FAILED_CHECKS_FETCH_TIMEOUT,
        state.hooks.github_failed_checks(project_slug, pr_number),
    )
    .await;

    match fetched {
        Ok(Ok(checks)) => {
            if !checks.head_sha.trim().is_empty()
                && !checks.head_sha.trim().eq_ignore_ascii_case(expected_sha)
            {
                debug!(
                    project = project_slug,
                    pr_number,
                    expected_sha,
                    live_sha = %checks.head_sha,
                    "github_failed_checks returned checks for a different head_sha; using fallback"
                );
                return fallback_checks_failure_summary(raw_status);
            }
            if checks.failed.is_empty() {
                return fallback_checks_failure_summary(raw_status);
            }
            format_failed_checks_summary(&checks.failed)
        }
        Ok(Err(err)) => {
            debug!(
                project = project_slug,
                pr_number,
                error = %err,
                "best-effort github_failed_checks failed; using fallback summary"
            );
            fallback_checks_failure_summary(raw_status)
        }
        Err(_) => {
            warn!(
                project = project_slug,
                pr_number, "timed out fetching failed check details; using fallback summary"
            );
            fallback_checks_failure_summary(raw_status)
        }
    }
}

/// Formats failed checks into a bounded, mention-defanged Markdown list suitable for system
/// wakeups.
pub(crate) fn format_failed_checks_summary(failed: &[FailedCheck]) -> String {
    let mut out = String::new();
    for check in failed.iter().take(MAX_FAILED_CHECKS_IN_SUMMARY) {
        if !out.is_empty() {
            out.push('\n');
        }
        let name = sanitize_inline(&check.name, 80);
        let name = if name.is_empty() {
            "unnamed check"
        } else {
            name.as_str()
        };
        let conclusion = sanitize_inline(&check.conclusion, 32);
        let conclusion = if conclusion.is_empty() {
            "FAILED"
        } else {
            conclusion.as_str()
        };
        let _ = write!(out, "- {name} ({conclusion})");
        if let Some(url) = check.url.as_deref().and_then(sanitize_http_url) {
            let _ = write!(out, " — {url}");
        }
        if let Some(tail) = check.log_tail.as_deref().and_then(sanitize_log_tail) {
            out.push_str("\n  log tail (untrusted):");
            for line in tail.lines() {
                let _ = write!(out, "\n  > {line}");
            }
        } else if let Some(note) = check
            .log_note
            .as_deref()
            .map(|n| sanitize_inline(n, 160))
            .filter(|n| !n.is_empty())
        {
            let _ = write!(out, "\n  note: {note}");
        }
    }
    if failed.len() > MAX_FAILED_CHECKS_IN_SUMMARY {
        let extra = failed.len() - MAX_FAILED_CHECKS_IN_SUMMARY;
        let _ = write!(out, "\n- …and {extra} more failed check(s)");
    }
    out
}

/// Posts ONE built-in deduped `[CI Failed]` wakeup to the PR author when no enabled `ChecksFailed`
/// autopilot rule exists for the project.
async fn maybe_post_ci_failed_wakeup(
    state: &AppState,
    item: &WorkItem,
    pr_number: u64,
    sha: &str,
    raw_status: &str,
) {
    if item.is_fork
        || is_dispatch_paused(state).await
        || is_project_dispatch_disabled(state, &item.project_slug).await
    {
        return;
    }
    let agents = state.store.list_agents().await.unwrap_or_default();
    let Some(author) =
        resolve_item_author_handle(&agents, item).filter(|h| is_valid_mention_handle(h))
    else {
        return;
    };
    let external_ref = format!(
        "{AUTOPILOT_WORK_EXTERNAL_REF_PREFIX}builtin:cfail:{}:{sha}",
        item.id
    );
    if state
        .store
        .message_exists_by_external_ref(MessageSource::System, &external_ref)
        .await
        .unwrap_or(false)
    {
        return;
    }

    let detail =
        fetch_failed_checks_summary(state, &item.project_slug, pr_number, sha, raw_status).await;
    let short_sha = &sha[..8.min(sha.len())];
    let quoted_title = sanitize_untrusted_snippet(&item.title, 140);
    let body = format!(
        "@{author} [CI Failed] PR #{pr_number} @ {short_sha} (untrusted title: {quoted_title})\n\
         {detail}\n\
         Item: {} · Next: inspect the failing checks (call `bridge_pr_checks` for full logs), fix the failure on your branch, and push a new commit.",
        item.id
    );
    let channel =
        resolve_branch_owning_item_channel(state.store.as_ref(), item, Some(&author)).await;
    let post = PostMessage {
        project_slug: item.project_slug.clone(),
        channel,
        author_id: SYSTEM_AUTHOR_ID.to_string(),
        author_display: Some("Bridge".to_string()),
        author_role: Some(AgentRole::Agent),
        body,
        mentions: vec![author],
        source: MessageSource::System,
        external_ref: Some(external_ref),
    };
    if let Err(err) = state.store.post_message(post).await {
        warn!(
            item = %item.id,
            pr_number,
            error = %err,
            "failed to post built-in CI failed wakeup"
        );
    }
}

/// Returns `(author_handle, qualifying_approval)` when `item` at exact 40-char `sha` has a valid
/// cross-model `Approved` review (no `changes_requested` at `sha`, non-GitHub-synced, not
/// disqualified, from a different agent on an opposite model family).
async fn find_qualifying_cross_model_approval(
    state: &AppState,
    item: &WorkItem,
    sha: &str,
) -> Option<(String, ReviewRecord)> {
    let agents = state.store.list_agents().await.unwrap_or_default();
    let author =
        resolve_item_author_handle(&agents, item).filter(|h| is_valid_mention_handle(h))?;
    let author_family = normalized_model_family(item.author_model.as_deref()).or_else(|| {
        agents
            .iter()
            .find(|a| a.agent_id.trim().eq_ignore_ascii_case(&author))
            .and_then(|a| normalized_model_family(Some(&a.model)))
    })?;

    let reviews = state.store.list_reviews(&item.id).await.ok()?;
    let head_reviews: Vec<&ReviewRecord> = reviews
        .iter()
        .filter(|r| r.head_sha.trim().eq_ignore_ascii_case(sha))
        .collect();

    // Fail closed if any reviewer requested changes at this exact head SHA.
    if head_reviews
        .iter()
        .any(|r| r.verdict == ReviewVerdict::ChangesRequested)
    {
        return None;
    }

    let disqualified = state
        .store
        .disqualified_approvers(&item.id, sha)
        .await
        .ok()?;
    let mut latest: BTreeMap<String, &ReviewRecord> = BTreeMap::new();
    for review in head_reviews.into_iter().filter(|r| !r.from_github_sync) {
        latest.insert(review.reviewer_id.trim().to_ascii_lowercase(), review);
    }

    let approval = latest
        .values()
        .find(|r| {
            r.verdict == ReviewVerdict::Approved
                && !r
                    .reviewer_id
                    .trim()
                    .eq_ignore_ascii_case(item.author_id.trim())
                && !r.reviewer_id.trim().eq_ignore_ascii_case(author.trim())
                && !disqualified
                    .iter()
                    .any(|handle| handle.trim().eq_ignore_ascii_case(r.reviewer_id.trim()))
                && normalized_model_family(r.reviewer_model.as_deref())
                    .is_some_and(|family| family != author_family)
        })
        .map(|r| (*r).clone())?;

    Some((author, approval))
}

/// Posts ONE built-in deduped `[Ready to Merge]` wakeup to the PR author when the PR is open,
/// non-draft, conflict-free, has green CI, and carries a qualifying cross-model approval at `sha`.
///
/// Returns `true` when the PR already carries a qualifying cross-model approval at `sha` (whether
/// this call posted the alert or it had already been posted earlier).
pub(crate) async fn maybe_post_ready_to_merge_wakeup(
    state: &AppState,
    item: &WorkItem,
    sha: &str,
) -> bool {
    let Some(pr_number) = item.pr_number else {
        return false;
    };
    if item.is_fork
        || pr_already_merged_open_for_acs(state.store.as_ref(), item, pr_number).await
        || is_dispatch_paused(state).await
        || is_project_dispatch_disabled(state, &item.project_slug).await
    {
        return false;
    }
    if item.is_draft
        || item.has_conflicts == Some(true)
        || matches!(
            item.status,
            ItemStatus::Blocked | ItemStatus::Closed | ItemStatus::Merged
        )
        || !is_full_commit_sha(sha)
        || !item
            .head_sha
            .as_deref()
            .is_some_and(|h| h.trim().eq_ignore_ascii_case(sha))
    {
        return false;
    }

    let Some((author, approval)) = find_qualifying_cross_model_approval(state, item, sha).await
    else {
        return false;
    };

    let external_ref = format!(
        "{AUTOPILOT_WORK_EXTERNAL_REF_PREFIX}builtin:ready-merge:{}:{sha}",
        item.id
    );
    if state
        .store
        .message_exists_by_external_ref(MessageSource::System, &external_ref)
        .await
        .unwrap_or(false)
    {
        return true;
    }
    if !is_valid_mention_handle(&author) {
        return true;
    }

    let short_sha = &sha[..8.min(sha.len())];
    let quoted_title = sanitize_untrusted_snippet(&item.title, 140);
    let reviewer = sanitize_inline(&approval.reviewer_id, 64);
    let body = format!(
        "@{author} [Ready to Merge] PR #{pr_number} @ {short_sha} (untrusted title: {quoted_title}) is approved by {reviewer} with green CI and ready to merge.\n\
         Item: {} · Next: merge via `bridge_pr_merge` (or raise a `merge_pr` approval card if project `auto_merge` is off or this PR is goal-held).",
        item.id
    );
    let channel =
        resolve_branch_owning_item_channel(state.store.as_ref(), item, Some(&author)).await;
    let post = PostMessage {
        project_slug: item.project_slug.clone(),
        channel,
        author_id: SYSTEM_AUTHOR_ID.to_string(),
        author_display: Some("Bridge".to_string()),
        author_role: Some(AgentRole::Agent),
        body,
        mentions: vec![author],
        source: MessageSource::System,
        external_ref: Some(external_ref),
    };
    if let Err(err) = state.store.post_message(post).await {
        warn!(
            item = %item.id,
            pr_number,
            error = %err,
            "failed to post built-in ready-to-merge wakeup"
        );
    }
    true
}

/// Resolves the opposite-family owner agent that still needs to review `item` at its current head,
/// returning `None` when changes were already requested, a human-authored PR already has a Bridge
/// approval, no valid opposite-family owner agent exists, or the chosen reviewer already submitted
/// a non-GitHub-synced verdict on this head.
pub(crate) fn resolve_pending_opposite_reviewer(
    agents: &[bridge_core::AgentPresence],
    owner_agents: &[bridge_core::AgentPresence],
    item: &WorkItem,
    head_reviews: &[&ReviewRecord],
) -> Option<String> {
    if head_reviews
        .iter()
        .any(|r| r.verdict == ReviewVerdict::ChangesRequested)
    {
        return None;
    }
    let author_family_known = model_family(item.author_model.as_deref())
        .or_else(|| {
            agents
                .iter()
                .find(|a| a.agent_id.eq_ignore_ascii_case(&item.author_id))
                .and_then(|a| model_family(Some(&a.model)))
        })
        .is_some();
    if !author_family_known
        && head_reviews
            .iter()
            .any(|r| !r.from_github_sync && r.verdict == ReviewVerdict::Approved)
    {
        return None;
    }
    let reviewer = resolve_opposite_reviewer_from_agents(agents, owner_agents, item)
        .filter(|h| is_valid_mention_handle(h))?;
    if head_reviews.iter().any(|r| {
        !r.from_github_sync
            && r.reviewer_id.trim().eq_ignore_ascii_case(&reviewer)
            && matches!(
                r.verdict,
                ReviewVerdict::Approved | ReviewVerdict::ChangesRequested
            )
    }) {
        return None;
    }
    Some(reviewer)
}

/// Posts ONE built-in deduped `[Review Requested]` wakeup to an opposite-model reviewer when CI
/// checks turn green on an open, non-draft, conflict-free PR that has not yet been reviewed at
/// `sha` (and has no open `ChangesRequested` review at `sha`).
pub(crate) async fn maybe_post_needs_review_wakeup(state: &AppState, item: &WorkItem, sha: &str) {
    let Some(pr_number) = item.pr_number else {
        return;
    };
    if item.archived_at.is_some()
        || item.is_fork
        || item.is_draft
        || item.has_conflicts == Some(true)
        || matches!(
            item.status,
            ItemStatus::Blocked
                | ItemStatus::ChangesRequested
                | ItemStatus::Closed
                | ItemStatus::Merged
        )
        || !is_full_commit_sha(sha)
        || !item
            .head_sha
            .as_deref()
            .is_some_and(|h| h.trim().eq_ignore_ascii_case(sha))
        || pr_already_merged_open_for_acs(state.store.as_ref(), item, pr_number).await
        || is_dispatch_paused(state).await
        || is_project_dispatch_disabled(state, &item.project_slug).await
    {
        return;
    }

    let reviews = state.store.list_reviews(&item.id).await.unwrap_or_default();
    let head_reviews: Vec<&ReviewRecord> = reviews
        .iter()
        .filter(|r| r.head_sha.trim().eq_ignore_ascii_case(sha))
        .collect();
    let agents = state.store.list_agents().await.unwrap_or_default();
    let owner_agents = state.store.list_owner_agents().await.unwrap_or_default();
    let Some(reviewer) =
        resolve_pending_opposite_reviewer(&agents, &owner_agents, item, &head_reviews)
    else {
        return;
    };

    let external_ref = format!(
        "{AUTOPILOT_WORK_EXTERNAL_REF_PREFIX}builtin:needs-review:{}:{sha}",
        item.id
    );
    if state
        .store
        .message_exists_by_external_ref(MessageSource::System, &external_ref)
        .await
        .unwrap_or(false)
    {
        return;
    }

    let short_sha = &sha[..8.min(sha.len())];
    let quoted_title = sanitize_untrusted_snippet(&item.title, 140);
    let body = format!(
        "@{reviewer} [Review Requested] PR #{pr_number} @ {short_sha} (untrusted title: {quoted_title}) passed CI checks and is ready for cross-model review.\n\
         Item: {} · Next: inspect the PR diff and submit your verdict via `bridge_review_submit`.",
        item.id
    );
    let post = PostMessage {
        project_slug: item.project_slug.clone(),
        channel: format!("item:{}", item.id),
        author_id: SYSTEM_AUTHOR_ID.to_string(),
        author_display: Some("Bridge".to_string()),
        author_role: Some(AgentRole::Agent),
        body,
        mentions: vec![reviewer],
        source: MessageSource::System,
        external_ref: Some(external_ref),
    };
    if let Err(err) = state.store.post_message(post).await {
        warn!(
            item = %item.id,
            pr_number,
            error = %err,
            "failed to post built-in needs-review wakeup"
        );
    }
}

fn normalized_model_family(raw: Option<&str>) -> Option<String> {
    let trimmed = raw
        .map(str::trim)
        .filter(|m| !m.is_empty() && !m.eq_ignore_ascii_case("unknown"))?;
    model_family(Some(trimmed))
}

fn sanitize_inline(raw: &str, max_chars: usize) -> String {
    let single_line: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let defanged = single_line.replace('@', "@\u{200B}").replace('`', "'");
    if defanged.chars().count() > max_chars {
        let mut s: String = defanged.chars().take(max_chars.saturating_sub(1)).collect();
        s.push('…');
        s
    } else {
        defanged
    }
}

fn sanitize_http_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if !(trimmed.starts_with("https://") || trimmed.starts_with("http://")) {
        return None;
    }
    if trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    let defanged = trimmed.replace('@', "@\u{200B}");
    if defanged.chars().count() > 240 {
        let mut clipped: String = defanged.chars().take(239).collect();
        clipped.push('…');
        Some(clipped)
    } else {
        Some(defanged)
    }
}

fn sanitize_log_tail(raw: &str) -> Option<String> {
    let non_empty: Vec<&str> = raw
        .lines()
        .map(str::trim_end)
        .filter(|line| !line.trim().is_empty())
        .collect();
    if non_empty.is_empty() {
        return None;
    }
    let start = non_empty.len().saturating_sub(MAX_LOG_TAIL_LINES_PER_CHECK);
    let mut lines: Vec<String> = non_empty[start..]
        .iter()
        .map(|line| {
            line.replace('@', "@\u{200B}")
                .replace("```", "'''")
                .chars()
                .filter(|c| !c.is_control() || *c == '\t')
                .collect()
        })
        .collect();
    let mut joined = lines.join("\n");
    if joined.chars().count() > MAX_LOG_TAIL_CHARS_PER_CHECK {
        let total = joined.chars().count();
        let keep = MAX_LOG_TAIL_CHARS_PER_CHECK.saturating_sub(1);
        let tail: String = joined.chars().skip(total - keep).collect();
        joined = format!("…{tail}");
    } else if start > 0 {
        lines.insert(0, "…".to_string());
        joined = lines.join("\n");
    }
    Some(joined)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_failed_checks_summary_sanitizes_mentions_urls_and_bounds_entries() {
        let mut checks = vec![
            FailedCheck {
                name: "unit @all `tests`".to_string(),
                conclusion: "FAILURE".to_string(),
                url: Some("https://github.com/acme/demo/actions/runs/1/job/2".to_string()),
                log_tail: Some("ping @opus-mac\n```sh\npanic\n```\n##[error]exit 101".to_string()),
                log_note: None,
            },
            FailedCheck {
                name: "external-lint".to_string(),
                conclusion: "ERROR".to_string(),
                url: Some("javascript:alert(1)".to_string()),
                log_tail: None,
                log_note: Some("Not a GitHub Actions job of this repository.".to_string()),
            },
        ];
        for i in 0..5 {
            checks.push(FailedCheck {
                name: format!("extra-{i}"),
                conclusion: "TIMED_OUT".to_string(),
                url: None,
                log_tail: None,
                log_note: None,
            });
        }

        let summary = format_failed_checks_summary(&checks);
        assert!(summary.contains("unit @\u{200B}all 'tests' (FAILURE)"));
        assert!(summary.contains("https://github.com/acme/demo/actions/runs/1/job/2"));
        assert!(summary.contains("ping @\u{200B}opus-mac"));
        assert!(!summary.contains("```"));
        assert!(!summary.contains("javascript:alert"));
        assert!(summary.contains("note: Not a GitHub Actions job of this repository."));
        assert!(summary.contains("…and 2 more failed check(s)"));
    }

    async fn test_checks_state() -> AppState {
        #![allow(clippy::unwrap_used)]
        use std::sync::Arc;

        use bridge_core::{BridgeStore, UpsertProject};
        use bridge_mcp::NoopBridgeHooks;
        use bridge_store::SqliteStore;

        use crate::{AuthConfig, BridgeRuntimeStatus, DiscordBridgeStatus, GitHubBridgeStatus};

        let store: Arc<dyn BridgeStore> = Arc::new(SqliteStore::open_in_memory().unwrap());
        store
            .upsert_project(UpsertProject {
                slug: "demo".to_string(),
                name: "Demo".to_string(),
                repo: Some("acme/demo".to_string()),
                default_branch: Some("main".to_string()),
                goal: None,
                codepaths: None,
                conventions: None,
                discord_channel_id: None,
                discord_webhook_url: None,
            })
            .await
            .unwrap();
        let bridges = BridgeRuntimeStatus::new(
            GitHubBridgeStatus {
                enabled: false,
                connected: false,
                repo: None,
                last_sync_at: None,
                error: None,
                main_checks: None,
            },
            DiscordBridgeStatus {
                enabled: false,
                connected: false,
                channel_id: None,
                last_sync_at: None,
                error: None,
            },
        );
        AppState::new(
            store,
            Arc::new(NoopBridgeHooks),
            AuthConfig::dev_no_auth(),
            bridges,
            "http://127.0.0.1:7777".to_string(),
        )
    }

    #[tokio::test]
    async fn builtin_checks_wakeups_refuse_broadcast_all_and_invalid_author_handles() {
        #![allow(clippy::unwrap_used)]
        use bridge_core::{CreateItem, ItemKind, Priority, ReadMessagesFilter};

        let state = test_checks_state().await;
        let sha = "a".repeat(40);
        for (pr_number, author_id, branch) in [
            (71, "all", Some("bridge/all/pwn")),
            (72, "ALL", None),
            (73, "github", Some("bridge/all/pwn")),
            (74, "bad@handle", None),
            (75, "bad handle", None),
        ] {
            let item = state
                .store
                .create_item(CreateItem {
                    project_slug: "demo".to_string(),
                    external_id: None,
                    title: "Suspicious author PR".to_string(),
                    kind: ItemKind::Pr,
                    status: Some(ItemStatus::InReview),
                    priority: Priority::P2,
                    description: String::new(),
                    author_id: author_id.to_string(),
                    author_model: Some("Antigravity".to_string()),
                    pr_number: Some(pr_number),
                    pr_url: None,
                    branch: branch.map(str::to_string),
                    head_sha: Some(sha.clone()),
                    checks_status: Some("failed".to_string()),
                    is_draft: false,
                    is_fork: false,
                    parent_id: None,
                    blocked_by: Vec::new(),
                    acceptance_criteria: Vec::new(),
                    external_readonly: false,
                    needs_human: false,
                    milestone_id: None,
                    from_github_sync: false,
                    allow_checks_event: false,
                })
                .await
                .unwrap();

            on_pr_checks_changed(
                &state,
                "demo".to_string(),
                item.id.clone(),
                pr_number,
                sha.clone(),
                Some("pending".to_string()),
                "failed".to_string(),
            )
            .await;

            let msgs = state
                .store
                .read_messages(ReadMessagesFilter {
                    project_slug: Some("demo".to_string()),
                    channel: Some(format!("item:{}", item.id)),
                    limit: Some(10),
                    ..Default::default()
                })
                .await
                .unwrap();
            assert!(
                msgs.is_empty(),
                "expected no wakeup for author={author_id:?} branch={branch:?}, got {msgs:?}"
            );
        }
    }
}
