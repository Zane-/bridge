//! Background Flow trigger listener (`HubEvent` subscriber, periodic 5-field cron tick loop,
//! approval-gate auto-resume, and authenticated inbound webhook receiver).

use std::time::Duration;

use axum::http::HeaderMap;
use bridge_core::{
    ApprovalRequest, ApprovalState, BridgeError, BridgeResult, FLOW_EXTERNAL_REF_PREFIX,
    FlowListFilter, FlowRecord, FlowRun, FlowRunFilter, FlowRunState, FlowTriggerState, HubEvent,
    ItemKind, ItemStatus, Message, ReviewRecord, ReviewVerdict, SYSTEM_AUTHOR_ID, VerificationRun,
    VerificationState, WorkItem, classify_checks_status, now_rfc3339, now_utc, simple_glob_match,
};
use hmac::{Hmac, Mac};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::sync::{broadcast, watch};
use tracing::{debug, warn};

use crate::flows::engine::{AutomatedRunOutcome, RunOptions};
use crate::state::AppState;

const FLOW_CRON_TICK_INTERVAL: Duration = Duration::from_secs(30);

/// Runs the background Flow trigger & approval-resume worker until `shutdown_rx` signals `true`.
pub async fn run_flow_trigger_worker(state: AppState, mut shutdown_rx: watch::Receiver<bool>) {
    let mut rx = state.store.subscribe();
    let mut tick = tokio::time::interval(FLOW_CRON_TICK_INTERVAL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // Skip immediate startup tick so tests and clean startups remain deterministic.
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
                    Ok(ev) => handle_flow_hub_event(&state, ev).await,
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        warn!(skipped, "flow trigger worker lagged behind HubEvent stream");
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            _ = tick.tick() => {
                run_due_cron_flows(&state).await;
            }
        }
    }
}

/// Evaluates one [`HubEvent`] against armed Flows and pending Flow approval gates.
pub async fn handle_flow_hub_event(state: &AppState, event: HubEvent) {
    match event {
        HubEvent::ApprovalUpdated(card) => {
            on_approval_updated(state, card).await;
        }
        HubEvent::ItemUpdated(item) => {
            on_item_updated(state, item).await;
        }
        HubEvent::ReviewSubmitted(review) => {
            on_review_submitted(state, review).await;
        }
        HubEvent::PrChecksChanged {
            project_slug,
            item_id,
            pr_number,
            head_sha,
            previous_status,
            new_status,
        } => {
            on_pr_checks_changed(
                state,
                &project_slug,
                &item_id,
                pr_number,
                &head_sha,
                previous_status.as_deref(),
                &new_status,
            )
            .await;
        }
        HubEvent::VerificationUpdated(run) => {
            on_verification_updated(state, run).await;
        }
        HubEvent::MessagePosted(msg) => {
            on_message_posted(state, msg).await;
        }
        HubEvent::GoalEvent {
            project_slug,
            goal_id,
            event_kind,
            payload,
        } => {
            on_goal_event(state, &project_slug, &goal_id, &event_kind, payload).await;
        }
        _ => {}
    }
}

async fn is_dispatch_paused(state: &AppState) -> bool {
    state
        .store
        .get_dispatch_control()
        .await
        .is_ok_and(|ctrl| ctrl.paused)
}

