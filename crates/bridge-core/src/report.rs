//! Daily project reports: settings, schedule rules and the Markdown renderer.
//!
//! A report is an ordinary project attachment, so it shows up in the Files view. The store keeps
//! one index row per `(project_slug, report_date)` that points at the current revision.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use jiff::{SignedDuration, Timestamp, tz::Offset};
use serde::{Deserialize, Serialize};

use crate::{
    ApprovalRequest, BridgeError, BridgeResult, Goal, GoalStatus, ItemKind, ItemStatus,
    VerificationRun, VerificationState, WorkItem, format_timestamp, is_expired, parse_timestamp,
    utc_date_key,
};

/// Time of day (UTC) a project's report runs unless the owner picks another.
pub const DEFAULT_REPORT_TIME_UTC: &str = "08:00";
/// Channel the report summary is posted to unless the owner picks another.
pub const DEFAULT_REPORT_CHANNEL: &str = "general";
/// Default page size when listing reports.
pub const DEFAULT_REPORTS_LIMIT: usize = 30;
/// Largest page of reports returned.
pub const MAX_REPORTS_LIMIT: usize = 366;
/// Longest a report looks back to cover days the hub missed.
const MAX_WINDOW_DAYS: i64 = 7;
/// Hours without an update before unfinished work is called stalled.
const STALE_HOURS: i64 = 24;
/// Most rows listed per section.
const MAX_ROWS: usize = 25;
const MAX_TITLE_CHARS: usize = 120;

/// When and where a project's daily report is produced.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReportSettings {
    /// Owning project.
    pub project_slug: String,
    /// Whether the report runs on schedule.
    pub enabled: bool,
    /// Scheduled time of day, `HH:MM` in UTC.
    pub time_utc: String,
    /// Channel the summary is posted to.
    pub channel: String,
}

impl ReportSettings {
    /// The settings of a project nobody has configured.
    #[must_use]
    pub fn defaults(project_slug: &str) -> Self {
        Self {
            project_slug: project_slug.to_string(),
            enabled: true,
            time_utc: DEFAULT_REPORT_TIME_UTC.to_string(),
            channel: DEFAULT_REPORT_CHANNEL.to_string(),
        }
    }
}

/// A partial change to [`ReportSettings`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateReportSettings {
    /// Turn the schedule on or off.
    #[serde(default)]
    pub enabled: Option<bool>,
    /// New `HH:MM` UTC time.
    #[serde(default)]
    pub time_utc: Option<String>,
    /// New summary channel.
    #[serde(default)]
    pub channel: Option<String>,
}

/// Index entry for one project's report on one UTC date.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DailyReport {
    /// Owning project.
    pub project_slug: String,
    /// UTC calendar date, `YYYY-MM-DD`.
    pub report_date: String,
    /// 1 for the first generation, then one more per regeneration.
    pub revision: u32,
    /// Attachment holding the current Markdown.
    pub attachment_id: String,
    /// Filename of that attachment.
    pub filename: String,
    /// One-line counts, as posted to the channel.
    pub summary: String,
    /// Start of the period covered.
    pub window_start: String,
    /// End of the period covered.
    pub window_end: String,
    /// Channel message announcing this revision, once posted.
    pub message_seq: Option<i64>,
    /// `bridge` for scheduled runs, otherwise who asked for it.
    pub generated_by: String,
    /// When this revision was generated.
    pub created_at: String,
}

/// Input for saving a generated report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SaveDailyReport {
    /// Owning project.
    pub project_slug: String,
    /// UTC calendar date, `YYYY-MM-DD`.
    pub report_date: String,
    /// Start of the period covered.
    pub window_start: String,
    /// End of the period covered.
    pub window_end: String,
    /// One-line counts.
    pub summary: String,
    /// Report body.
    pub markdown: String,
    /// `bridge` or the requesting handle.
    pub generated_by: String,
    /// Replace an existing report for the date with a new revision.
    pub regenerate: bool,
}

/// Dispatched turns one agent took in a report window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentTurnCount {
    /// Agent handle.
    pub agent_id: String,
    /// Turns started, retired claims excluded.
    pub turns: u64,
    /// Of those, turns that failed or timed out.
    pub failed: u64,
}

