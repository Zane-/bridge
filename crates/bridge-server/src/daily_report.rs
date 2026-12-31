//! Daily report: once a day the hub writes, for each project with news, a markdown file of what
//! merged, what is waiting, what stalled, what needs the owner, what the health watchdog sees wrong,
//! failing verification runs, and (when the project has no viewers) what each agent did and how
//! many turns active goals used.
//!
//! The hub builds it from its own records, so it arrives even when every agent is capped or signed
//! out. Each file is an attachment indexed in `daily_reports`, so it stays in the project's Files,
//! and a `System` message in the project's configured report channel (default `#general`) announces
//! it. That message is posted with a role the router ignores, so it starts no agent turns.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::sync::Arc;
use std::time::Duration;

use bridge_core::{
    AgentActivity, AgentRole, ApprovalFilter, ApprovalRequest, ApprovalState, BridgeResult,
    BridgeStore, DAILY_REPORT_EXTERNAL_REF_PREFIX, DailyReport, Goal, GoalFilter, GoalStatus,
    ItemFilter, ItemKind, ItemStatus, MemberRole, MessageSource, PostMessage, Project,
    SYSTEM_AUTHOR_ID, SaveDailyReport, VerificationFilter, VerificationRun, VerificationState,
    WorkItem, format_timestamp, parse_report_time, parse_timestamp, redact_secrets,
};
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp, ToSpan, civil};
use tokio::sync::watch;
use tracing::{info, warn};

use crate::health_watchdog::find_problems;

/// Local hour the report is due when neither the CLI nor the project configures one.
pub const DEFAULT_DAILY_REPORT_HOUR: i8 = 7;

const CHECK_INTERVAL: Duration = Duration::from_secs(60);
/// An in-progress task untouched this long is reported as stalled.
const STALLED_AFTER_HOURS: i64 = 12;
/// Longest gap a manual report looks back to cover days without a report.
const MAX_LOOKBACK_DAYS: i64 = 7;
const MAX_VERIFICATION_RUNS: usize = 200;
const MAX_LINES: usize = 30;
const MAX_UP_NEXT: usize = 5;
const MAX_ERROR_CHARS: usize = 160;

/// Publishes each project's report when it falls due, until `shutdown_rx` signals `true`. A report
/// the hub was down for is published at the next start.
pub async fn run_daily_report_worker(
    store: Arc<dyn BridgeStore>,
    default_hour: i8,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let mut tick = tokio::time::interval(CHECK_INTERVAL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut settled = BTreeSet::new();
    loop {
        tokio::select! {
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    break;
                }
            }
            _ = tick.tick() => {
                let (now, zone) = (Timestamp::now(), TimeZone::system());
                publish_due_reports(store.as_ref(), now, &zone, default_hour, &mut settled).await;
            }
        }
    }
}

/// The day the latest due report covers: from `(hour, minute)` one day to the next, in `zone`.
struct Window {
    start: Timestamp,
    end: Timestamp,
    zone: TimeZone,
}

impl Window {
    fn latest(now: Timestamp, zone: &TimeZone, hour: i8, minute: i8) -> Result<Self, jiff::Error> {
        let at_time = |date: civil::Date| zone.to_timestamp(date.at(hour, minute, 0, 0));
        let date = local(zone, now).date();
        let today = at_time(date)?;
        let end_date = if now >= today {
            date
        } else {
            date.yesterday()?
        };
        Ok(Self {
            start: at_time(end_date.checked_sub(1.day())?)?,
            end: at_time(end_date)?,
            zone: zone.clone(),
        })
    }

    fn local(&self, at: Timestamp) -> civil::DateTime {
        local(&self.zone, at)
    }
}

fn local(zone: &TimeZone, at: Timestamp) -> civil::DateTime {
    zone.to_offset(at).to_datetime(at)
}

