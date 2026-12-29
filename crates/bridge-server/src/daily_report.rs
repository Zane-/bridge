//! Daily report: once a day the hub writes, for each project with news, a markdown file of what
//! merged, what is waiting, what stalled, what needs the owner, what the health watchdog sees wrong
//! and what each agent did.
//!
//! The hub builds it from its own records, so it arrives even when every agent is capped or signed
//! out. The file is an attachment, so it stays in the project's Files, and a `System` message in
//! `#general` announces it. That message is posted with a role the router ignores, so it starts no
//! agent turns.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::sync::Arc;
use std::time::Duration;

use bridge_core::{
    AgentActivity, AgentRole, ApprovalFilter, ApprovalRequest, ApprovalState, BridgeResult,
    BridgeStore, CreateAttachment, DAILY_REPORT_EXTERNAL_REF_PREFIX, ItemFilter, ItemKind,
    ItemStatus, MemberRole, MessageSource, PostMessage, Project, ProjectFilesQuery,
    SYSTEM_AUTHOR_ID, WorkItem, format_timestamp, redact_secrets,
};
use jiff::tz::TimeZone;
use jiff::{Timestamp, ToSpan, civil};
use tokio::sync::watch;
use tracing::{info, warn};

use crate::health_watchdog::find_problems;

/// Local hour the report is due when none is configured.
pub const DEFAULT_DAILY_REPORT_HOUR: i8 = 7;

const CHECK_INTERVAL: Duration = Duration::from_secs(300);
/// An in-progress task untouched this long is reported as stalled.
const STALLED_AFTER_HOURS: i64 = 12;
const MAX_LINES: usize = 30;
const MAX_UP_NEXT: usize = 5;
const MAX_ERROR_CHARS: usize = 160;

/// Publishes each project's report when it falls due, until `shutdown_rx` signals `true`. A report
/// the hub was down for is published at the next start.
pub async fn run_daily_report_worker(
    store: Arc<dyn BridgeStore>,
    hour: i8,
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
                publish_due_reports(store.as_ref(), now, &zone, hour, &mut settled).await;
            }
        }
    }
}

/// The day the latest due report covers: from `hour` one day to `hour` the next, in `zone`.
struct Window {
    start: Timestamp,
    end: Timestamp,
    zone: TimeZone,
}