/// Parses `HH:MM` into minutes after midnight.
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] for anything but a two-digit 24-hour time.
pub fn parse_report_time(value: &str) -> BridgeResult<u16> {
    let invalid = || BridgeError::InvalidInput(format!("time_utc '{value}' must be HH:MM (UTC)"));
    let (hours, minutes) = value.split_once(':').ok_or_else(invalid)?;
    let two_digits = |part: &str| part.len() == 2 && part.bytes().all(|b| b.is_ascii_digit());
    if !two_digits(hours) || !two_digits(minutes) {
        return Err(invalid());
    }
    let hours: u16 = hours.parse().map_err(|_| invalid())?;
    let minutes: u16 = minutes.parse().map_err(|_| invalid())?;
    if hours > 23 || minutes > 59 {
        return Err(invalid());
    }
    Ok(hours * 60 + minutes)
}

/// Validates a summary channel: a plain channel name, not a thread or item.
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] for an empty, long or otherwise unusable name.
pub fn normalize_report_channel(value: &str) -> BridgeResult<String> {
    let channel = value.trim().trim_start_matches('#').to_ascii_lowercase();
    let valid = !channel.is_empty()
        && channel.len() <= 64
        && channel
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if valid {
        Ok(channel)
    } else {
        Err(BridgeError::InvalidInput(format!(
            "channel '{value}' must be 1-64 letters, digits, '-' or '_'"
        )))
    }
}

/// The date whose scheduled report is due at `now`: today once `time_utc` has passed. A hub that
/// was down at the scheduled time catches up later the same day.
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] if `time_utc` is malformed.
pub fn report_due_date(now: Timestamp, time_utc: &str) -> BridgeResult<Option<String>> {
    let at = parse_report_time(time_utc)?;
    let dt = Offset::UTC.to_datetime(now);
    let minute = i64::from(dt.hour()) * 60 + i64::from(dt.minute());
    Ok((minute >= i64::from(at)).then(|| utc_date_key(now)))
}

/// Start of the period a report ending at `now` covers: where the previous report ended, so days
/// don't leave gaps, but at most a week back. Without one, the last 24 hours.
#[must_use]
pub fn report_window_start(now: Timestamp, previous_end: Option<&str>) -> String {
    let back = |hours: i64| {
        now.checked_sub(SignedDuration::from_hours(hours))
            .unwrap_or(now)
    };
    let start = previous_end
        .and_then(|end| parse_timestamp(end).ok())
        .filter(|end| *end < now)
        .map_or_else(|| back(24), |end| end.max(back(MAX_WINDOW_DAYS * 24)));
    format_timestamp(start)
}

/// Everything a report is rendered from. All of it belongs to one project.
#[derive(Debug, Clone, Copy)]
pub struct ReportInput<'a> {
    /// Project display name.
    pub project_name: &'a str,
    /// UTC calendar date.
    pub report_date: &'a str,
    /// Start of the period.
    pub window_start: &'a str,
    /// End of the period.
    pub window_end: &'a str,
    /// Every work item in the project.
    pub items: &'a [WorkItem],
    /// Items that reached `merged` during the period.
    pub merged: &'a [WorkItem],
    /// Pending approval and decision cards.
    pub approvals: &'a [ApprovalRequest],
    /// Verification runs created during the period.
    pub verifications: &'a [VerificationRun],
    /// Dispatched turns per agent during the period.
    pub agent_turns: &'a [AgentTurnCount],
    /// Goals with the turns spent on each during the period.
    pub goals: &'a [(Goal, u64)],
}

/// A rendered report and its one-line summary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderedReport {
    /// Full Markdown document.
    pub markdown: String,
    /// Counts only, so posting it can't mention anyone or quote untrusted text.
    pub summary: String,
}

/// Flattens untrusted text to one line that can't form links, images, HTML, code or table cells.
fn md_text(raw: &str, max_chars: usize) -> String {
    let line = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out: String = line
        .chars()
        .map(|c| match c {
            '[' => '(',
            ']' => ')',
            '<' => '‹',
            '>' => '›',
            '`' => '\'',
            '|' => '/',
            '*' => '∗',
            other => other,
        })
        .take(max_chars)
        .collect();
    if line.chars().count() > max_chars {
        out.push('…');
    }
    out
}

fn section(out: &mut String, title: &str, rows: &[String]) {
    let _ = writeln!(out, "\n## {title} ({})\n", rows.len());
    if rows.is_empty() {
        out.push_str("None.\n");
        return;
    }
    for row in rows.iter().take(MAX_ROWS) {
        let _ = writeln!(out, "- {row}");
    }
    if rows.len() > MAX_ROWS {
        let _ = writeln!(out, "- …and {} more", rows.len() - MAX_ROWS);
    }
}