/// Retries announcements for any saved report whose `message_seq` is still `NULL`, so a failure
/// just before midnight still gets announced after the date rolls over.
pub async fn retry_unannounced_reports(store: &dyn BridgeStore) -> usize {
    let pending = match store.list_unannounced_daily_reports().await {
        Ok(pending) => pending,
        Err(err) => {
            warn!(error = %err, "daily report could not list unannounced reports");
            return 0;
        }
    };
    let mut posted = 0;
    for report in pending {
        match announce(store, &report).await {
            Ok(_) => posted += 1,
            Err(err) => {
                warn!(
                    project = %report.project_slug,
                    date = %report.report_date,
                    error = %err,
                    "daily report announcement retry failed; will retry"
                );
            }
        }
    }
    posted
}

/// Publishes the latest due report for every enabled project that has news and none yet, returning
/// how many announcements were posted. `settled` remembers the reports already dealt with.
pub async fn publish_due_reports(
    store: &dyn BridgeStore,
    now: Timestamp,
    zone: &TimeZone,
    default_hour: i8,
    settled: &mut BTreeSet<String>,
) -> usize {
    let mut published = retry_unannounced_reports(store).await;
    let projects = match store.list_projects().await {
        Ok(projects) => projects,
        Err(err) => {
            warn!(error = %err, "daily report could not list projects");
            return published;
        }
    };
    for project in projects {
        match publish_project_if_due(store, &project, now, zone, default_hour, settled).await {
            Ok(posted) => published += usize::from(posted),
            Err(err) => {
                warn!(project = %project.slug, error = %err, "daily report failed; will retry");
            }
        }
    }
    published
}

async fn publish_project_if_due(
    store: &dyn BridgeStore,
    project: &Project,
    now: Timestamp,
    zone: &TimeZone,
    default_hour: i8,
    settled: &mut BTreeSet<String>,
) -> BridgeResult<bool> {
    let settings = store.get_report_settings(&project.slug).await?;
    if !settings.enabled {
        return Ok(false);
    }
    let mut window = match settings.time_utc.as_deref() {
        Some(time_utc) => {
            let (hour, minute) = parse_report_time(time_utc)?;
            Window::latest(now, &TimeZone::UTC, hour, minute)
        }
        None => Window::latest(now, zone, default_hour, 0),
    }
    .map_err(|err| {
        bridge_core::BridgeError::InvalidInput(format!(
            "cannot work out daily report window: {err}"
        ))
    })?;
    let date = window.local(window.end).strftime("%Y-%m-%d").to_string();
    let legacy_ref = format!("{DAILY_REPORT_EXTERNAL_REF_PREFIX}{}:{date}", project.slug);
    let settled_key = format!("{legacy_ref}:{}", format_timestamp(window.end));
    if settled.contains(&settled_key) {
        return Ok(false);
    }
    // Skip this window if any report for the project (on any date) already covers through
    // `window.end`, so moving a schedule later never republishes an earlier day.
    if let Some(latest_end_raw) = store.latest_daily_report_end(&project.slug).await?
        && parse_timestamp(&latest_end_raw).is_ok_and(|latest_end| latest_end >= window.end)
    {
        settled.insert(settled_key);
        return Ok(false);
    }
    let lookback_floor = window
        .end
        .checked_sub((MAX_LOOKBACK_DAYS * 24).hours())
        .unwrap_or(window.start);
    let regenerate = if let Some(existing) = store.get_daily_report(&project.slug, &date).await? {
        if parse_timestamp(&existing.window_end).is_err() {
            if existing.message_seq.is_some() {
                settled.insert(settled_key);
            }
            return Ok(false);
        }
        // Keep the existing row's `window_start` so the scheduled revision replaces the early
        // partial entry with the full window through the scheduled cutoff.
        if let Ok(existing_start) = parse_timestamp(&existing.window_start) {
            window.start = existing_start.min(window.end).max(lookback_floor);
        }
        true
    } else {
        // Skip dates already announced by hubs running before the `daily_reports` index existed.
        if store
            .message_exists_by_external_ref(MessageSource::System, &legacy_ref)
            .await?
        {
            settled.insert(settled_key);
            return Ok(false);
        }
        if let Some(prev) = store.get_daily_report_before(&project.slug, &date).await?
            && let Ok(prev_end) = parse_timestamp(&prev.window_end)
            && prev_end < window.start
        {
            window.start = prev_end.max(lookback_floor);
        }
        false
    };

    let Some(report) = build_report(store, project, &window, now, false).await? else {
        settled.insert(settled_key);
        return Ok(false);
    };
    let (saved, created) = store
        .save_daily_report(SaveDailyReport {
            project_slug: project.slug.clone(),
            report_date: date,
            window_start: format_timestamp(window.start),
            window_end: format_timestamp(window.end),
            summary: report.summary,
            markdown: report.markdown,
            channel: settings.channel,
            generated_by: SYSTEM_AUTHOR_ID.to_string(),
            includes_private_activity: report.includes_private_activity,
            regenerate,
        })
        .await?;
    if !created {
        if saved.message_seq.is_some()
            && parse_timestamp(&saved.window_end).is_ok_and(|end| end >= window.end)
        {
            settled.insert(settled_key);
        }
        return Ok(false);
    }
    announce(store, &saved).await?;
    settled.insert(settled_key);
    Ok(true)
}