async fn on_approval_updated(state: &AppState, card: ApprovalRequest) {
    if !matches!(
        card.state,
        ApprovalState::Approved
            | ApprovalState::Rejected
            | ApprovalState::Decided
            | ApprovalState::Expired
            | ApprovalState::Cancelled
    ) {
        return;
    }

    // Auto-resume any paused `logic.approval_gate` Flow run linked to this approval card.
    if card.action_kind == "flow_approval_gate"
        && let Ok(waiting) = state
            .store
            .list_flow_runs(FlowRunFilter {
                project_slug: Some(card.project_slug.clone()),
                flow_id: None,
                status: Some(FlowRunState::WaitingApproval),
                is_dry_run: Some(false),
                limit: Some(50),
            })
            .await
    {
        for run in waiting {
            if run.approval_id.as_deref() == Some(card.id.as_str()) {
                let approved = card
                    .decision_approved
                    .unwrap_or(card.state == ApprovalState::Approved);
                let actor = card.decided_by.as_deref().unwrap_or(SYSTEM_AUTHOR_ID);
                if let Err(err) = state
                    .flow_engine
                    .resume_approved_run(
                        state,
                        &run.id,
                        approved,
                        card.decision.as_deref(),
                        card.decision_note.as_deref(),
                        actor,
                    )
                    .await
                {
                    warn!(run_id = %run.id, error = %err, "failed to auto-resume approved flow run");
                }
            }
        }
    }

    if is_dispatch_paused(state).await {
        return;
    }

    // Also evaluate decoupled `bridge.approval_resolved` triggers.
    let flows =
        load_enabled_flows_for_trigger(state, &card.project_slug, "bridge.approval_resolved").await;
    for flow in flows {
        let dedupe = format!("approval:{}:{}", card.id, card.state);
        fire_triggered_flow(
            state,
            &flow,
            &dedupe,
            json!({
                "project_slug": card.project_slug,
                "approval": card,
                "state": card.state.as_str(),
                "action_kind": card.action_kind,
            }),
        )
        .await;
    }
}

async fn on_item_updated(state: &AppState, item: WorkItem) {
    if is_dispatch_paused(state).await {
        return;
    }
    if item.kind == ItemKind::Pr
        && !item.is_draft
        && !matches!(item.status, ItemStatus::Merged | ItemStatus::Closed)
        && let Some(ref sha) = item.head_sha
        && bridge_core::is_full_commit_sha(sha)
    {
        let pr_flows =
            load_enabled_flows_for_trigger(state, &item.project_slug, "github.pr_event").await;
        for flow in pr_flows {
            let dedupe = format!("pr:{}:synchronize:{sha}", item.id);
            fire_triggered_flow(
                state,
                &flow,
                &dedupe,
                json!({
                    "event": "synchronize",
                    "project_slug": item.project_slug,
                    "pr": {
                        "item_id": item.id,
                        "project_slug": item.project_slug,
                        "number": item.pr_number.unwrap_or(0),
                        "title": item.title,
                        "head_sha": sha,
                        "head_branch": item.branch.clone().unwrap_or_default(),
                        "author_id": item.author_id,
                        "author_model": item.author_model,
                        "is_draft": item.is_draft,
                    },
                    "dedup_key": dedupe,
                }),
            )
            .await;
        }
    }

    let item_flows =
        load_enabled_flows_for_trigger(state, &item.project_slug, "bridge.item_event").await;
    for flow in item_flows {
        let dedupe = format!("item:{}:{}", item.id, item.updated_at);
        fire_triggered_flow(
            state,
            &flow,
            &dedupe,
            json!({
                "event": "status_changed",
                "project_slug": item.project_slug,
                "item": item,
            }),
        )
        .await;
    }
}

async fn on_review_submitted(state: &AppState, review: ReviewRecord) {
    if is_dispatch_paused(state).await || review.verdict != ReviewVerdict::ChangesRequested {
        return;
    }
    let Ok(Some(item)) = state.store.get_item(&review.item_id).await else {
        return;
    };
    let flows = load_enabled_flows_for_trigger(state, &item.project_slug, "github.pr_event").await;
    for flow in flows {
        let events = flow
            .spec
            .trigger
            .with
            .get("events")
            .and_then(Value::as_array);
        let listens = events.is_none_or(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .any(|e| e == "changes_requested")
        });
        if !listens {
            continue;
        }
        let dedupe = format!("pr-review:{}:changes_requested", review.id);
        fire_triggered_flow(
            state,
            &flow,
            &dedupe,
            json!({
                "event": "changes_requested",
                "project_slug": item.project_slug,
                "pr": {
                    "item_id": item.id,
                    "number": item.pr_number.unwrap_or(0),
                    "title": item.title,
                    "head_sha": review.head_sha,
                    "author_id": item.author_id,
                },
                "review": review,
            }),
        )
        .await;
    }
}