impl Window {
    fn latest(now: Timestamp, zone: &TimeZone, hour: i8) -> Result<Self, jiff::Error> {
        let at_hour = |date: civil::Date| zone.to_timestamp(date.at(hour, 0, 0, 0));
        let date = local(zone, now).date();
        let today = at_hour(date)?;
        let end_date = if now >= today {
            date
        } else {
            date.yesterday()?
        };
        Ok(Self {
            start: at_hour(end_date.checked_sub(1.day())?)?,
            end: at_hour(end_date)?,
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

/// Publishes the latest due report for every project that has news and none yet, returning how
/// many were published. `settled` remembers the reports already dealt with.
pub async fn publish_due_reports(
    store: &dyn BridgeStore,
    now: Timestamp,
    zone: &TimeZone,
    hour: i8,
    settled: &mut BTreeSet<String>,
) -> usize {
    let window = match Window::latest(now, zone, hour) {
        Ok(window) => window,
        Err(err) => {
            warn!(error = %err, hour, "cannot work out the daily report window");
            return 0;
        }
    };
    let projects = match store.list_projects().await {
        Ok(projects) => projects,
        Err(err) => {
            warn!(error = %err, "daily report could not list projects");
            return 0;
        }
    };
    let mut published = 0;
    for project in projects {
        let date = window.local(window.end).strftime("%Y-%m-%d").to_string();
        let external_ref = format!("{DAILY_REPORT_EXTERNAL_REF_PREFIX}{}:{date}", project.slug);
        if settled.contains(&external_ref) {
            continue;
        }
        match publish_report(store, &project, &window, now, &date, &external_ref).await {
            Ok(posted) => {
                published += usize::from(posted);
                settled.insert(external_ref);
            }
            Err(err) => {
                warn!(project = %project.slug, error = %err, "daily report failed; will retry");
            }
        }
    }
    published
}

async fn publish_report(
    store: &dyn BridgeStore,
    project: &Project,
    window: &Window,
    now: Timestamp,
    date: &str,
    external_ref: &str,
) -> BridgeResult<bool> {
    if store
        .message_exists_by_external_ref(MessageSource::System, external_ref)
        .await?
    {
        return Ok(false);
    }
    let Some(report) = build_report(store, project, window, now).await? else {
        return Ok(false);
    };

    // The file may already be there if the hub stopped before announcing it.
    let filename = format!("daily-report-{date}.md");
    let existing = store
        .list_project_files(ProjectFilesQuery {
            project_slug: project.slug.clone(),
            q: Some(filename.clone()),
            same_project_only: true,
            ..ProjectFilesQuery::default()
        })
        .await?
        .files
        .into_iter()
        .find(|f| f.filename == filename && f.uploader_id == SYSTEM_AUTHOR_ID);
    let url = if let Some(file) = existing {
        file.url
    } else {
        let meta = store
            .create_attachment(CreateAttachment {
                project_slug: project.slug.clone(),
                uploader_id: SYSTEM_AUTHOR_ID.to_string(),
                filename: filename.clone(),
                content_type: "text/markdown".to_string(),
                data: report.markdown.into_bytes(),
            })
            .await?;
        format!("/api/attachments/{}", meta.id)
    };

    let mentions = owner_handles(store).await?;
    let greeting: String = mentions.iter().flat_map(|h| ["@", h, " "]).collect();
    store
        .post_message(PostMessage {
            project_slug: project.slug.clone(),
            channel: "general".to_string(),
            author_id: SYSTEM_AUTHOR_ID.to_string(),
            author_display: Some("Bridge".to_string()),
            // The router starts turns only for hub messages with the `Agent` role.
            author_role: Some(AgentRole::ReadOnly),
            body: format!(
                "{greeting}**Daily report, {}:** {}. [{filename}]({url})",
                window.local(window.end).strftime("%A %B %-d"),
                report.summary
            ),
            mentions,
            source: MessageSource::System,
            external_ref: Some(external_ref.to_string()),
        })
        .await?;
    info!(project = %project.slug, date, "published daily report");
    Ok(true)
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
}

/// Builds the report, or `None` when it would show no news and no card is waiting.
async fn build_report(
    store: &dyn BridgeStore,
    project: &Project,
    window: &Window,
    now: Timestamp,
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
    let approvals = store
        .list_approvals(ApprovalFilter {
            project_slug: Some(project.slug.clone()),
            channel: None,
            state: Some(ApprovalState::Pending),
            limit: Some(200),
        })
        .await?;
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
    let activity = if has_viewers {
        None
    } else {
        Some(
            store
                .project_agent_activity(&project.slug, &since, &until)
                .await?,
        )
    };

    let quiet = activity.as_ref().is_none_or(Vec::is_empty)
        && approvals.is_empty()
        && health.is_empty()
        && !items.iter().any(|i| in_window(&i.updated_at));
    if quiet {
        return Ok(None);
    }

    let stalled_before =
        format_timestamp(now.checked_sub(STALLED_AFTER_HOURS.hours()).unwrap_or(now));
    let sections = Sections::sort(&items, &in_window, &stalled_before);
    Ok(Some(sections.render(
        project,
        window,
        now,
        &approvals,
        &health,
        activity.as_deref(),
    )))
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

impl<'a> Sections<'a> {
    fn sort(
        items: &'a [WorkItem],
        in_window: &impl Fn(&str) -> bool,
        stalled_before: &str,
    ) -> Self {
        let mut sections = Self::default();
        for item in items {
            // `bridge_pr_create` attaches a PR to its task without changing the task's kind.
            let is_pr = item.kind == ItemKind::Pr || item.pr_number.is_some();
            let list = match item.status {
                ItemStatus::Merged if is_pr && in_window(&item.updated_at) => &mut sections.merged,
                ItemStatus::Merged | ItemStatus::Closed
                    if !is_pr && in_window(&item.updated_at) =>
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

    fn render(
        &self,
        project: &Project,
        window: &Window,
        now: Timestamp,
        approvals: &[ApprovalRequest],
        health: &[String],
        activity: Option<&[AgentActivity]>,
    ) -> Report {
        let mut md = format!(
            "# Daily report: {}\n\n{} to {} ({}). Waiting, stalled and blocked work is as of {}.\n",
            project.name,
            window.local(window.start).strftime("%a %b %-d %H:%M"),
            window.local(window.end).strftime("%a %b %-d %H:%M"),
            window.zone.iana_name().unwrap_or("local time"),
            window.local(now).strftime("%a %b %-d %H:%M"),
        );

        let needs_you: Vec<String> = approvals
            .iter()
            .map(|a| {
                format!(
                    "Card from {}: {} (`{}`)",
                    a.requester_id,
                    one_line(&a.title),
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

        let agents = activity.unwrap_or_default();
        section(
            &mut md,
            "Agents",
            &agents.iter().map(agent_line).collect::<Vec<_>>(),
        );

        let mut ready = self.ready.clone();
        ready.sort_by_key(|i| i.priority.as_str());
        ready.truncate(MAX_UP_NEXT);
        section(&mut md, "Up next", &item_lines(&ready));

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
        }
    }
}

fn count(n: usize, noun: &str) -> String {
    format!("{n} {noun}{}", if n == 1 { "" } else { "s" })
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(crate) fn item_line(item: &WorkItem) -> String {
    let short_id: String = item.id.chars().take(8).collect();
    let pr = item
        .pr_number
        .map_or_else(String::new, |n| format!("#{n} "));
    format!(
        "{pr}{} ({}, `{short_id}`)",
        one_line(&item.title),
        item.priority.as_str()
    )
}

fn item_lines(items: &[&WorkItem]) -> Vec<String> {
    items.iter().map(|i| item_line(i)).collect()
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
        activity.agent_id,
        count(turns, "turn"),
        activity.failed
    );
    let _ = write!(line, ", {}", cost_text(activity));
    if let Some(error) = &activity.last_error {
        let error: String = one_line(&redact_secrets(error))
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
    fn the_window_ends_at_the_latest_report_hour() {
        let zone = TimeZone::get("America/Los_Angeles").expect("time zone");
        let at = |text: &str| -> Timestamp { text.parse().expect("timestamp") };
        let bounds = |now: &str| {
            let window = Window::latest(at(now), &zone, 7).expect("window");
            (window.start, window.end)
        };

        // Before today's report hour (15:00 UTC), the latest due report is yesterday's.
        assert_eq!(
            bounds("2026-12-28T14:59:00Z"),
            (at("2026-12-26T15:00:00Z"), at("2026-12-27T15:00:00Z"))
        );
        assert_eq!(
            bounds("2026-12-28T15:00:00Z"),
            (at("2026-12-27T15:00:00Z"), at("2026-12-28T15:00:00Z"))
        );
        // The day the clocks go forward is 23 hours long.
        assert_eq!(
            bounds("2026-03-08T18:00:00Z"),
            (at("2026-03-07T15:00:00Z"), at("2026-03-08T14:00:00Z"))
        );
    }
}