/// Generates (or regenerates) the current day's report on demand for `project`.
///
/// Unlike scheduled runs, explicit on-demand generation still writes a report on a quiet day,
/// while continuing to omit agent run and goal turn data whenever the project has a Viewer.
///
/// # Errors
/// Returns a store error if collecting, saving, or announcing fails.
pub async fn generate_report(
    store: &dyn BridgeStore,
    project: &Project,
    now: Timestamp,
    actor_id: &str,
    regenerate: bool,
) -> BridgeResult<(DailyReport, bool)> {
    let settings = store.get_report_settings(&project.slug).await?;
    let zone = if settings.time_utc.is_some() {
        TimeZone::UTC
    } else {
        TimeZone::system()
    };
    let date = local(&zone, now).date().strftime("%Y-%m-%d").to_string();
    let today = store.get_daily_report(&project.slug, &date).await?;
    if !regenerate && let Some(existing) = today {
        let existing = if existing.message_seq.is_none()
            && store.get_attachment(&existing.attachment_id).await.is_ok()
        {
            announce(store, &existing).await?
        } else {
            existing
        };
        return Ok((existing, false));
    }

    let back = |hours: i64| now.checked_sub(hours.hours()).unwrap_or(now);
    // Regenerating keeps the same window start as the revision it replaces.
    let start = if let Some(existing) = today {
        parse_timestamp(&existing.window_start).unwrap_or_else(|_| back(24))
    } else {
        store
            .get_daily_report_before(&project.slug, &date)
            .await?
            .and_then(|prev| parse_timestamp(&prev.window_end).ok())
            .filter(|end| *end <= now)
            .map_or_else(|| back(24), |end| end.max(back(MAX_LOOKBACK_DAYS * 24)))
    };
    // Stored timestamps truncate to milliseconds and report queries use half-open `[start, end)`,
    // so advance the exclusive upper bound by 1ms to include events recorded in the same
    // millisecond as `now` without breaking non-overlapping `[start, end)` chaining.
    let end = now
        .checked_add(SignedDuration::from_millis(1))
        .unwrap_or(now);
    let window = Window { start, end, zone };
    let rendered = build_report(store, project, &window, now, true)
        .await?
        .ok_or_else(|| {
            bridge_core::BridgeError::Storage("on-demand report unexpectedly empty".to_string())
        })?;
    let (saved, created) = store
        .save_daily_report(SaveDailyReport {
            project_slug: project.slug.clone(),
            report_date: date,
            window_start: format_timestamp(window.start),
            window_end: format_timestamp(window.end),
            summary: rendered.summary,
            markdown: rendered.markdown,
            channel: settings.channel,
            generated_by: actor_id.to_string(),
            includes_private_activity: rendered.includes_private_activity,
            regenerate,
        })
        .await?;
    let saved = if saved.message_seq.is_none()
        && (created || store.get_attachment(&saved.attachment_id).await.is_ok())
    {
        announce(store, &saved).await?
    } else {
        saved
    };
    Ok((saved, created))
}