async fn on_pr_checks_changed(
    state: &AppState,
    project_slug: &str,
    item_id: &str,
    pr_number: u64,
    head_sha: &str,
    previous_status: Option<&str>,
    new_status: &str,
) {
    if is_dispatch_paused(state).await {
        return;
    }
    let classified = match classify_checks_status(Some(new_status)) {
        bridge_core::ChecksStatusClass::Green => "passed",
        bridge_core::ChecksStatusClass::Failed => "failed",
        bridge_core::ChecksStatusClass::Pending | bridge_core::ChecksStatusClass::Unknown => {
            "pending"
        }
    };
    let flows = load_enabled_flows_for_trigger(state, project_slug, "github.ci_status").await;
    for flow in flows {
        if let Some(expected) = flow.spec.trigger.with.get("status").and_then(Value::as_str)
            && !expected.eq_ignore_ascii_case(classified)
        {
            continue;
        }
        let dedupe = format!("ci:{item_id}:{head_sha}:{classified}");
        fire_triggered_flow(
            state,
            &flow,
            &dedupe,
            json!({
                "project_slug": project_slug,
                "item_id": item_id,
                "pr_number": pr_number,
                "head_sha": head_sha,
                "status": classified,
                "previous_status": previous_status,
                "dedup_key": dedupe,
            }),
        )
        .await;
    }
}

async fn on_verification_updated(state: &AppState, run: VerificationRun) {
    if is_dispatch_paused(state).await || !run.state.is_terminal() {
        return;
    }
    let outcome = match run.state {
        VerificationState::Passed | VerificationState::Skipped => "succeeded",
        VerificationState::TimedOut => "timed_out",
        VerificationState::Failed | VerificationState::Error => "failed",
        VerificationState::Queued | VerificationState::Running => return,
    };
    let flows =
        load_enabled_flows_for_trigger(state, &run.project_slug, "bridge.run_finished").await;
    for flow in flows {
        if let Some(kind) = flow
            .spec
            .trigger
            .with
            .get("run_kind")
            .and_then(Value::as_str)
            && !matches!(kind, "any" | "verification")
        {
            continue;
        }
        if let Some(outcomes) = flow
            .spec
            .trigger
            .with
            .get("outcomes")
            .and_then(Value::as_array)
            && !outcomes
                .iter()
                .filter_map(Value::as_str)
                .any(|o| o.eq_ignore_ascii_case(outcome))
        {
            continue;
        }
        let dedupe = format!("verify:{}:{outcome}", run.id);
        fire_triggered_flow(
            state,
            &flow,
            &dedupe,
            json!({
                "run_kind": "verification",
                "outcome": outcome,
                "project_slug": run.project_slug,
                "head_sha": run.sha,
                "verification_run": run,
            }),
        )
        .await;
    }
}

async fn on_message_posted(state: &AppState, msg: Message) {
    if is_dispatch_paused(state).await || msg.quiet {
        return;
    }
    // Loop prevention: ignore messages authored by Flows themselves.
    if msg
        .external_ref
        .as_deref()
        .is_some_and(|r| r.starts_with(FLOW_EXTERNAL_REF_PREFIX))
    {
        return;
    }
    let flows =
        load_enabled_flows_for_trigger(state, &msg.project_slug, "bridge.thread_mention").await;
    for flow in flows {
        let mention_handle = flow
            .spec
            .trigger
            .with
            .get("mention_handle")
            .and_then(Value::as_str)
            .unwrap_or("flow");
        let expected_tag = format!("@{mention_handle}:{}", flow.id);
        let matches_mention = msg.body.contains(&expected_tag)
            || msg
                .mentions
                .iter()
                .any(|m| m.eq_ignore_ascii_case(mention_handle));
        if !matches_mention {
            continue;
        }
        let dedupe = format!("msg:{}", msg.seq);
        fire_triggered_flow(
            state,
            &flow,
            &dedupe,
            json!({
                "project_slug": msg.project_slug,
                "message": msg,
                "thread_id": msg.channel.strip_prefix("thread:"),
                "item_id": msg.channel.strip_prefix("item:"),
            }),
        )
        .await;
    }
}

