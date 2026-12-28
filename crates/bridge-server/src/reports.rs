//! Daily project reports: collects one project's activity, saves it as a Files artifact and
//! posts a counts-only summary. The summary mentions nobody, so it never starts an agent turn.

use std::time::Duration;

use bridge_core::{
    AgentRole, ApprovalFilter, ApprovalState, BridgeError, BridgeResult, DailyReport, GoalFilter,
    ItemFilter, MessageSource, PostMessage, Project, RenderedReport, ReportInput, ReportSettings,
    SYSTEM_AUTHOR_ID, SaveDailyReport, VerificationFilter, format_timestamp, now_utc,
    render_daily_report, report_due_date, report_window_start, utc_date_key,
};
use tokio::sync::watch;
use tracing::warn;

use crate::goal_checkins::goal_scope_keys_with_items;
use crate::state::AppState;

const REPORT_TICK_INTERVAL: Duration = Duration::from_secs(60);
const MAX_VERIFICATION_RUNS: usize = 200;

/// Runs the daily report schedule until `shutdown_rx` signals `true`.
pub async fn run_report_worker(state: AppState, mut shutdown_rx: watch::Receiver<bool>) {
    let mut tick = tokio::time::interval(REPORT_TICK_INTERVAL);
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
            _ = tick.tick() => run_due_reports(&state, now_utc()).await,
        }
    }
}

/// Generates every report that is due at `now`, and posts any summary that hasn't gone out. A
/// project that fails is logged and retried on the next tick without holding up the others.
pub async fn run_due_reports(state: &AppState, now: jiff::Timestamp) {
    let projects = match state.store.list_projects().await {
        Ok(projects) => projects,
        Err(err) => {
            warn!(error = %err, "daily reports could not list projects");
            return;
        }
    };
    for project in projects {
        if let Err(err) = run_due_report(state, &project, now).await {
            warn!(project = %project.slug, error = %err, "daily report failed");
        }
    }
}

async fn run_due_report(
    state: &AppState,
    project: &Project,
    now: jiff::Timestamp,
) -> BridgeResult<()> {
    let settings = state.store.get_report_settings(&project.slug).await?;
    if !settings.enabled {
        return Ok(());
    }
    let Some(date) = report_due_date(now, &settings.time_utc)? else {
        return Ok(());
    };
    match state.store.get_daily_report(&project.slug, &date).await? {
        Some(report) if report.message_seq.is_some() => Ok(()),
        Some(report) => announce(state, &settings, report).await.map(|_| ()),
        None => generate_report(state, project, now, SYSTEM_AUTHOR_ID, false)
            .await
            .map(|_| ()),
    }
}

/// Generates and announces the report for `now`'s UTC date. Without `regenerate`, a date that
/// already has a report returns it with `false` and posts nothing new.
///
/// # Errors
/// Returns the store's error if collecting, saving or posting fails.
pub async fn generate_report(
    state: &AppState,
    project: &Project,
    now: jiff::Timestamp,
    actor_id: &str,
    regenerate: bool,
) -> BridgeResult<(DailyReport, bool)> {
    let slug = project.slug.as_str();
    let settings = state.store.get_report_settings(slug).await?;
    let date = utc_date_key(now);
    let recent = state.store.list_daily_reports(slug, 2).await?;
    if !regenerate && let Some(existing) = recent.iter().find(|r| r.report_date == date) {
        let existing = if existing.message_seq.is_some() {
            existing.clone()
        } else {
            announce(state, &settings, existing.clone()).await?
        };
        return Ok((existing, false));
    }

    // A new revision covers from the same start as the one it replaces.
    let window_start = match recent.iter().find(|r| r.report_date == date) {
        Some(today) => today.window_start.clone(),
        None => report_window_start(
            now,
            recent
                .iter()
                .find(|r| r.report_date < date)
                .map(|r| r.window_end.as_str()),
        ),
    };
    let window_end = format_timestamp(now);
    let rendered = collect_and_render(state, project, &date, &window_start, &window_end).await?;
    let (report, created) = state
        .store
        .save_daily_report(SaveDailyReport {
            project_slug: slug.to_string(),
            report_date: date,
            window_start,
            window_end,
            summary: rendered.summary,
            markdown: rendered.markdown,
            generated_by: actor_id.to_string(),
            regenerate,
        })
        .await?;
    let report = if report.message_seq.is_none() {
        announce(state, &settings, report).await?
    } else {
        report
    };
    Ok((report, created))
}