async fn announce(store: &dyn BridgeStore, report: &DailyReport) -> BridgeResult<DailyReport> {
    let external_ref = format!(
        "{DAILY_REPORT_EXTERNAL_REF_PREFIX}{}:{}:{}",
        report.project_slug, report.report_date, report.attachment_id
    );
    let url = format!("/api/attachments/{}", report.attachment_id);
    let revised = if report.revision > 1 {
        format!(" (rev {})", report.revision)
    } else {
        String::new()
    };
    let label = report.report_date.parse::<civil::Date>().map_or_else(
        |_| report.report_date.clone(),
        |date| date.strftime("%A %B %-d").to_string(),
    );
    let mentions = owner_handles(store).await?;
    let greeting: String = mentions.iter().flat_map(|h| ["@", h, " "]).collect();
    let message = store
        .post_message(PostMessage {
            project_slug: report.project_slug.clone(),
            channel: report.channel.clone(),
            author_id: SYSTEM_AUTHOR_ID.to_string(),
            author_display: Some("Bridge".to_string()),
            // The router starts turns only for hub messages with the `Agent` role.
            author_role: Some(AgentRole::ReadOnly),
            body: format!(
                "{greeting}**Daily report, {label}{revised}:** {}. [{}]({url})",
                report.summary, report.filename
            ),
            mentions,
            source: MessageSource::System,
            external_ref: Some(external_ref),
        })
        .await?;
    store
        .set_daily_report_message(&report.attachment_id, message.seq)
        .await?;
    let mut updated = report.clone();
    updated.message_seq = Some(message.seq);
    info!(
        project = %updated.project_slug,
        date = %updated.report_date,
        revision = updated.revision,
        channel = %updated.channel,
        "published daily report"
    );
    Ok(updated)
}

/// Handles of the hub owner: live admin tokens that belong to no member.
pub(crate) async fn owner_handles(store: &dyn BridgeStore) -> BridgeResult<Vec<String>> {
    let handles: BTreeSet<String> = store
        .list_tokens()
        .await?
        .into_iter()
        .filter(|t| t.role == AgentRole::Admin && t.member_id.is_none() && t.revoked_at.is_none())
        .map(|t| t.agent_id)
        .collect();
    Ok(handles.into_iter().collect())
}

struct Report {
    markdown: String,
    summary: String,
    includes_private_activity: bool,
}