async fn on_goal_event(
    state: &AppState,
    project_slug: &str,
    goal_id: &str,
    event_kind: &str,
    payload: Value,
) {
    if is_dispatch_paused(state).await {
        return;
    }
    let flows = load_enabled_flows_for_trigger(state, project_slug, "bridge.goal_event").await;
    if flows.is_empty() {
        return;
    }
    let dedupe = goal_event_dedupe_key(goal_id, event_kind, &payload);
    for flow in flows {
        if !goal_event_matches_flow(&flow, goal_id, event_kind) {
            continue;
        }
        fire_triggered_flow(
            state,
            &flow,
            &dedupe,
            json!({
                "project_slug": project_slug,
                "goal_id": goal_id,
                "event_kind": event_kind,
                "payload": payload,
            }),
        )
        .await;
    }
}

fn goal_event_matches_flow(flow: &FlowRecord, goal_id: &str, event_kind: &str) -> bool {
    if let Some(expected_kind) = flow
        .spec
        .trigger
        .with
        .get("event_kind")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && !expected_kind.eq_ignore_ascii_case("any")
        && expected_kind != "*"
        && !expected_kind.eq_ignore_ascii_case(event_kind)
    {
        return false;
    }
    if let Some(expected_goal) = flow
        .spec
        .trigger
        .with
        .get("goal_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && expected_goal != goal_id.trim()
    {
        return false;
    }
    true
}

fn goal_event_dedupe_key(goal_id: &str, event_kind: &str, payload: &Value) -> String {
    let entity_id = payload
        .get("item_id")
        .or_else(|| payload.get("meeting_id"))
        .or_else(|| payload.get("submission_id"))
        .or_else(|| payload.get("checkin_id"))
        .or_else(|| payload.get("event_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| {
            payload
                .get("pr_number")
                .and_then(Value::as_u64)
                .map(|n| format!("pr-{n}"))
        })
        .unwrap_or_else(|| {
            let digest = Sha256::digest(payload.to_string().as_bytes());
            hex::encode(&digest[..8])
        });
    format!("goal:{}:{}:{entity_id}", goal_id.trim(), event_kind.trim())
}

async fn run_due_cron_flows(state: &AppState) {
    if is_dispatch_paused(state).await {
        return;
    }
    let Ok(projects) = state.store.list_projects().await else {
        return;
    };
    let now = now_utc();
    let minute_bucket = now.as_second() / 60;
    let dt = jiff::tz::TimeZone::UTC.to_offset(now).to_datetime(now);
    let min = dt.minute();
    let hour = dt.hour();
    let dom = dt.day();
    let mon = dt.month();
    let dow = dt.weekday().to_sunday_zero_offset();

    for project in projects {
        let flows = load_enabled_flows_for_trigger(state, &project.slug, "schedule.cron").await;
        for flow in flows {
            let Some(cron_expr) = flow
                .spec
                .trigger
                .with
                .get("cron")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            if !cron_matches_utc(cron_expr, min, hour, dom, mon, dow) {
                continue;
            }
            let dedupe = format!("cron:{minute_bucket}");
            let fired_at = now_rfc3339();
            let date = format!("{:04}-{:02}-{:02}", dt.year(), mon, dom);
            fire_triggered_flow(
                state,
                &flow,
                &dedupe,
                json!({
                    "scheduled_for": fired_at,
                    "fired_at": fired_at,
                    "date": date,
                    "timezone": "UTC",
                    "project_slug": project.slug,
                    "is_catchup": false,
                }),
            )
            .await;
        }
    }
}

/// Evaluates an inbound webhook (`POST /api/flows/webhooks/{project}/{hook_id}`), verifying any
/// configured HMAC-SHA256 signature and triggering matching armed `webhook.received` Flows.
///
/// # Errors
/// Returns [`BridgeError::Unauthorized`] if HMAC verification fails, or [`BridgeError::NotFound`]
/// if the project does not exist.
pub async fn handle_webhook(
    state: &AppState,
    project_slug: &str,
    hook_id: &str,
    headers: &HeaderMap,
    raw_body: &[u8],
    parsed_body: Value,
) -> BridgeResult<Vec<FlowRun>> {
    let slug = project_slug.trim().to_ascii_lowercase();
    if state.store.get_project(&slug).await?.is_none() {
        return Err(BridgeError::NotFound(format!("project '{slug}'")));
    }

    let flows = load_enabled_flows_for_trigger(state, &slug, "webhook.received").await;
    let mut triggered = Vec::new();
    let delivery_id = headers
        .get("x-github-delivery")
        .or_else(|| headers.get("x-delivery-id"))
        .and_then(|v| v.to_str().ok())
        .map_or_else(
            || format!("wh-{}", uuid::Uuid::new_v4().simple()),
            ToString::to_string,
        );

    for flow in flows {
        let configured_hook = flow
            .spec
            .trigger
            .with
            .get("hook_id")
            .and_then(Value::as_str)
            .map(str::trim);
        if let Some(expected_hook) = configured_hook
            && !expected_hook.is_empty()
            && !expected_hook.eq_ignore_ascii_case(hook_id)
            && !simple_glob_match(expected_hook, hook_id)
        {
            continue;
        }

        // Optional HMAC-SHA256 verification when a non-template secret is configured on trigger.
        if let Some(secret) = flow
            .spec
            .trigger
            .with
            .get("secret")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.starts_with("{{"))
        {
            let sig_header = flow
                .spec
                .trigger
                .with
                .get("signature_header")
                .and_then(Value::as_str)
                .unwrap_or("x-hub-signature-256");
            let provided = headers
                .get(sig_header)
                .and_then(|v| v.to_str().ok())
                .ok_or(BridgeError::Unauthorized)?;
            if !verify_hmac_sha256(secret, raw_body, provided) {
                return Err(BridgeError::Unauthorized);
            }
        }

        let event_header = flow
            .spec
            .trigger
            .with
            .get("event_header")
            .and_then(Value::as_str)
            .unwrap_or("x-github-event");
        let event_type = headers
            .get(event_header)
            .and_then(|v| v.to_str().ok())
            .map(ToString::to_string);

        let payload = json!({
            "delivery_id": delivery_id,
            "hook_id": hook_id,
            "event_type": event_type,
            "body": parsed_body,
            "received_at": now_rfc3339(),
        });

        match state
            .flow_engine
            .try_run_automated(
                state,
                &slug,
                &flow.spec,
                RunOptions {
                    actor_id: SYSTEM_AUTHOR_ID.to_string(),
                    dry_run: false,
                    inputs: payload,
                    trigger_event_id: Some(format!("webhook:{hook_id}:{delivery_id}")),
                    automated: true,
                    ..RunOptions::default()
                },
            )
            .await?
        {
            AutomatedRunOutcome::Executed(result) => triggered.push(result.run),
            AutomatedRunOutcome::Skipped(reason) => {
                debug!(flow_id = %flow.id, reason = %reason, "webhook flow skipped by budget/cooldown guard");
            }
        }
    }

    Ok(triggered)
}

