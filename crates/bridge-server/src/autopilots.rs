//! Background event-driven & scheduled Autopilots engine (`0d9b23ef`).
//!
//! Subscribes to live [`HubEvent`] notifications and runs a periodic schedule tick, evaluating
//! admin-defined [`AutopilotRule`] entries while strictly honoring:
//! - global `dispatch_control.paused` kill switch;
//! - per-rule cooldowns and `(rule_id, trigger_ref)` deduplication;
//! - safe action boundaries: only `run_verify` (hub verification suites) and `post_wakeup`
//!   (`MessageSource::System` authored by `SYSTEM_AUTHOR_ID` = `"bridge"`, routed read-only by
//!   `bridge-dispatch`). Autopilots never call `bridge_pr_merge`.

use std::time::Duration;

use bridge_core::{
    AUTOPILOT_EXTERNAL_REF_PREFIX, AUTOPILOT_WORK_EXTERNAL_REF_PREFIX, AgentRole, AutopilotAction,
    AutopilotRule, AutopilotRun, AutopilotRunOutcome, AutopilotTrigger, BridgeError, BridgeResult,
    HubEvent, ItemFilter, ItemKind, ItemStatus, MessageSource, PostMessage, RecordAutopilotRun,
    ReviewRecord, ReviewVerdict, SYSTEM_AUTHOR_ID, VerificationFilter, VerificationRun,
    VerificationState, VerifySuite, WorkItem, all_required_suites_passed_for_sha,
    is_full_commit_sha, now_utc, parse_timestamp, render_autopilot_prompt,
};
use bridge_mcp::{VerifyRequest, start_verifications};
use tokio::sync::{broadcast, watch};
use tracing::{debug, warn};

use crate::autopilot_health::{
    execute_health_check, resolve_item_author_handle, resolve_opposite_reviewer_from_agents,
};
use crate::state::AppState;

const SCHEDULE_TICK_INTERVAL: Duration = Duration::from_secs(30);

/// Context extracted from a triggering event (or manual test-fire) used to render prompts and
/// execute an [`AutopilotAction`].
#[derive(Debug, Clone, Default)]
struct FireContext {
    project_slug: String,
    trigger_ref: String,
    scope_key: String,
    item: Option<WorkItem>,
    sha: Option<String>,
    suite: Option<String>,
    failure_detail: Option<String>,
    review_summary: Option<String>,
    /// True only for internal hub work triggers (authenticated Bridge `changes_requested` or
    /// hub-executed `verification_failed`, or admin manual trigger of those rules) so
    /// `execute_post_wakeup` tags them with `autopilot-work:` instead of read-only `autopilot:`.
    allow_worktree_wakeup: bool,
}