/// Builds the report, or `None` when `allow_quiet` is `false` and there is no news to report.
async fn build_report(
    store: &dyn BridgeStore,
    project: &Project,
    window: &Window,
    now: Timestamp,
    allow_quiet: bool,
) -> BridgeResult<Option<Report>> {
    let since = format_timestamp(window.start);
    let until = format_timestamp(window.end);
    let in_window = |at: &str| at >= since.as_str() && at < until.as_str();

    let items = store
        .list_items(ItemFilter {
            project_slug: Some(project.slug.clone()),
            ..ItemFilter::default()
        })
        .await?;
    let merged_items = store
        .list_items_merged_between(&project.slug, &since, &until)
        .await?;
    let approvals = store
        .list_approvals(ApprovalFilter {
            project_slug: Some(project.slug.clone()),
            channel: None,
            state: Some(ApprovalState::Pending),
            limit: Some(200),
        })
        .await?;
    let mut verifications = store
        .list_verification_runs(VerificationFilter {
            project_slug: Some(project.slug.clone()),
            sha: None,
            suite: None,
            limit: Some(MAX_VERIFICATION_RUNS),
        })
        .await?;
    verifications.retain(|run| run.finished_at.as_deref().is_some_and(in_window));
    let (failed_verify, flaky_verify) = verification_lines(&verifications);

    // Members who only view a project may not see agent runs, and they can read its files.
    let has_viewers = store
        .list_project_memberships(None, Some(&project.slug))
        .await?
        .iter()
        .any(|m| m.role == MemberRole::Viewer);
    let health: Vec<String> = find_problems(store, now)
        .await?
        .into_iter()
        .filter(|p| p.project_slug == project.slug)
        .map(|p| p.text)
        .collect();
    let (activity, goals) = if has_viewers {
        (None, None)
    } else {
        let activity = store
            .project_agent_activity(&project.slug, &since, &until)
            .await?;
        let goal_rows = collect_goals(store, &project.slug, &since, &until).await?;
        (Some(activity), Some(goal_rows))
    };

    let quiet = activity.as_ref().is_none_or(Vec::is_empty)
        && goals
            .as_ref()
            .is_none_or(|g| g.iter().all(|(_, used)| *used == 0))
        && approvals.is_empty()
        && health.is_empty()
        && failed_verify.is_empty()
        && flaky_verify.is_empty()
        && merged_items.is_empty()
        && !items
            .iter()
            .any(|i| i.status != ItemStatus::Merged && in_window(&i.updated_at));
    if quiet && !allow_quiet {
        return Ok(None);
    }

    let stalled_before =
        format_timestamp(now.checked_sub(STALLED_AFTER_HOURS.hours()).unwrap_or(now));
    let sections = Sections::sort(&items, &merged_items, &in_window, &stalled_before);
    Ok(Some(sections.render(
        project,
        window,
        now,
        &approvals,
        &health,
        &failed_verify,
        &flaky_verify,
        activity.as_deref(),
        goals.as_deref(),
    )))
}

async fn collect_goals(
    store: &dyn BridgeStore,
    project_slug: &str,
    since: &str,
    until: &str,
) -> BridgeResult<Vec<(Goal, u64)>> {
    let mut rows = Vec::new();
    for goal in store
        .list_goals(GoalFilter {
            project_slug: project_slug.to_string(),
            status: None,
        })
        .await?
    {
        let keys = store.goal_scope_keys(&goal.id).await?;
        let used = store
            .count_goal_turns_between(project_slug, keys, since, until)
            .await?;
        if used > 0
            || matches!(
                goal.status,
                GoalStatus::Active | GoalStatus::Paused | GoalStatus::Stalled
            )
        {
            rows.push((goal, used));
        }
    }
    Ok(rows)
}

#[derive(Default)]
struct Sections<'a> {
    merged: Vec<&'a WorkItem>,
    finished: Vec<&'a WorkItem>,
    approved: Vec<&'a WorkItem>,
    in_review: Vec<&'a WorkItem>,
    changes_requested: Vec<&'a WorkItem>,
    stalled: Vec<&'a WorkItem>,
    blocked: Vec<&'a WorkItem>,
    ready: Vec<&'a WorkItem>,
}

fn is_pr_item(item: &WorkItem) -> bool {
    // `bridge_pr_create` attaches a PR to its task without changing the task's kind.
    item.kind == ItemKind::Pr || item.pr_number.is_some()
}