async fn load_enabled_flows_for_trigger(
    state: &AppState,
    project_slug: &str,
    trigger_id: &str,
) -> Vec<FlowRecord> {
    state
        .store
        .list_flows(project_slug, FlowListFilter::All)
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|f| f.enabled && f.trigger_kind == trigger_id)
        .collect()
}

async fn fire_triggered_flow(
    state: &AppState,
    flow: &FlowRecord,
    dedupe_key: &str,
    payload: Value,
) {
    if state
        .store
        .has_fired_flow_dedupe_key(&flow.id, dedupe_key)
        .await
        .unwrap_or(false)
    {
        debug!(flow_id = %flow.id, dedupe_key, "flow trigger already fired");
        return;
    }

    match state
        .flow_engine
        .try_run_automated(
            state,
            &flow.project_slug,
            &flow.spec,
            RunOptions {
                actor_id: SYSTEM_AUTHOR_ID.to_string(),
                dry_run: false,
                inputs: payload,
                trigger_event_id: Some(dedupe_key.to_string()),
                automated: true,
                ..RunOptions::default()
            },
        )
        .await
    {
        Ok(AutomatedRunOutcome::Executed(_)) => {
            let _ = state
                .store
                .upsert_flow_trigger_state(FlowTriggerState {
                    flow_id: flow.id.clone(),
                    trigger_key: format!("fired:{dedupe_key}"),
                    cursor: json!({ "dedupe_key": dedupe_key }),
                    last_fired_at: Some(now_rfc3339()),
                    next_fire_at: None,
                    dedupe_key: Some(dedupe_key.to_string()),
                })
                .await;
        }
        Ok(AutomatedRunOutcome::Skipped(reason)) => {
            debug!(flow_id = %flow.id, dedupe_key, reason = %reason, "triggered flow skipped by budget/cooldown guard");
        }
        Err(err) => {
            warn!(flow_id = %flow.id, error = %err, "triggered flow execution failed");
        }
    }
}