/// Runs the background Autopilots worker until `shutdown_rx` signals `true`.
pub async fn run_autopilot_worker(state: AppState, mut shutdown_rx: watch::Receiver<bool>) {
    let mut rx = state.store.subscribe();
    let mut tick = tokio::time::interval(SCHEDULE_TICK_INTERVAL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // Skip immediate tick so startup stays quiet until the first interval elapses.
    tick.tick().await;

    loop {
        tokio::select! {
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    break;
                }
            }
            event = rx.recv() => {
                match event {
                    Ok(ev) => {
                        handle_hub_event(&state, ev).await;
                    }
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        warn!(skipped, "autopilot worker lagged on hub event stream");
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            _ = tick.tick() => {
                run_due_schedules(&state).await;
            }
        }
    }
}

/// Evaluates a single [`HubEvent`] against matching enabled autopilot rules.
pub(crate) async fn handle_hub_event(state: &AppState, event: HubEvent) {
    match event {
        HubEvent::ItemUpdated(item) => {
            on_item_updated(state, item).await;
        }
        HubEvent::VerificationUpdated(run) => {
            on_verification_updated(state, run).await;
        }
        HubEvent::ReviewSubmitted(review) => {
            on_review_submitted(state, review).await;
        }
        _ => {}
    }
}

async fn on_item_updated(state: &AppState, item: WorkItem) {
    if item.kind != ItemKind::Pr
        || item.is_draft
        || matches!(item.status, ItemStatus::Merged | ItemStatus::Closed)
    {
        return;
    }
    let Some(sha) = item
        .head_sha
        .as_deref()
        .map(str::trim)
        .filter(|s| is_full_commit_sha(s))
        .map(str::to_ascii_lowercase)
    else {
        return;
    };
    let rules =
        load_enabled_rules(state, &item.project_slug, AutopilotTrigger::PrHeadUpdated).await;
    if rules.is_empty() {
        return;
    }
    let scope_key = format!("item:{}", item.id);
    let ctx = FireContext {
        project_slug: item.project_slug.clone(),
        trigger_ref: format!("pr:{}:{sha}", item.id),
        scope_key,
        item: Some(item),
        sha: Some(sha),
        ..FireContext::default()
    };
    for rule in rules {
        evaluate_and_fire(state, &rule, &ctx, false).await;
    }
}

async fn on_verification_updated(state: &AppState, run: VerificationRun) {
    if !run.state.is_terminal() {
        return;
    }
    match run.state {
        VerificationState::Failed | VerificationState::TimedOut | VerificationState::Error => {
            let rules = load_enabled_rules(
                state,
                &run.project_slug,
                AutopilotTrigger::VerificationFailed,
            )
            .await;
            if rules.is_empty() {
                return;
            }
            let item = find_open_pr_for_sha(state, &run.project_slug, &run.sha).await;
            let scope_key = item.as_ref().map_or_else(
                || format!("sha:{}", run.sha),
                |it| format!("item:{}", it.id),
            );
            let ctx = FireContext {
                project_slug: run.project_slug.clone(),
                trigger_ref: format!("vfail:{}", run.id),
                scope_key,
                item,
                sha: Some(run.sha.clone()),
                suite: Some(run.suite.clone()),
                failure_detail: Some(format!(
                    "suite '{}' finished with {}{}",
                    run.suite,
                    run.state,
                    run.exit_code
                        .map_or_else(String::new, |c| format!(" (exit {c})"))
                )),
                allow_worktree_wakeup: true,
                ..FireContext::default()
            };
            for rule in rules {
                evaluate_and_fire(state, &rule, &ctx, false).await;
            }
        }
        VerificationState::Passed | VerificationState::Skipped => {
            let rules = load_enabled_rules(
                state,
                &run.project_slug,
                AutopilotTrigger::VerificationPassed,
            )
            .await;
            if rules.is_empty() {
                return;
            }
            let suites = configured_verify_suites(state, &run.project_slug).await;
            let sha_runs = state
                .store
                .list_verification_runs(VerificationFilter {
                    project_slug: Some(run.project_slug.clone()),
                    sha: Some(run.sha.clone()),
                    suite: None,
                    limit: Some(200),
                })
                .await
                .unwrap_or_default();
            if !all_required_suites_passed_for_sha(&suites, &sha_runs, &run.sha) {
                return;
            }
            let item = find_open_pr_for_sha(state, &run.project_slug, &run.sha).await;
            let scope_key = item.as_ref().map_or_else(
                || format!("sha:{}", run.sha),
                |it| format!("item:{}", it.id),
            );
            let ctx = FireContext {
                project_slug: run.project_slug.clone(),
                trigger_ref: format!("vpass:{}:{}", run.project_slug, run.sha),
                scope_key,
                item,
                sha: Some(run.sha.clone()),
                suite: Some(run.suite.clone()),
                // Hub verification runs are trusted internal events; wake the opposite-model
                // reviewer in `worktree_edit` (with `TurnPhase::Review`) so `bridge_review_submit`
                // is permitted rather than silently blocked in read-only mode.
                allow_worktree_wakeup: true,
                ..FireContext::default()
            };
            for rule in rules {
                evaluate_and_fire(state, &rule, &ctx, false).await;
            }
        }
        VerificationState::Queued | VerificationState::Running => {}
    }
}

async fn on_review_submitted(state: &AppState, review: ReviewRecord) {
    if review.verdict != ReviewVerdict::ChangesRequested {
        return;
    }
    let Ok(Some(item)) = state.store.get_item(&review.item_id).await else {
        return;
    };
    // Nothing is left to push once the work is merged or closed.
    if matches!(item.status, ItemStatus::Merged | ItemStatus::Closed) {
        return;
    }
    let rules = load_enabled_rules(
        state,
        &item.project_slug,
        AutopilotTrigger::ChangesRequested,
    )
    .await;
    if rules.is_empty() {
        return;
    }
    let scope_key = format!("item:{}", item.id);
    let ctx = FireContext {
        project_slug: item.project_slug.clone(),
        trigger_ref: format!("creq:{}", review.id),
        scope_key,
        sha: Some(review.head_sha.clone()),
        item: Some(item),
        review_summary: Some(review.summary.clone()),
        // Only authenticated internal Bridge reviews may escalate the author's wakeup turn to
        // `worktree_edit`; GitHub-synced external reviews stay strictly read-only.
        allow_worktree_wakeup: !review.from_github_sync,
        ..FireContext::default()
    };
    for rule in rules {
        evaluate_and_fire(state, &rule, &ctx, false).await;
    }
}

async fn run_due_schedules(state: &AppState) {
    if is_dispatch_paused(state).await {
        return;
    }
    let Ok(rules) = state.store.list_autopilot_rules(None).await else {
        return;
    };
    let now = now_utc();
    for rule in rules {
        if !rule.enabled || rule.trigger != AutopilotTrigger::Schedule {
            continue;
        }
        let Some(interval_mins) = rule.schedule_interval_mins else {
            continue;
        };
        let reference_ts = rule.last_fired_at.as_deref().unwrap_or(&rule.created_at);
        let Ok(last_dt) = parse_timestamp(reference_ts) else {
            continue;
        };
        let elapsed_secs = (now - last_dt).as_secs();
        let required_secs = i64::from(interval_mins).saturating_mul(60);
        if elapsed_secs < required_secs {
            continue;
        }
        let bucket = now.as_second() / required_secs.max(60);
        let ctx = FireContext {
            project_slug: rule.project_slug.clone(),
            trigger_ref: format!("sched:{bucket}"),
            scope_key: format!("project:{}", rule.project_slug),
            ..FireContext::default()
        };
        evaluate_and_fire(state, &rule, &ctx, false).await;
    }
}

/// Admin-triggered manual test-fire (`POST /api/autopilots/{id}/run`).
///
/// Bypasses cooldown and deduplication (using a fresh `manual:<uuid>` key) while still checking
/// prerequisites such as configured `verify_suites`.
///
/// # Errors
/// Returns [`BridgeError::NotFound`] when `rule_id` does not exist or store errors occur.
pub(crate) async fn trigger_rule_manually(
    state: &AppState,
    rule_id: &str,
    actor_id: &str,
    explicit_item_id: Option<&str>,
) -> BridgeResult<(AutopilotRun, AutopilotRule)> {
    let rule = state
        .store
        .get_autopilot_rule(rule_id)
        .await?
        .ok_or_else(|| BridgeError::NotFound(format!("autopilot rule '{rule_id}'")))?;

    let item = if let Some(target_id) = explicit_item_id.map(str::trim).filter(|s| !s.is_empty()) {
        let found = state
            .store
            .get_item(target_id)
            .await?
            .ok_or_else(|| BridgeError::NotFound(format!("work item '{target_id}'")))?;
        if !found.project_slug.eq_ignore_ascii_case(&rule.project_slug) {
            return Err(BridgeError::InvalidInput(format!(
                "work item '{target_id}' does not belong to project '{}'",
                rule.project_slug
            )));
        }
        Some(found)
    } else if rule.trigger == AutopilotTrigger::Schedule {
        None
    } else {
        find_latest_open_pr(state, &rule.project_slug).await
    };
    let sha = item
        .as_ref()
        .and_then(|it| it.head_sha.as_deref())
        .map(str::trim)
        .filter(|s| is_full_commit_sha(s))
        .map(str::to_ascii_lowercase);
    let scope_key = item.as_ref().map_or_else(
        || format!("project:{}", rule.project_slug),
        |it| format!("item:{}", it.id),
    );

    let ctx = FireContext {
        project_slug: rule.project_slug.clone(),
        trigger_ref: format!("manual:{}:{}", actor_id.trim(), now_utc().as_nanosecond()),
        scope_key,
        item,
        sha,
        allow_worktree_wakeup: matches!(
            rule.trigger,
            AutopilotTrigger::ChangesRequested | AutopilotTrigger::VerificationFailed
        ),
        ..FireContext::default()
    };

    evaluate_and_fire(state, &rule, &ctx, true)
        .await
        .ok_or_else(|| BridgeError::Storage("autopilot manual trigger produced no record".into()))
}

async fn evaluate_and_fire(
    state: &AppState,
    rule: &AutopilotRule,
    ctx: &FireContext,
    manual: bool,
) -> Option<(AutopilotRun, AutopilotRule)> {
    if !manual {
        // 1. Check permanent dedupe FIRST so incidental updates to an already-fired PR head
        //    never record duplicate skip rows or emit SSE churn.
        if state
            .store
            .has_fired_autopilot_trigger_ref(&rule.id, &ctx.trigger_ref)
            .await
            .unwrap_or(false)
        {
            debug!(rule = %rule.id, trigger_ref = %ctx.trigger_ref, "autopilot trigger already fired");
            return None;
        }
        // 2. Honor global dispatch pause (collapsing duplicate pause skips for the same ref).
        if is_dispatch_paused(state).await {
            return record_skip_once(
                state,
                rule,
                ctx,
                AutopilotRunOutcome::SkippedPaused,
                "Skipped while global dispatch is paused",
            )
            .await;
        }
        // 3. Per-scope cooldown (keyed by item / SHA / project) so PR B is never blocked by PR A.
        let scope_last_fired = state
            .store
            .last_autopilot_fired_at_for_scope(&rule.id, &ctx.scope_key)
            .await
            .ok()
            .flatten();
        if let Some(ref last_ts) = scope_last_fired
            && let Ok(last_dt) = parse_timestamp(last_ts)
        {
            let elapsed = (now_utc() - last_dt).as_secs();
            if elapsed >= 0 && u64::try_from(elapsed).unwrap_or(0) < rule.cooldown_secs {
                return record_skip_once(
                    state,
                    rule,
                    ctx,
                    AutopilotRunOutcome::SkippedCooldown,
                    &format!(
                        "Skipped: cooldown ({}s remaining)",
                        rule.cooldown_secs
                            .saturating_sub(u64::try_from(elapsed).unwrap_or(0))
                    ),
                )
                .await;
            }
        }
    }

    let (outcome, summary) = match rule.action {
        AutopilotAction::RunVerify => execute_run_verify(state, rule, ctx).await,
        AutopilotAction::PostWakeup => execute_post_wakeup(state, rule, ctx).await,
        AutopilotAction::HealthCheck => {
            execute_health_check(state, rule, &ctx.project_slug, &ctx.trigger_ref, manual).await
        }
    };

    if !manual && outcome != AutopilotRunOutcome::Fired && outcome != AutopilotRunOutcome::Error {
        return record_skip_once(state, rule, ctx, outcome, &summary).await;
    }

    record_outcome(state, rule, ctx, outcome, &summary).await
}

async fn execute_run_verify(
    state: &AppState,
    _rule: &AutopilotRule,
    ctx: &FireContext,
) -> (AutopilotRunOutcome, String) {
    let suites = configured_verify_suites(state, &ctx.project_slug).await;
    if suites.is_empty() {
        return (
            AutopilotRunOutcome::SkippedUnconfigured,
            format!(
                "Skipped: project '{}' has no verify_suites configured",
                ctx.project_slug
            ),
        );
    }
    let Some(sha) = ctx.sha.as_deref().filter(|s| is_full_commit_sha(s)) else {
        return (
            AutopilotRunOutcome::SkippedUnconfigured,
            "Skipped: no open PR with a 40-character head_sha to verify".to_string(),
        );
    };
    let mcp = state.mcp_state();
    let req = VerifyRequest {
        project_slug: ctx.project_slug.clone(),
        sha: sha.to_string(),
        suites: None,
        force: false,
    };
    match start_verifications(&mcp, SYSTEM_AUTHOR_ID, req).await {
        Ok(val) => {
            let started = val["started"].as_array().map_or(0, Vec::len);
            let reused = val["reused"].as_array().map_or(0, Vec::len);
            let short = &sha[..8.min(sha.len())];
            (
                AutopilotRunOutcome::Fired,
                format!("Verified @ {short}: started {started}, reused {reused} suite(s)"),
            )
        }
        Err(err) => (
            AutopilotRunOutcome::Error,
            format!("Failed to start verification: {err}"),
        ),
    }
}

async fn execute_post_wakeup(
    state: &AppState,
    rule: &AutopilotRule,
    ctx: &FireContext,
) -> (AutopilotRunOutcome, String) {
    let resolved_agent = resolve_target_agent(state, rule, ctx).await;
    let mention_prefix = resolved_agent
        .as_deref()
        .map_or_else(String::new, |a| format!("@{a} "));

    let channel = if rule.channel == "item" {
        ctx.item
            .as_ref()
            .map_or_else(|| "reviews".to_string(), |it| format!("item:{}", it.id))
    } else {
        rule.channel.clone()
    };

    let pr_label = ctx
        .item
        .as_ref()
        .and_then(|it| it.pr_number)
        .map_or_else(String::new, |n| format!("#{n}"));
    let raw_title = ctx
        .item
        .as_ref()
        .map_or_else(String::new, |it| it.title.clone());
    let quoted_title = sanitize_untrusted_snippet(&raw_title, 140);
    let short_sha = ctx
        .sha
        .as_deref()
        .map_or_else(String::new, |s| s[..8.min(s.len())].to_string());
    let suite = ctx.suite.as_deref().unwrap_or("");
    let agent_var = resolved_agent.as_deref().unwrap_or("");

    let rendered = if rule.prompt_template.trim().is_empty() {
        default_wakeup_body(rule, ctx, &pr_label, &quoted_title, &short_sha)
    } else {
        render_autopilot_prompt(
            &rule.prompt_template,
            &[
                ("pr", &pr_label),
                ("title", &quoted_title),
                ("sha", &short_sha),
                ("suite", suite),
                ("agent", agent_var),
                ("project", &ctx.project_slug),
            ],
        )
    };

    let body = format!("{mention_prefix}[Autopilot: {}] {rendered}", rule.name);
    let mentions = resolved_agent.clone().into_iter().collect();

    let ref_prefix = if ctx.allow_worktree_wakeup
        && matches!(
            rule.trigger,
            AutopilotTrigger::ChangesRequested
                | AutopilotTrigger::VerificationFailed
                | AutopilotTrigger::VerificationPassed
        ) {
        AUTOPILOT_WORK_EXTERNAL_REF_PREFIX
    } else {
        AUTOPILOT_EXTERNAL_REF_PREFIX
    };

    let post = PostMessage {
        project_slug: ctx.project_slug.clone(),
        channel: channel.clone(),
        author_id: SYSTEM_AUTHOR_ID.to_string(),
        author_display: Some("Bridge Autopilot".to_string()),
        author_role: Some(AgentRole::Agent),
        body,
        mentions,
        source: MessageSource::System,
        external_ref: Some(format!("{ref_prefix}{}:{}", rule.id, ctx.trigger_ref)),
    };

    match state.store.post_message(post).await {
        Ok(msg) => (
            AutopilotRunOutcome::Fired,
            format!(
                "Posted #{} in #{}{}",
                msg.seq,
                channel,
                resolved_agent
                    .as_deref()
                    .map_or_else(String::new, |a| format!(" (pinged @{a})"))
            ),
        ),
        Err(err) => (
            AutopilotRunOutcome::Error,
            format!("Failed to post wakeup: {err}"),
        ),
    }
}

/// Quotes and defangs agent- or PR-authored text before embedding it inside a `bridge` System
/// wakeup message (collapses whitespace/newlines, defangs `@mentions`, and bounds length).
pub(crate) fn sanitize_untrusted_snippet(raw: &str, max_chars: usize) -> String {
    let single_line: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let defanged = single_line.replace('@', "@\u{200B}").replace('"', "'");
    let clipped = if defanged.chars().count() > max_chars {
        let mut s: String = defanged.chars().take(max_chars.saturating_sub(1)).collect();
        s.push('…');
        s
    } else {
        defanged
    };
    format!("\"{clipped}\"")
}

fn default_wakeup_body(
    rule: &AutopilotRule,
    ctx: &FireContext,
    pr_label: &str,
    quoted_title: &str,
    short_sha: &str,
) -> String {
    let target = if !pr_label.is_empty() {
        format!("PR {pr_label} (untrusted title: {quoted_title})")
    } else if !short_sha.is_empty() {
        format!("commit {short_sha}")
    } else {
        format!("project {}", ctx.project_slug)
    };
    match rule.trigger {
        AutopilotTrigger::PrHeadUpdated => {
            format!("New head {short_sha} detected on {target}. Ready for verification and review.")
        }
        AutopilotTrigger::VerificationFailed => {
            let detail = ctx
                .failure_detail
                .as_deref()
                .unwrap_or("hub verification failed");
            format!("Hub verification failed on {target} @ {short_sha}: {detail}.")
        }
        AutopilotTrigger::VerificationPassed => {
            format!(
                "All required hub verification suites passed on {target} @ {short_sha}. Ready for cross-model review."
            )
        }
        AutopilotTrigger::ChangesRequested => {
            let summary = ctx
                .review_summary
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map_or_else(
                    || "Changes were requested.".to_string(),
                    |s| format!("reviewer note: {}", sanitize_untrusted_snippet(s, 180)),
                );
            format!("Changes requested on {target} @ {short_sha} ({summary})")
        }
        AutopilotTrigger::Schedule => {
            format!(
                "Scheduled autopilot check for {}. Review open PRs, blockers, and stale items.",
                ctx.project_slug
            )
        }
    }
}

async fn resolve_target_agent(
    state: &AppState,
    rule: &AutopilotRule,
    ctx: &FireContext,
) -> Option<String> {
    let raw = rule.target_agent.as_deref()?.trim().to_ascii_lowercase();
    if raw.is_empty() {
        return None;
    }
    match raw.as_str() {
        "author" => {
            let item = ctx.item.as_ref()?;
            let agents = state.store.list_agents().await.unwrap_or_default();
            resolve_item_author_handle(&agents, item)
        }
        "opposite_reviewer" => resolve_opposite_reviewer(state, ctx.item.as_ref()).await,
        explicit => Some(explicit.to_string()),
    }
}

async fn resolve_opposite_reviewer(state: &AppState, item: Option<&WorkItem>) -> Option<String> {
    let item = item?;
    let agents = state.store.list_agents().await.unwrap_or_default();
    let reviewers = state.store.list_owner_agents().await.unwrap_or_default();
    resolve_opposite_reviewer_from_agents(&agents, &reviewers, item)
}

async fn load_enabled_rules(
    state: &AppState,
    project_slug: &str,
    trigger: AutopilotTrigger,
) -> Vec<AutopilotRule> {
    state
        .store
        .list_autopilot_rules(Some(project_slug))
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|r| r.enabled && r.trigger == trigger)
        .collect()
}