fn item_row(item: &WorkItem) -> String {
    let label = item
        .pr_number
        .map_or_else(|| item.kind.to_string(), |n| format!("PR #{n}"));
    let owner = item.assignee_id.as_deref().unwrap_or(&item.author_id);
    let draft = if item.is_draft { " (draft)" } else { "" };
    format!(
        "{} {label}: {}{draft} — {}, updated {}",
        item.priority,
        md_text(&item.title, MAX_TITLE_CHARS),
        md_text(owner, 64),
        item.updated_at.get(..10).unwrap_or(&item.updated_at),
    )
}

fn is_stalled(item: &WorkItem, now: Timestamp, stale_before: &str) -> bool {
    match item.status {
        ItemStatus::InProgress => {
            item.updated_at.as_str() < stale_before
                || item
                    .lease_expires_at
                    .as_deref()
                    .is_some_and(|at| is_expired(at, now).unwrap_or(false))
        }
        ItemStatus::Blocked => item.updated_at.as_str() < stale_before,
        _ => false,
    }
}

/// One row per PR, preferring the PR item over a task that carries the same number.
fn merged_rows(merged: &[WorkItem]) -> Vec<String> {
    let mut by_pr: BTreeMap<u64, &WorkItem> = BTreeMap::new();
    let mut without_number = Vec::new();
    for item in merged {
        match item.pr_number {
            Some(number) => {
                let kept = by_pr.entry(number).or_insert(item);
                if item.kind == ItemKind::Pr {
                    *kept = item;
                }
            }
            None if item.kind == ItemKind::Pr => without_number.push(item),
            None => {}
        }
    }
    by_pr
        .into_values()
        .chain(without_number)
        .map(item_row)
        .collect()
}

fn approval_row(card: &ApprovalRequest) -> String {
    let expires = card
        .expires_at
        .as_deref()
        .map_or_else(String::new, |at| format!(", expires {at}"));
    format!(
        "{} ({}): {} — {}, asked by {}{expires}",
        card.kind,
        md_text(&card.action_kind, 64),
        md_text(&card.title, MAX_TITLE_CHARS),
        md_text(&card.target, MAX_TITLE_CHARS),
        md_text(&card.requester_id, 64),
    )
}

/// Splits failing runs into `(failed, flaky)`: flaky ones also passed at the same commit.
fn verification_rows(runs: &[VerificationRun]) -> (Vec<String>, Vec<String>) {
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
        let row = format!(
            "{} at {}: {}",
            md_text(&run.suite, 64),
            run.sha.get(..12).unwrap_or(&run.sha),
            run.state,
        );
        if passed.contains(&(run.sha.as_str(), run.suite.as_str())) {
            flaky.push(row);
        } else {
            failed.push(row);
        }
    }
    (failed, flaky)
}