fn verify_hmac_sha256(secret: &str, body: &[u8], header_val: &str) -> bool {
    let hex_sig = header_val
        .trim()
        .strip_prefix("sha256=")
        .unwrap_or_else(|| header_val.trim());
    let Ok(provided_bytes) = hex::decode(hex_sig) else {
        return false;
    };
    let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(secret.as_bytes()) else {
        return false;
    };
    mac.update(body);
    let expected = mac.finalize().into_bytes();
    expected.as_slice().ct_eq(provided_bytes.as_slice()).into()
}

/// Lightweight deterministic 5-field cron matcher (`min hour dom mon dow`) supporting `*`,
/// `*/n`, single integers, comma lists, and `a-b` ranges.
#[must_use]
pub fn cron_matches_utc(expr: &str, min: i8, hour: i8, dom: i8, mon: i8, dow: i8) -> bool {
    let fields: Vec<&str> = expr.split_whitespace().collect();
    if fields.len() != 5 {
        return false;
    }
    cron_field_matches(fields[0], i32::from(min))
        && cron_field_matches(fields[1], i32::from(hour))
        && cron_field_matches(fields[2], i32::from(dom))
        && cron_field_matches(fields[3], i32::from(mon))
        && cron_field_matches(fields[4], i32::from(dow))
}

fn cron_field_matches(field: &str, value: i32) -> bool {
    for part in field.split(',') {
        let trimmed = part.trim();
        if trimmed == "*" {
            return true;
        }
        if let Some(step_str) = trimmed.strip_prefix("*/")
            && let Ok(step) = step_str.parse::<i32>()
            && step > 0
            && value % step == 0
        {
            return true;
        }
        if let Some((start_s, end_s)) = trimmed.split_once('-')
            && let (Ok(start), Ok(end)) = (start_s.parse::<i32>(), end_s.parse::<i32>())
            && (start..=end).contains(&value)
        {
            return true;
        }
        if let Ok(exact) = trimmed.parse::<i32>()
            && exact == value
        {
            return true;
        }
    }
    false
}