impl<'a> Sections<'a> {
    fn sort(
        items: &'a [WorkItem],
        merged_items: &'a [WorkItem],
        in_window: &impl Fn(&str) -> bool,
        stalled_before: &str,
    ) -> Self {
        let mut sections = Self::default();
        let mut merged_by_pr = BTreeMap::<u64, &'a WorkItem>::new();
        let mut finished_ids = BTreeSet::<&'a str>::new();
        for item in merged_items {
            if is_pr_item(item) {
                match item.pr_number {
                    Some(number) => {
                        let slot = merged_by_pr.entry(number).or_insert(item);
                        if item.kind == ItemKind::Pr {
                            *slot = item;
                        }
                    }
                    None => sections.merged.push(item),
                }
            } else if finished_ids.insert(item.id.as_str()) {
                sections.finished.push(item);
            }
        }
        sections.merged.extend(merged_by_pr.into_values());

        for item in items {
            let is_pr = is_pr_item(item);
            let list = match item.status {
                ItemStatus::Closed
                    if !is_pr
                        && in_window(&item.updated_at)
                        && finished_ids.insert(item.id.as_str()) =>
                {
                    &mut sections.finished
                }
                ItemStatus::Approved => &mut sections.approved,
                // A task and its separate PR item are both in review; list the PR once.
                ItemStatus::InReview if is_pr => &mut sections.in_review,
                ItemStatus::ChangesRequested if is_pr => &mut sections.changes_requested,
                ItemStatus::InProgress if item.updated_at.as_str() < stalled_before => {
                    &mut sections.stalled
                }
                ItemStatus::Blocked => &mut sections.blocked,
                ItemStatus::Ready => &mut sections.ready,
                _ => continue,
            };
            list.push(item);
        }
        sections
    }

    #[allow(clippy::too_many_arguments)]
    fn render(
        &self,
        project: &Project,
        window: &Window,
        now: Timestamp,
        approvals: &[ApprovalRequest],
        health: &[String],
        failed_verify: &[String],
        flaky_verify: &[String],
        activity: Option<&[AgentActivity]>,
        goals: Option<&[(Goal, u64)]>,
    ) -> Report {
        let mut md = format!(
            "# Daily report: {}\n\n{} to {} ({}). Waiting, stalled and blocked work is as of {}.\n",
            md_text(&project.name),
            window.local(window.start).strftime("%a %b %-d %H:%M"),
            window.local(window.end).strftime("%a %b %-d %H:%M"),
            window.zone.iana_name().unwrap_or("local time"),
            window.local(now).strftime("%a %b %-d %H:%M"),
        );

        let before = md.len();
        let needs_you: Vec<String> = approvals
            .iter()
            .map(|a| {
                format!(
                    "Card from {}: {} (`{}`)",
                    md_text(&a.requester_id),
                    md_text(&a.title),
                    a.id
                )
            })
            .chain(
                self.approved
                    .iter()
                    .map(|i| format!("Approved, not merged: {}", item_line(i))),
            )
            .collect();
        section(&mut md, "Needs you", &needs_you);
        section(&mut md, "Health", health);
        section(&mut md, "Merged", &item_lines(&self.merged));
        section(&mut md, "Tasks finished", &item_lines(&self.finished));
        section(&mut md, "Waiting on review", &item_lines(&self.in_review));
        section(
            &mut md,
            "Changes requested",
            &item_lines(&self.changes_requested),
        );
        section(&mut md, "Stalled", &item_lines(&self.stalled));
        section(&mut md, "Blocked", &item_lines(&self.blocked));
        section(&mut md, "Failed verification", failed_verify);
        section(&mut md, "Flaky verification", flaky_verify);

        let agents = activity.unwrap_or_default();
        section(
            &mut md,
            "Agents",
            &agents.iter().map(agent_line).collect::<Vec<_>>(),
        );

        if let Some(goals) = goals {
            section(
                &mut md,
                "Goals",
                &goals
                    .iter()
                    .map(|(goal, used)| goal_line(goal, *used))
                    .collect::<Vec<_>>(),
            );
        }

        let mut ready = self.ready.clone();
        ready.sort_by_key(|i| i.priority.as_str());
        ready.truncate(MAX_UP_NEXT);
        section(&mut md, "Up next", &item_lines(&ready));

        if md.len() == before {
            md.push_str("\nNo activity recorded in this window.\n");
        }

        let turns: u64 = agents.iter().map(|a| a.turns).sum();
        let failed: u64 = agents.iter().map(|a| a.failed).sum();
        let mut summary = format!(
            "{} merged · {} waiting on review · {} waiting on you",
            count(self.merged.len(), "PR"),
            self.in_review.len(),
            needs_you.len()
        );
        if !health.is_empty() {
            let _ = write!(summary, " · {}", count(health.len(), "health problem"));
        }
        if !failed_verify.is_empty() {
            let _ = write!(summary, " · {} failed verify", failed_verify.len());
        }
        if !flaky_verify.is_empty() {
            let _ = write!(summary, " · {} flaky verify", flaky_verify.len());
        }
        if activity.is_some() {
            let turns = usize::try_from(turns).unwrap_or(usize::MAX);
            let _ = write!(
                summary,
                " · {} ({failed} failed)",
                count(turns, "agent turn")
            );
        }
        Report {
            markdown: md,
            summary,
            includes_private_activity: activity.is_some() || goals.is_some(),
        }
    }
}