/// Renders one project's report.
#[must_use]
pub fn render_daily_report(input: &ReportInput<'_>) -> RenderedReport {
    let now = parse_timestamp(input.window_end).unwrap_or(Timestamp::UNIX_EPOCH);
    let stale_before = format_timestamp(
        now.checked_sub(SignedDuration::from_hours(STALE_HOURS))
            .unwrap_or(now),
    );
    let rows_where = |keep: &dyn Fn(&WorkItem) -> bool| -> Vec<String> {
        input
            .items
            .iter()
            .filter(|item| keep(item))
            .map(item_row)
            .collect()
    };
    let merged = merged_rows(input.merged);
    let cards: Vec<String> = input.approvals.iter().map(approval_row).collect();
    let approved = rows_where(&|i| i.status == ItemStatus::Approved);
    let in_review = rows_where(&|i| i.status == ItemStatus::InReview);
    let changes = rows_where(&|i| i.status == ItemStatus::ChangesRequested);
    let stalled = rows_where(&|i| is_stalled(i, now, &stale_before));
    let (failed, flaky) = verification_rows(input.verifications);
    let turns: u64 = input.agent_turns.iter().map(|a| a.turns).sum();

    let summary = format!(
        "{} merged · {} in review · {} changes requested · {} stalled · {} waiting on you · \
         {} failed / {} flaky verify · {turns} agent turns",
        merged.len(),
        in_review.len(),
        changes.len(),
        stalled.len(),
        cards.len() + approved.len(),
        failed.len(),
        flaky.len(),
    );

    let mut out = format!(
        "# Daily report: {} — {}\n\nCovers {} to {} (UTC). Item and approval sections show the \
         state when the report was generated.\n\n{summary}\n",
        md_text(input.project_name, MAX_TITLE_CHARS),
        input.report_date,
        input.window_start,
        input.window_end,
    );
    section(&mut out, "Merged", &merged);
    section(&mut out, "Pending approvals and decisions", &cards);
    section(&mut out, "Approved, waiting to merge", &approved);
    section(&mut out, "In review", &in_review);
    section(&mut out, "Changes requested", &changes);
    section(&mut out, "Stalled or blocked for a day", &stalled);
    section(&mut out, "Failed verification", &failed);
    section(&mut out, "Flaky verification", &flaky);

    let _ = writeln!(out, "\n## Agent turns ({turns})\n");
    if input.agent_turns.is_empty() {
        out.push_str("None.\n");
    } else {
        out.push_str("| Agent | Turns | Failed |\n| --- | --- | --- |\n");
        for agent in input.agent_turns {
            let _ = writeln!(
                out,
                "| {} | {} | {} |",
                md_text(&agent.agent_id, 64),
                agent.turns,
                agent.failed
            );
        }
    }

    let goals: Vec<&(Goal, u64)> = input
        .goals
        .iter()
        .filter(|(goal, used)| {
            *used > 0
                || matches!(
                    goal.status,
                    GoalStatus::Active | GoalStatus::Paused | GoalStatus::Stalled
                )
        })
        .collect();
    let _ = writeln!(out, "\n## Goals ({})\n", goals.len());
    if goals.is_empty() {
        out.push_str("None.\n");
    } else {
        out.push_str("| Goal | Status | Turns | Daily budget |\n| --- | --- | --- | --- |\n");
        for (goal, used) in goals {
            let _ = writeln!(
                out,
                "| {} | {} | {used} | {} |",
                md_text(&goal.title, MAX_TITLE_CHARS),
                goal.status,
                goal.daily_turn_budget
            );
        }
    }

    RenderedReport {
        markdown: out,
        summary,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(value: &str) -> Timestamp {
        parse_timestamp(value).unwrap()
    }

    #[test]
    fn report_time_accepts_only_24_hour_hh_mm() {
        assert_eq!(parse_report_time("00:00"), Ok(0));
        assert_eq!(parse_report_time("23:59"), Ok(1439));
        for bad in ["24:00", "12:60", "8:00", "08:0", "+8:00", "0800", ""] {
            assert!(parse_report_time(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_report_is_due_once_its_time_has_passed() {
        let due = |now: &str| report_due_date(at(now), "08:30").unwrap();
        assert_eq!(due("2026-03-04T08:29:59.000Z"), None);
        assert_eq!(
            due("2026-03-04T08:30:00.000Z").as_deref(),
            Some("2026-03-04")
        );
        assert_eq!(
            due("2026-03-04T23:59:00.000Z").as_deref(),
            Some("2026-03-04")
        );
    }

    #[test]
    fn windows_follow_the_previous_report_for_up_to_a_week() {
        let now = at("2026-03-10T08:00:00.000Z");
        let start = |previous| report_window_start(now, previous);
        assert_eq!(start(None), "2026-03-09T08:00:00.000Z");
        assert_eq!(
            start(Some("2026-03-07T08:00:00.000Z")),
            "2026-03-07T08:00:00.000Z"
        );
        assert_eq!(
            start(Some("2026-01-01T00:00:00.000Z")),
            "2026-03-03T08:00:00.000Z"
        );
        assert_eq!(
            start(Some("2026-04-01T00:00:00.000Z")),
            "2026-03-09T08:00:00.000Z"
        );
    }

    #[test]
    fn untrusted_text_cannot_form_links_images_or_table_cells() {
        assert_eq!(
            md_text("![x](https://e/p.png)\n## <b>`a|b`</b>", 80),
            "!(x)(https://e/p.png) ## ‹b›'a/b'‹/b›"
        );
        assert_eq!(md_text("abcd", 3), "abc…");
    }

    #[test]
    fn channels_are_plain_names() {
        assert_eq!(normalize_report_channel("#Ops-1").unwrap(), "ops-1");
        for bad in ["", "thread:1", "item:1", "a b"] {
            assert!(normalize_report_channel(bad).is_err(), "{bad}");
        }
    }
}