/// Reads one project's activity for the window and renders it.
async fn collect_and_render(
    state: &AppState,
    project: &Project,
    date: &str,
    window_start: &str,
    window_end: &str,
) -> BridgeResult<RenderedReport> {
    let slug = project.slug.as_str();
    let items = state
        .store
        .list_items(ItemFilter {
            project_slug: Some(slug.to_string()),
            ..ItemFilter::default()
        })
        .await?;
    let merged = state
        .store
        .list_items_merged_between(slug, window_start, window_end)
        .await?;
    let approvals = state
        .store
        .list_approvals(ApprovalFilter {
            project_slug: Some(slug.to_string()),
            state: Some(ApprovalState::Pending),
            limit: Some(200),
            ..ApprovalFilter::default()
        })
        .await?;
    let mut verifications = state
        .store
        .list_verification_runs(VerificationFilter {
            project_slug: Some(slug.to_string()),
            sha: None,
            suite: None,
            limit: Some(MAX_VERIFICATION_RUNS),
        })
        .await?;
    verifications.retain(|run| {
        run.created_at.as_str() >= window_start && run.created_at.as_str() < window_end
    });
    let agent_turns = state
        .store
        .count_dispatch_turns_by_agent(slug, window_start, window_end)
        .await?;
    let mut goals = Vec::new();
    for goal in state
        .store
        .list_goals(GoalFilter {
            project_slug: slug.to_string(),
            status: None,
        })
        .await?
    {
        let keys = goal_scope_keys_with_items(&goal, &items);
        let turns = state
            .store
            .count_daily_goal_turns(slug, keys, window_start)
            .await?;
        goals.push((goal, turns));
    }

    Ok(render_daily_report(&ReportInput {
        project_name: &project.name,
        report_date: date,
        window_start,
        window_end,
        items: &items,
        merged: &merged,
        approvals: &approvals,
        verifications: &verifications,
        agent_turns: &agent_turns,
        goals: &goals,
    }))
}

/// Posts a report's summary and link. The attachment ID in `external_ref` makes a retry reuse
/// the message already posted for that revision.
async fn announce(
    state: &AppState,
    settings: &ReportSettings,
    mut report: DailyReport,
) -> BridgeResult<DailyReport> {
    let revised = if report.revision > 1 {
        format!(" (revision {})", report.revision)
    } else {
        String::new()
    };
    let message = state
        .store
        .post_message(PostMessage {
            project_slug: report.project_slug.clone(),
            channel: settings.channel.clone(),
            author_id: SYSTEM_AUTHOR_ID.to_string(),
            author_display: Some("Bridge".to_string()),
            author_role: Some(AgentRole::Agent),
            body: format!(
                "**Daily report {}**{revised}\n{}\n[{}](/api/attachments/{})",
                report.report_date, report.summary, report.filename, report.attachment_id
            ),
            mentions: Vec::new(),
            source: MessageSource::System,
            external_ref: Some(format!("daily-report:{}", report.attachment_id)),
        })
        .await?;
    state
        .store
        .set_daily_report_message(&report.attachment_id, message.seq)
        .await?;
    report.message_seq = Some(message.seq);
    Ok(report)
}

/// Loads a project by slug.
///
/// # Errors
/// Returns [`BridgeError::NotFound`] if there is no such project.
pub(crate) async fn require_project(state: &AppState, slug: &str) -> BridgeResult<Project> {
    let slug = slug.trim().to_ascii_lowercase();
    state
        .store
        .get_project(&slug)
        .await?
        .ok_or_else(|| BridgeError::NotFound(format!("project '{slug}'")))
}