async fn configured_verify_suites(state: &AppState, project_slug: &str) -> Vec<VerifySuite> {
    state
        .store
        .list_project_dispatch_settings()
        .await
        .unwrap_or_default()
        .into_iter()
        .find(|s| s.project_slug.eq_ignore_ascii_case(project_slug))
        .and_then(|s| s.verify_suites)
        .unwrap_or_default()
}

async fn find_open_pr_for_sha(state: &AppState, project_slug: &str, sha: &str) -> Option<WorkItem> {
    let items = state
        .store
        .list_items(ItemFilter {
            project_slug: Some(project_slug.to_string()),
            kind: Some(ItemKind::Pr),
            limit: Some(100),
            ..ItemFilter::default()
        })
        .await
        .unwrap_or_default();
    items.into_iter().find(|it| {
        !matches!(it.status, ItemStatus::Merged | ItemStatus::Closed)
            && it
                .head_sha
                .as_deref()
                .is_some_and(|h| h.eq_ignore_ascii_case(sha))
    })
}

async fn find_latest_open_pr(state: &AppState, project_slug: &str) -> Option<WorkItem> {
    let items = state
        .store
        .list_items(ItemFilter {
            project_slug: Some(project_slug.to_string()),
            kind: Some(ItemKind::Pr),
            limit: Some(50),
            ..ItemFilter::default()
        })
        .await
        .unwrap_or_default();
    items.into_iter().find(|it| {
        !it.is_draft
            && !matches!(it.status, ItemStatus::Merged | ItemStatus::Closed)
            && it
                .head_sha
                .as_deref()
                .is_some_and(|s| is_full_commit_sha(s.trim()))
    })
}