/// Splits failing verification runs into `(failed, flaky)`: flaky ones also passed at the same
/// `(sha, suite)` within the reporting window.
fn verification_lines(runs: &[VerificationRun]) -> (Vec<String>, Vec<String>) {
    let passed: BTreeSet<(&str, &str)> = runs
        .iter()
        .filter(|r| r.state == VerificationState::Passed)
        .map(|r| (r.sha.as_str(), r.suite.as_str()))
        .collect();
    let (mut failed, mut flaky) = (Vec::new(), Vec::new());
    let mut seen = BTreeSet::new();
    for run in runs {
        if !matches!(
            run.state,
            VerificationState::Failed | VerificationState::TimedOut | VerificationState::Error
        ) || !seen.insert((run.sha.as_str(), run.suite.as_str()))
        {
            continue;
        }
        let short_sha = run.sha.get(..12).unwrap_or(&run.sha);
        let row = format!("{} at `{short_sha}`: {}", md_text(&run.suite), run.state);
        if passed.contains(&(run.sha.as_str(), run.suite.as_str())) {
            flaky.push(row);
        } else {
            failed.push(row);
        }
    }
    (failed, flaky)
}

fn count(n: usize, noun: &str) -> String {
    format!("{n} {noun}{}", if n == 1 { "" } else { "s" })
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Flattens untrusted text to one line and neutralizes characters that could form links, images,
/// HTML tags, or table cells in rendered Markdown.
fn md_text(raw: &str) -> String {
    one_line(raw)
        .chars()
        .map(|c| match c {
            '[' => '(',
            ']' => ')',
            '<' => '‹',
            '>' => '›',
            '|' => '/',
            other => other,
        })
        .collect()
}

pub(crate) fn item_line(item: &WorkItem) -> String {
    let short_id: String = item.id.chars().take(8).collect();
    let pr = item
        .pr_number
        .map_or_else(String::new, |n| format!("#{n} "));
    format!(
        "{pr}{} ({}, `{short_id}`)",
        md_text(&item.title),
        item.priority.as_str()
    )
}

fn item_lines(items: &[&WorkItem]) -> Vec<String> {
    items.iter().map(|i| item_line(i)).collect()
}

fn goal_line(goal: &Goal, used: u64) -> String {
    let turns = usize::try_from(used).unwrap_or(usize::MAX);
    format!(
        "**{}** ({}): {} / {} daily budget",
        md_text(&goal.title),
        goal.status,
        count(turns, "turn"),
        goal.daily_turn_budget
    )
}

/// An agent's cost for the day, saying so when some or all turns reported none.
fn cost_text(activity: &AgentActivity) -> String {
    let covered = activity.cost_reported_turns;
    let usd = activity.cost_usd.as_usd();
    if covered == 0 || usd <= 0.0 {
        return "cost not reported".to_string();
    }
    let amount = if usd < 0.01 {
        "<$0.01".to_string()
    } else {
        format!("${usd:.2}")
    };
    let partial = if covered < activity.turns {
        format!(" ({covered} of {} turns reported)", activity.turns)
    } else {
        String::new()
    };
    format!("{amount} API-equivalent est.{partial}")
}

fn agent_line(activity: &AgentActivity) -> String {
    let turns = usize::try_from(activity.turns).unwrap_or(usize::MAX);
    let mut line = format!(
        "**{}**: {}, {} failed",
        md_text(&activity.agent_id),
        count(turns, "turn"),
        activity.failed
    );
    let _ = write!(line, ", {}", cost_text(activity));
    if let Some(error) = &activity.last_error {
        let error: String = md_text(&redact_secrets(error))
            .chars()
            .take(MAX_ERROR_CHARS)
            .collect();
        let _ = write!(line, ". Last error: {error}");
    }
    line
}

/// Appends a heading and its bullet list; an empty section is left out.
fn section(md: &mut String, title: &str, lines: &[String]) {
    if lines.is_empty() {
        return;
    }
    let _ = write!(md, "\n## {title} ({})\n\n", lines.len());
    for line in lines.iter().take(MAX_LINES) {
        let _ = writeln!(md, "- {line}");
    }
    if lines.len() > MAX_LINES {
        let _ = writeln!(md, "- …and {} more", lines.len() - MAX_LINES);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_agents_cost_is_a_labeled_estimate_or_not_reported() {
        let text = |turns: u64, covered: u64, usd: f64| {
            cost_text(&AgentActivity {
                turns,
                cost_reported_turns: covered,
                cost_usd: bridge_core::UsdCost::from_usd(usd),
                ..AgentActivity::default()
            })
        };
        assert_eq!(text(3, 0, 0.0), "cost not reported");
        assert_eq!(text(3, 3, 0.004), "<$0.01 API-equivalent est.");
        assert_eq!(text(3, 3, 1.5), "$1.50 API-equivalent est.");
        assert_eq!(
            text(3, 2, 1.5),
            "$1.50 API-equivalent est. (2 of 3 turns reported)"
        );
    }

    #[test]
    fn the_window_ends_at_the_latest_report_time() {
        let zone = TimeZone::get("America/Los_Angeles").expect("time zone");
        let at = |text: &str| -> Timestamp { text.parse().expect("timestamp") };
        let bounds = |now: &str, z: &TimeZone, hour: i8, minute: i8| {
            let window = Window::latest(at(now), z, hour, minute).expect("window");
            (window.start, window.end)
        };

        // Before today's report hour (15:00 UTC), the latest due report is yesterday's.
        assert_eq!(
            bounds("2026-12-28T14:59:00Z", &zone, 7, 0),
            (at("2026-12-26T15:00:00Z"), at("2026-12-27T15:00:00Z"))
        );
        assert_eq!(
            bounds("2026-12-28T15:00:00Z", &zone, 7, 0),
            (at("2026-12-27T15:00:00Z"), at("2026-12-28T15:00:00Z"))
        );
        // The day the clocks go forward is 23 hours long.
        assert_eq!(
            bounds("2026-03-08T18:00:00Z", &zone, 7, 0),
            (at("2026-03-07T15:00:00Z"), at("2026-03-08T14:00:00Z"))
        );
        // Per-project UTC schedules honor minutes cleanly.
        assert_eq!(
            bounds("2026-12-28T08:29:00Z", &TimeZone::UTC, 8, 30),
            (at("2026-12-26T08:30:00Z"), at("2026-12-27T08:30:00Z"))
        );
        assert_eq!(
            bounds("2026-12-28T08:30:00Z", &TimeZone::UTC, 8, 30),
            (at("2026-12-27T08:30:00Z"), at("2026-12-28T08:30:00Z"))
        );
    }

    #[test]
    fn md_text_neutralizes_links_html_and_pipes() {
        assert_eq!(
            md_text("![x](https://e/p.png)\n<b>a|b</b>"),
            "!(x)(https://e/p.png) ‹b›a/b‹/b›"
        );
    }
}