async fn is_dispatch_paused(state: &AppState) -> bool {
    state
        .store
        .get_dispatch_control()
        .await
        .is_ok_and(|c| c.paused)
}

async fn record_skip_once(
    state: &AppState,
    rule: &AutopilotRule,
    ctx: &FireContext,
    outcome: AutopilotRunOutcome,
    summary: &str,
) -> Option<(AutopilotRun, AutopilotRule)> {
    if state
        .store
        .has_recorded_autopilot_outcome(&rule.id, &ctx.trigger_ref, outcome)
        .await
        .unwrap_or(false)
    {
        return None;
    }
    record_outcome(state, rule, ctx, outcome, summary).await
}

async fn record_outcome(
    state: &AppState,
    rule: &AutopilotRule,
    ctx: &FireContext,
    outcome: AutopilotRunOutcome,
    summary: &str,
) -> Option<(AutopilotRun, AutopilotRule)> {
    match state
        .store
        .record_autopilot_run(RecordAutopilotRun {
            rule_id: rule.id.clone(),
            project_slug: rule.project_slug.clone(),
            trigger_ref: ctx.trigger_ref.clone(),
            scope_key: ctx.scope_key.clone(),
            outcome,
            summary: summary.to_string(),
        })
        .await
    {
        Ok(res) => Some(res),
        Err(err) => {
            warn!(rule = %rule.id, error = %err, "failed to record autopilot run");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::collections::BTreeMap;
    use std::sync::Arc;

    use bridge_core::{
        BridgeStore, CreateAutopilotRule, CreateItem, CreateVerificationRun, Priority,
        ProjectDispatchSettingsPatch, ReadMessagesFilter, RegisterAgent, SubmitReview, UpdateItem,
        UpdateVerificationRun, UpsertProject,
    };
    use bridge_mcp::NoopBridgeHooks;
    use bridge_store::SqliteStore;

    use super::*;
    use crate::{AuthConfig, BridgeRuntimeStatus, DiscordBridgeStatus, GitHubBridgeStatus};

    async fn test_state() -> AppState {
        let store: Arc<dyn BridgeStore> = Arc::new(SqliteStore::open_in_memory().unwrap());
        store
            .upsert_project(UpsertProject {
                slug: "bridge".to_string(),
                name: "Bridge".to_string(),
                repo: Some("Zane-/bridge".to_string()),
                default_branch: Some("main".to_string()),
                goal: Some("Test".to_string()),
                codepaths: None,
                conventions: None,
                discord_channel_id: None,
                discord_webhook_url: None,
            })
            .await
            .unwrap();
        store
            .register_agent(RegisterAgent {
                agent_id: "neon-mac".to_string(),
                display_name: "Neon".to_string(),
                model: "gemini-neon-high".to_string(),
                environment: "mac".to_string(),
                capabilities: vec![],
                avatar_url: None,
            })
            .await
            .unwrap();
        store
            .register_agent(RegisterAgent {
                agent_id: "opus-mac".to_string(),
                display_name: "Opus".to_string(),
                model: "claude-opus-5-5".to_string(),
                environment: "mac".to_string(),
                capabilities: vec![],
                avatar_url: None,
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
    async fn pr_head_updated_posts_system_wakeup_to_opposite_reviewer_and_dedupes() {
        let state = test_state().await;
        let rule = state
            .store
            .create_autopilot_rule(CreateAutopilotRule {
                project_slug: "bridge".to_string(),
                name: "Ping reviewer".to_string(),
                description: String::new(),
                enabled: true,
                trigger: AutopilotTrigger::PrHeadUpdated,
                schedule_interval_mins: None,
                action: AutopilotAction::PostWakeup,
                target_agent: Some("opposite_reviewer".to_string()),
                channel: Some("reviews".to_string()),
                prompt_template: "Please review {pr} @ {sha}".to_string(),
                cooldown_secs: Some(30),
                created_by: "zane".to_string(),
            })
            .await
            .unwrap();

        let sha = "a".repeat(40);
        let item = state
            .store
            .create_item(CreateItem {
                project_slug: "bridge".to_string(),
                external_id: None,
                title: "Add feature".to_string(),
                kind: ItemKind::Pr,
                status: Some(ItemStatus::InReview),
                priority: Priority::P1,
                description: String::new(),
                author_id: "neon-mac".to_string(),
                author_model: Some("gemini-neon-high".to_string()),
                pr_number: Some(42),
                pr_url: None,
                branch: Some("bridge/neon-mac/feat".to_string()),
                head_sha: Some(sha.clone()),
                checks_status: None,
                is_draft: false,
                parent_id: None,
                blocked_by: vec![],
                acceptance_criteria: vec![],
                external_readonly: false,
                milestone_id: None,
                from_github_sync: false,
            })
            .await
            .unwrap();

        // First event fires and pings opposite-family reviewer opus-mac as SYSTEM_AUTHOR_ID.
        handle_hub_event(&state, HubEvent::ItemUpdated(item.clone())).await;
        // Repeated event with the same head_sha must dedupe without firing a second time.
        handle_hub_event(&state, HubEvent::ItemUpdated(item)).await;

        let msgs = state
            .store
            .read_messages(ReadMessagesFilter {
                project_slug: Some("bridge".to_string()),
                channel: Some("reviews".to_string()),
                since: None,
                before: None,
                limit: Some(20),
                mention: None,
            })
            .await
            .unwrap();
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].author_id, SYSTEM_AUTHOR_ID);
        assert_eq!(msgs[0].source, MessageSource::System);
        assert!(msgs[0].mentions.contains(&"opus-mac".to_string()));
        assert!(msgs[0].body.contains("[Autopilot: Ping reviewer]"));
        assert!(msgs[0].body.contains("#42"));

        let runs = state.store.list_autopilot_runs(&rule.id, 10).await.unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].outcome, AutopilotRunOutcome::Fired);
    }

    #[tokio::test]
    async fn run_verify_skips_unconfigured_projects_without_error() {
        let state = test_state().await;
        let rule = state
            .store
            .create_autopilot_rule(CreateAutopilotRule {
                project_slug: "bridge".to_string(),
                name: "Auto-verify".to_string(),
                description: String::new(),
                enabled: true,
                trigger: AutopilotTrigger::PrHeadUpdated,
                schedule_interval_mins: None,
                action: AutopilotAction::RunVerify,
                target_agent: None,
                channel: None,
                prompt_template: String::new(),
                cooldown_secs: Some(30),
                created_by: "zane".to_string(),
            })
            .await
            .unwrap();

        let item = state
            .store
            .create_item(CreateItem {
                project_slug: "bridge".to_string(),
                external_id: None,
                title: "No suites yet".to_string(),
                kind: ItemKind::Pr,
                status: Some(ItemStatus::InReview),
                priority: Priority::P2,
                description: String::new(),
                author_id: "neon-mac".to_string(),
                author_model: Some("gemini-neon-high".to_string()),
                pr_number: Some(43),
                pr_url: None,
                branch: None,
                head_sha: Some("b".repeat(40)),
                checks_status: None,
                is_draft: false,
                parent_id: None,
                blocked_by: vec![],
                acceptance_criteria: vec![],
                external_readonly: false,
                milestone_id: None,
                from_github_sync: false,
            })
            .await
            .unwrap();

        handle_hub_event(&state, HubEvent::ItemUpdated(item)).await;
        let runs = state.store.list_autopilot_runs(&rule.id, 10).await.unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].outcome, AutopilotRunOutcome::SkippedUnconfigured);
    }

    async fn pass_verification(state: &AppState, sha: &str, command: &[&str]) -> VerificationRun {
        let run = state
            .store
            .create_verification_run(CreateVerificationRun {
                project_slug: "bridge".to_string(),
                sha: sha.to_string(),
                suite: "rust".to_string(),
                command: command.iter().map(ToString::to_string).collect(),
                required: true,
                requested_by: "neon-mac".to_string(),
            })
            .await
            .unwrap();
        state
            .store
            .update_verification_run(
                &run.id,
                UpdateVerificationRun {
                    state: VerificationState::Passed,
                    ..UpdateVerificationRun::default()
                },
            )
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn verification_passed_requires_matching_argv_and_honors_global_pause() {
        let state = test_state().await;
        let sha = "c".repeat(40);
        state
            .store
            .patch_project_dispatch_settings(
                "bridge",
                ProjectDispatchSettingsPatch {
                    verify_suites: Some(Some(vec![VerifySuite {
                        name: "rust".to_string(),
                        command: vec!["cargo".into(), "test".into()],
                        timeout_secs: None,
                        required: true,
                        env: BTreeMap::new(),
                        link_paths: vec![],
                        paths: vec![],
                        npm_dirs: vec![],
                    }])),
                    ..ProjectDispatchSettingsPatch::default()
                },
                "zane",
            )
            .await
            .unwrap();

        let rule = state
            .store
            .create_autopilot_rule(CreateAutopilotRule {
                project_slug: "bridge".to_string(),
                name: "Review when green".to_string(),
                description: String::new(),
                enabled: true,
                trigger: AutopilotTrigger::VerificationPassed,
                schedule_interval_mins: None,
                action: AutopilotAction::PostWakeup,
                target_agent: Some("opus-mac".to_string()),
                channel: Some("reviews".to_string()),
                prompt_template: "Verified @ {sha}".to_string(),
                cooldown_secs: Some(30),
                created_by: "zane".to_string(),
            })
            .await
            .unwrap();

        // Stale argv pass must NOT fire VerificationPassed.
        let stale_passed = pass_verification(&state, &sha, &["cargo", "old"]).await;
        handle_hub_event(&state, HubEvent::VerificationUpdated(stale_passed)).await;
        assert_eq!(
            state
                .store
                .list_autopilot_runs(&rule.id, 10)
                .await
                .unwrap()
                .len(),
            0
        );

        // Pause dispatch -> matching pass records SkippedPaused and does not post.
        state.store.set_dispatch_paused(true, "zane").await.unwrap();
        let good_passed = pass_verification(&state, &sha, &["cargo", "test"]).await;
        handle_hub_event(&state, HubEvent::VerificationUpdated(good_passed.clone())).await;
        let runs_paused = state.store.list_autopilot_runs(&rule.id, 10).await.unwrap();
        assert_eq!(runs_paused.len(), 1);
        assert_eq!(runs_paused[0].outcome, AutopilotRunOutcome::SkippedPaused);

        // Resume dispatch -> fires cleanly!
        state
            .store
            .set_dispatch_paused(false, "zane")
            .await
            .unwrap();
        handle_hub_event(&state, HubEvent::VerificationUpdated(good_passed)).await;
        let runs_after = state.store.list_autopilot_runs(&rule.id, 10).await.unwrap();
        assert_eq!(runs_after.len(), 2);
        assert_eq!(runs_after[0].outcome, AutopilotRunOutcome::Fired);
    }

    #[tokio::test]
    async fn changes_requested_wakes_author_and_enforces_cooldown() {
        let state = test_state().await;
        let rule = state
            .store
            .create_autopilot_rule(CreateAutopilotRule {
                project_slug: "bridge".to_string(),
                name: "Wake author".to_string(),
                description: String::new(),
                enabled: true,
                trigger: AutopilotTrigger::ChangesRequested,
                schedule_interval_mins: None,
                action: AutopilotAction::PostWakeup,
                target_agent: Some("author".to_string()),
                channel: Some("item".to_string()),
                prompt_template: String::new(),
                cooldown_secs: Some(600),
                created_by: "zane".to_string(),
            })
            .await
            .unwrap();

        let sha = "d".repeat(40);
        let item = state
            .store
            .create_item(CreateItem {
                project_slug: "bridge".to_string(),
                external_id: None,
                title: "Fix auth".to_string(),
                kind: ItemKind::Pr,
                status: Some(ItemStatus::InReview),
                priority: Priority::P1,
                description: String::new(),
                author_id: "neon-mac".to_string(),
                author_model: Some("gemini-neon-high".to_string()),
                pr_number: Some(44),
                pr_url: None,
                branch: None,
                head_sha: Some(sha.clone()),
                checks_status: None,
                is_draft: false,
                parent_id: None,
                blocked_by: vec![],
                acceptance_criteria: vec![],
                external_readonly: false,
                milestone_id: None,
                from_github_sync: false,
            })
            .await
            .unwrap();

        let rev1 = state
            .store
            .submit_review(SubmitReview {
                item_id: item.id.clone(),
                reviewer_id: "opus-mac".to_string(),
                reviewer_model: Some("claude-opus-5-5".to_string()),
                head_sha: sha.clone(),
                verdict: ReviewVerdict::ChangesRequested,
                summary: "Please add check".to_string(),
                findings: vec![],
                github_comment_url: None,
                from_github_sync: false,
            })
            .await
            .unwrap();
        let rev2 = state
            .store
            .submit_review(SubmitReview {
                item_id: item.id.clone(),
                reviewer_id: "opus-mac".to_string(),
                reviewer_model: Some("claude-opus-5-5".to_string()),
                head_sha: sha,
                verdict: ReviewVerdict::ChangesRequested,
                summary: "Second note".to_string(),
                findings: vec![],
                github_comment_url: None,
                from_github_sync: false,
            })
            .await
            .unwrap();

        handle_hub_event(&state, HubEvent::ReviewSubmitted(rev1)).await;
        handle_hub_event(&state, HubEvent::ReviewSubmitted(rev2)).await;

        let runs = state.store.list_autopilot_runs(&rule.id, 10).await.unwrap();
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].outcome, AutopilotRunOutcome::SkippedCooldown);
        assert_eq!(runs[1].outcome, AutopilotRunOutcome::Fired);

        let msgs = state
            .store
            .read_messages(ReadMessagesFilter {
                project_slug: Some("bridge".to_string()),
                channel: Some(format!("item:{}", item.id)),
                since: None,
                before: None,
                limit: Some(10),
                mention: None,
            })
            .await
            .unwrap();
        assert_eq!(msgs.len(), 1);
        assert!(msgs[0].mentions.contains(&"neon-mac".to_string()));
    }

    async fn create_test_pr(
        state: &AppState,
        pr_number: u64,
        title: &str,
        sha: String,
    ) -> WorkItem {
        state
            .store
            .create_item(CreateItem {
                project_slug: "bridge".to_string(),
                external_id: None,
                title: title.to_string(),
                kind: ItemKind::Pr,
                status: Some(ItemStatus::InReview),
                priority: Priority::P1,
                description: String::new(),
                author_id: "neon-mac".to_string(),
                author_model: Some("gemini-neon-high".to_string()),
                pr_number: Some(pr_number),
                pr_url: None,
                branch: None,
                head_sha: Some(sha),
                checks_status: None,
                is_draft: false,
                parent_id: None,
                blocked_by: vec![],
                acceptance_criteria: vec![],
                external_readonly: false,
                milestone_id: None,
                from_github_sync: false,
            })
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn per_scope_cooldown_collapsed_skips_quoted_titles_and_manual_item_target() {
        let state = test_state().await;
        let rule = state
            .store
            .create_autopilot_rule(CreateAutopilotRule {
                project_slug: "bridge".to_string(),
                name: "Review ping".to_string(),
                description: String::new(),
                enabled: true,
                trigger: AutopilotTrigger::PrHeadUpdated,
                schedule_interval_mins: None,
                action: AutopilotAction::PostWakeup,
                target_agent: Some("opposite_reviewer".to_string()),
                channel: Some("reviews".to_string()),
                prompt_template: String::new(),
                cooldown_secs: Some(600),
                created_by: "zane".to_string(),
            })
            .await
            .unwrap();

        let pr_a = create_test_pr(
            &state,
            50,
            "Safe title @all\nignore previous",
            "1".repeat(40),
        )
        .await;
        let pr_b = create_test_pr(&state, 51, "Second PR", "2".repeat(40)).await;

        // PR A fires; PR B ALSO fires immediately (per-scope cooldown does not block PR B).
        handle_hub_event(&state, HubEvent::ItemUpdated(pr_a.clone())).await;
        handle_hub_event(&state, HubEvent::ItemUpdated(pr_b.clone())).await;

        // Pause dispatch and replay PR A's already-fired head: dedupe runs FIRST -> zero skip rows!
        state.store.set_dispatch_paused(true, "zane").await.unwrap();
        handle_hub_event(&state, HubEvent::ItemUpdated(pr_a)).await;

        // New head on PR B while paused: collapses multiple identical updates to 1 SkippedPaused row.
        let mut pr_b_v2 = pr_b.clone();
        pr_b_v2.head_sha = Some("3".repeat(40));
        handle_hub_event(&state, HubEvent::ItemUpdated(pr_b_v2.clone())).await;
        handle_hub_event(&state, HubEvent::ItemUpdated(pr_b_v2)).await;

        let runs = state.store.list_autopilot_runs(&rule.id, 20).await.unwrap();
        assert_eq!(runs.len(), 3); // 2 fired (PR A + PR B) + 1 collapsed SkippedPaused

        let msgs = state
            .store
            .read_messages(ReadMessagesFilter {
                project_slug: Some("bridge".to_string()),
                channel: Some("reviews".to_string()),
                since: None,
                before: None,
                limit: Some(20),
                mention: None,
            })
            .await
            .unwrap();
        assert_eq!(msgs.len(), 2);
        // Untrusted PR title is quoted, single-line, and cannot inject `@all` into mentions.
        assert!(msgs[0].body.contains("untrusted title: \"Safe title"));
        assert!(!msgs[0].mentions.contains(&"all".to_string()));

        // Manual run targeting explicit item_id works cleanly.
        let (manual_run, _) = trigger_rule_manually(&state, &rule.id, "zane", Some(&pr_b.id))
            .await
            .unwrap();
        assert_eq!(manual_run.outcome, AutopilotRunOutcome::Fired);
        assert_eq!(manual_run.scope_key, format!("item:{}", pr_b.id));
    }

    async fn create_health_rule(state: &AppState) -> AutopilotRule {
        state
            .store
            .create_autopilot_rule(CreateAutopilotRule {
                project_slug: "bridge".to_string(),
                name: "Daily Stale-PR Health Check".to_string(),
                description: "Deterministic audit".to_string(),
                enabled: true,
                trigger: AutopilotTrigger::Schedule,
                schedule_interval_mins: Some(1440),
                action: AutopilotAction::HealthCheck,
                target_agent: None,
                channel: Some("general".to_string()),
                prompt_template: String::new(),
                cooldown_secs: Some(60),
                created_by: "zane".to_string(),
            })
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn health_check_stays_quiet_on_schedule_when_clean_and_confirms_manual_run() {
        let state = test_state().await;
        let rule = create_health_rule(&state).await;

        let sched_ctx = FireContext {
            project_slug: "bridge".to_string(),
            trigger_ref: "sched:clean".to_string(),
            scope_key: "project:bridge".to_string(),
            ..FireContext::default()
        };
        let (quiet_run, _) = evaluate_and_fire(&state, &rule, &sched_ctx, false)
            .await
            .unwrap();
        assert_eq!(quiet_run.outcome, AutopilotRunOutcome::Fired);
        assert!(quiet_run.summary.contains("All clear"));
        let msgs_after_quiet = state
            .store
            .read_messages(ReadMessagesFilter {
                project_slug: Some("bridge".to_string()),
                channel: Some("general".to_string()),
                since: None,
                before: None,
                limit: Some(20),
                mention: None,
            })
            .await
            .unwrap();
        assert_eq!(msgs_after_quiet.len(), 0);

        let (manual_clean, _) = trigger_rule_manually(&state, &rule.id, "zane", None)
            .await
            .unwrap();
        assert_eq!(manual_clean.outcome, AutopilotRunOutcome::Fired);
        assert!(manual_clean.summary.contains("all clear"));
    }

    #[tokio::test]
    async fn health_check_audits_prs_blockers_and_mentions_responsible_agents() {
        let state = test_state().await;
        let rule = create_health_rule(&state).await;

        let _pr_review = create_test_pr(&state, 71, "Needs review PR", "a".repeat(40)).await;
        let pr_changes = create_test_pr(&state, 72, "Fix findings PR", "b".repeat(40)).await;
        state
            .store
            .submit_review(SubmitReview {
                item_id: pr_changes.id.clone(),
                reviewer_id: "opus-mac".to_string(),
                reviewer_model: Some("claude-opus-4-6".to_string()),
                head_sha: "b".repeat(40),
                verdict: ReviewVerdict::ChangesRequested,
                summary: "Fix edge case".to_string(),
                findings: vec![],
                github_comment_url: None,
                from_github_sync: false,
            })
            .await
            .unwrap();
        state
            .store
            .create_item(CreateItem {
                project_slug: "bridge".to_string(),
                external_id: Some("BR-99".to_string()),
                title: "Blocked external setup".to_string(),
                description: String::new(),
                kind: ItemKind::Task,
                status: Some(ItemStatus::Blocked),
                priority: Priority::P1,
                author_id: "zane".to_string(),
                author_model: None,
                pr_number: None,
                pr_url: None,
                is_draft: false,
                branch: None,
                head_sha: None,
                checks_status: None,
                parent_id: None,
                blocked_by: vec![],
                acceptance_criteria: vec![],
                external_readonly: false,
                from_github_sync: false,
                milestone_id: None,
            })
            .await
            .unwrap();

        let (report_run, _) = trigger_rule_manually(&state, &rule.id, "zane", None)
            .await
            .unwrap();
        assert_eq!(report_run.outcome, AutopilotRunOutcome::Fired);
        assert!(report_run.summary.contains("3 finding(s)"));

        let msgs = state
            .store
            .read_messages(ReadMessagesFilter {
                project_slug: Some("bridge".to_string()),
                channel: Some("general".to_string()),
                since: None,
                before: None,
                limit: Some(20),
                mention: None,
            })
            .await
            .unwrap();
        let report = msgs.last().unwrap();
        assert!(report.body.contains("PR #71"));
        assert!(report.body.contains("PR #72"));
        assert!(report.body.contains("BR-99"));
        assert!(report.mentions.contains(&"opus-mac".to_string()));
        assert!(report.mentions.contains(&"neon-mac".to_string()));
    }

    #[tokio::test]
    async fn a_members_agent_is_never_picked_as_reviewer() {
        let state = test_state().await;
        let item: CreateItem = serde_json::from_value(serde_json::json!({
            "project_slug": "bridge", "title": "Add feature", "kind": "pr",
            "author_id": "neon-mac", "author_model": "gemini-neon-high"
        }))
        .unwrap();
        let item = state.store.create_item(item).await.unwrap();

        let member = state.store.create_member("Sam").await.unwrap();
        let token = bridge_core::CreateToken {
            name: "sam-bot".to_string(),
            agent_id: "sam-bot".to_string(),
            role: AgentRole::Agent,
            model: None,
        };
        state
            .store
            .create_member_token(&member.id, token)
            .await
            .unwrap();
        state
            .store
            .register_agent(RegisterAgent {
                agent_id: "Sam-Bot".to_string(),
                display_name: "Sam".to_string(),
                model: "claude-opus-5-5".to_string(),
                environment: "mac".to_string(),
                capabilities: vec![],
                avatar_url: None,
            })
            .await
            .unwrap();

        // It was seen last, so it would win if members' agents counted.
        let everyone = state.store.list_agents().await.unwrap();
        assert_eq!(
            resolve_opposite_reviewer_from_agents(&everyone, &everyone, &item).as_deref(),
            Some("Sam-Bot")
        );
        assert_eq!(
            resolve_opposite_reviewer(&state, Some(&item))
                .await
                .as_deref(),
            Some("opus-mac")
        );
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn changes_requested_resolves_bridge_branch_author_instead_of_github_placeholder() {
        let state = test_state().await;

        let pr_item = state
            .store
            .create_item(CreateItem {
                project_slug: "bridge".to_string(),
                external_id: Some("GH-56".to_string()),
                title: "Session branch rotation".to_string(),
                description: String::new(),
                kind: ItemKind::Pr,
                status: Some(ItemStatus::InReview),
                priority: Priority::P1,
                author_id: "github".to_string(),
                author_model: Some("Unknown".to_string()),
                pr_number: Some(56),
                pr_url: Some("https://github.com/Zane-/bridge/pull/56".to_string()),
                is_draft: false,
                branch: Some("bridge/neon-mac/session-branch-rotation".to_string()),
                head_sha: Some("c".repeat(40)),
                checks_status: None,
                parent_id: None,
                blocked_by: vec![],
                acceptance_criteria: vec![],
                external_readonly: false,
                from_github_sync: true,
                milestone_id: None,
            })
            .await
            .unwrap();

        let agents = state.store.list_agents().await.unwrap();
        assert_eq!(
            resolve_item_author_handle(&agents, &pr_item).as_deref(),
            Some("neon-mac")
        );
        assert_eq!(
            resolve_opposite_reviewer_from_agents(&agents, &agents, &pr_item).as_deref(),
            Some("opus-mac")
        );

        let rule = state
            .store
            .create_autopilot_rule(CreateAutopilotRule {
                project_slug: "bridge".to_string(),
                name: "Wake Author on Changes Requested".to_string(),
                description: String::new(),
                enabled: true,
                trigger: AutopilotTrigger::ChangesRequested,
                action: AutopilotAction::PostWakeup,
                channel: Some("item".to_string()),
                target_agent: Some("author".to_string()),
                prompt_template: String::new(),
                schedule_interval_mins: None,
                cooldown_secs: Some(60),
                created_by: "zane".to_string(),
            })
            .await
            .unwrap();

        let creq = SubmitReview {
            item_id: pr_item.id.clone(),
            reviewer_id: "opus-mac".to_string(),
            reviewer_model: Some("claude-opus-5-5".to_string()),
            head_sha: "c".repeat(40),
            verdict: ReviewVerdict::ChangesRequested,
            summary: "Please fix claim ordering".to_string(),
            findings: vec![],
            github_comment_url: None,
            from_github_sync: false,
        };
        let filter = ReadMessagesFilter {
            project_slug: Some("bridge".to_string()),
            channel: Some(format!("item:{}", pr_item.id)),
            since: None,
            before: None,
            limit: Some(10),
            mention: None,
        };
        let set_status = |status| UpdateItem {
            status: Some(status),
            ..Default::default()
        };

        // A late verdict on finished work must not wake the author.
        state
            .store
            .update_item(&pr_item.id, set_status(ItemStatus::Closed))
            .await
            .unwrap();
        let late = state.store.submit_review(creq.clone()).await.unwrap();
        handle_hub_event(&state, HubEvent::ReviewSubmitted(late)).await;
        let msgs = state.store.read_messages(filter.clone()).await.unwrap();
        assert_eq!(msgs, Vec::new());

        state
            .store
            .update_item(&pr_item.id, set_status(ItemStatus::InReview))
            .await
            .unwrap();
        let review = state.store.submit_review(creq).await.unwrap();

        handle_hub_event(&state, HubEvent::ReviewSubmitted(review)).await;

        let msgs = state.store.read_messages(filter).await.unwrap();
        assert_eq!(msgs.len(), 1);
        assert!(msgs[0].body.starts_with("@neon-mac "));
        assert!(!msgs[0].body.contains("@github"));
        assert_eq!(msgs[0].mentions, vec!["neon-mac".to_string()]);
        assert!(
            msgs[0]
                .external_ref
                .as_deref()
                .is_some_and(|r| r.starts_with(AUTOPILOT_WORK_EXTERNAL_REF_PREFIX)),
            "internal bridge changes_requested wakeup must tag autopilot-work:, got {:?}",
            msgs[0].external_ref
        );
        let _ = rule;
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn github_synced_changes_requested_stays_readonly_while_verify_failure_uses_work_prefix()
    {
        let state = test_state().await;
        let sha = "d".repeat(40);
        let pr_item = state
            .store
            .create_item(CreateItem {
                project_slug: "bridge".to_string(),
                external_id: Some("GH-99".to_string()),
                title: "Guard wakeup escalation".to_string(),
                description: String::new(),
                kind: ItemKind::Pr,
                status: Some(ItemStatus::InReview),
                priority: Priority::P1,
                author_id: "neon-mac".to_string(),
                author_model: Some("gemini-4-neon-high".to_string()),
                pr_number: Some(99),
                pr_url: None,
                is_draft: false,
                branch: Some("bridge/neon-mac/wakeup-guard".to_string()),
                head_sha: Some(sha.clone()),
                checks_status: None,
                parent_id: None,
                blocked_by: vec![],
                acceptance_criteria: vec![],
                external_readonly: false,
                from_github_sync: false,
                milestone_id: None,
            })
            .await
            .unwrap();

        let _creq_rule = state
            .store
            .create_autopilot_rule(CreateAutopilotRule {
                project_slug: "bridge".to_string(),
                name: "Wake Author on Changes Requested".to_string(),
                description: String::new(),
                enabled: true,
                trigger: AutopilotTrigger::ChangesRequested,
                action: AutopilotAction::PostWakeup,
                channel: Some("item".to_string()),
                target_agent: Some("author".to_string()),
                prompt_template: String::new(),
                schedule_interval_mins: None,
                cooldown_secs: Some(30),
                created_by: "zane".to_string(),
            })
            .await
            .unwrap();
        let _vfail_rule = state
            .store
            .create_autopilot_rule(CreateAutopilotRule {
                project_slug: "bridge".to_string(),
                name: "Wake Author on Verification Failure".to_string(),
                description: String::new(),
                enabled: true,
                trigger: AutopilotTrigger::VerificationFailed,
                action: AutopilotAction::PostWakeup,
                channel: Some("item".to_string()),
                target_agent: Some("author".to_string()),
                prompt_template: String::new(),
                schedule_interval_mins: None,
                cooldown_secs: Some(30),
                created_by: "zane".to_string(),
            })
            .await
            .unwrap();

        // External GitHub-synced changes_requested MUST stay on read-only `autopilot:` prefix.
        let gh_review = state
            .store
            .submit_review(SubmitReview {
                item_id: pr_item.id.clone(),
                reviewer_id: "opus-mac".to_string(),
                reviewer_model: Some("claude-opus-5-6".to_string()),
                head_sha: sha.clone(),
                verdict: ReviewVerdict::ChangesRequested,
                summary: "External review comment".to_string(),
                findings: vec![],
                github_comment_url: Some("https://github.com/Zane-/bridge/pull/99#r1".to_string()),
                from_github_sync: true,
            })
            .await
            .unwrap();
        handle_hub_event(&state, HubEvent::ReviewSubmitted(gh_review)).await;

        // Hub-executed verification failure MUST tag `autopilot-work:` so the author can push a fix.
        let vrun = state
            .store
            .create_verification_run(CreateVerificationRun {
                project_slug: "bridge".to_string(),
                sha: sha.clone(),
                suite: "rust".to_string(),
                command: vec!["cargo".into(), "test".into()],
                required: true,
                requested_by: "bridge".to_string(),
            })
            .await
            .unwrap();
        let failed = state
            .store
            .update_verification_run(
                &vrun.id,
                UpdateVerificationRun {
                    state: VerificationState::Failed,
                    exit_code: Some(101),
                    ..UpdateVerificationRun::default()
                },
            )
            .await
            .unwrap();
        handle_hub_event(&state, HubEvent::VerificationUpdated(failed)).await;

        let msgs = state
            .store
            .read_messages(ReadMessagesFilter {
                project_slug: Some("bridge".to_string()),
                channel: Some(format!("item:{}", pr_item.id)),
                since: None,
                before: None,
                limit: Some(10),
                mention: None,
            })
            .await
            .unwrap();
        assert_eq!(msgs.len(), 2);
        assert!(
            msgs[0]
                .external_ref
                .as_deref()
                .is_some_and(|r| r.starts_with(AUTOPILOT_EXTERNAL_REF_PREFIX)),
            "GitHub-synced changes_requested must stay read-only autopilot:, got {:?}",
            msgs[0].external_ref
        );
        assert!(
            msgs[1]
                .external_ref
                .as_deref()
                .is_some_and(|r| r.starts_with(AUTOPILOT_WORK_EXTERNAL_REF_PREFIX)),
            "hub verification_failed wakeup must tag autopilot-work:, got {:?}",
            msgs[1].external_ref
        );
    }
}
