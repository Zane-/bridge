//! Daily project reports: schedule settings, index metadata, and validation helpers.
//!
//! Each report is stored as an ordinary project attachment so it appears in the project's Files.
//! The store keeps one index row per `(project_slug, report_date)` pointing at the latest revision.

use serde::{Deserialize, Serialize};

use crate::{BridgeError, BridgeResult};

/// Default channel for daily report announcements when a project has not configured one.
pub const DEFAULT_REPORT_CHANNEL: &str = "general";
/// Default page size when listing daily reports.
pub const DEFAULT_REPORTS_LIMIT: usize = 30;
/// Maximum page size when listing daily reports.
pub const MAX_REPORTS_LIMIT: usize = 366;

/// Per-project schedule and delivery settings for the hub-written daily report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReportSettings {
    /// Owning project slug (lowercase).
    pub project_slug: String,
    /// Whether the scheduled daily report is enabled for this project.
    pub enabled: bool,
    /// Optional custom UTC time (`HH:MM`). When `None`, follows `--daily-report-hour` in hub
    /// local time.
    pub time_utc: Option<String>,
    /// Plain channel name where report summaries are announced.
    pub channel: String,
}

impl ReportSettings {
    /// Default settings for a project with no row in `daily_report_settings`.
    #[must_use]
    pub fn defaults(project_slug: &str) -> Self {
        Self {
            project_slug: project_slug.trim().to_ascii_lowercase(),
            enabled: true,
            time_utc: None,
            channel: DEFAULT_REPORT_CHANNEL.to_string(),
        }
    }
}

/// Merge-patch update for [`ReportSettings`].
///
/// An omitted field stays unchanged; `time_utc: null` resets the schedule back to the hub default
/// hour (in hub local time).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(clippy::option_option)]
pub struct UpdateReportSettings {
    /// Enable or disable scheduled reports for this project.
    #[serde(default)]
    pub enabled: Option<bool>,
    /// Custom `HH:MM` UTC time, or explicit `null` to follow the hub default hour.
    #[serde(default, deserialize_with = "crate::store::tri_state")]
    pub time_utc: Option<Option<String>>,
    /// Plain channel name where summaries are announced.
    #[serde(default)]
    pub channel: Option<String>,
}

/// Index record for one project's daily report on a given date.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DailyReport {
    /// Owning project slug (lowercase).
    pub project_slug: String,
    /// Calendar date key (`YYYY-MM-DD`, UTC when `time_utc` is set, else hub local date).
    pub report_date: String,
    /// `1` for the first generation, incrementing on each regeneration.
    pub revision: u32,
    /// Attachment ID holding the current Markdown body.
    pub attachment_id: String,
    /// Attachment filename (e.g. `daily-report-2026-12-29.md` or `-r2.md`).
    pub filename: String,
    /// Concise summary line posted with the announcement.
    pub summary: String,
    /// Inclusive RFC 3339 start of the reporting window.
    pub window_start: String,
    /// Exclusive RFC 3339 end of the reporting window.
    pub window_end: String,
    /// Channel where this revision is announced.
    pub channel: String,
    /// Announcement message sequence once posted.
    pub message_seq: Option<i64>,
    /// `bridge` for scheduled reports, or the requesting admin handle for manual runs.
    pub generated_by: String,
    /// Whether this report contains agent run or goal turn data (defaults `true` for pre-migration
    /// rows so Viewers added later never read unverified historical reports).
    pub includes_private_activity: bool,
    /// RFC 3339 timestamp when this revision was created.
    pub created_at: String,
}

/// Input for persisting a generated daily report and its attachment atomically.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SaveDailyReport {
    /// Owning project slug.
    pub project_slug: String,
    /// Calendar date key (`YYYY-MM-DD`).
    pub report_date: String,
    /// Inclusive RFC 3339 start of the reporting window.
    pub window_start: String,
    /// Exclusive RFC 3339 end of the reporting window.
    pub window_end: String,
    /// Concise summary line.
    pub summary: String,
    /// Full Markdown report body.
    pub markdown: String,
    /// Channel where this revision will be announced.
    pub channel: String,
    /// `bridge` or the requesting admin handle.
    pub generated_by: String,
    /// Whether the rendered report includes agent run or goal turn data.
    pub includes_private_activity: bool,
    /// When `true`, creates a new revision even if a report for `report_date` already exists.
    pub regenerate: bool,
}

/// Parses a strict two-digit 24-hour `HH:MM` time into `(hour, minute)`.
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] for anything other than `00:00`..=`23:59`.
pub fn parse_report_time(value: &str) -> BridgeResult<(i8, i8)> {
    let invalid = || BridgeError::InvalidInput(format!("time_utc '{value}' must be HH:MM (UTC)"));
    let (hours, minutes) = value.split_once(':').ok_or_else(invalid)?;
    let two_digits = |part: &str| part.len() == 2 && part.bytes().all(|b| b.is_ascii_digit());
    if !two_digits(hours) || !two_digits(minutes) {
        return Err(invalid());
    }
    let hour: i8 = hours.parse().map_err(|_| invalid())?;
    let minute: i8 = minutes.parse().map_err(|_| invalid())?;
    if !(0..=23).contains(&hour) || !(0..=59).contains(&minute) {
        return Err(invalid());
    }
    Ok((hour, minute))
}

/// Validates and normalizes a report announcement channel to a plain channel name.
///
/// Rejects `item:*`, `thread:*`, whitespace, and non-ASCII names so every accepted channel is also
/// valid for `post_message`.
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] if `value` is not a valid plain channel name.
pub fn normalize_report_channel(value: &str) -> BridgeResult<String> {
    let channel = value.trim().trim_start_matches('#').to_ascii_lowercase();
    let first_ok = channel
        .as_bytes()
        .first()
        .is_some_and(u8::is_ascii_alphanumeric);
    let rest_ok = channel
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_');
    if first_ok && rest_ok && channel.len() <= 64 {
        Ok(channel)
    } else {
        Err(BridgeError::InvalidInput(format!(
            "channel '{value}' must be 1-64 lowercase letters, digits, '-' or '_', starting with a letter or digit"
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_time_accepts_only_24_hour_hh_mm() {
        assert_eq!(parse_report_time("00:00"), Ok((0, 0)));
        assert_eq!(parse_report_time("08:30"), Ok((8, 30)));
        assert_eq!(parse_report_time("23:59"), Ok((23, 59)));
        for bad in [
            "24:00", "12:60", "8:00", "08:0", "+8:00", "0800", "", "-1:00",
        ] {
            assert!(parse_report_time(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn report_channel_accepts_only_plain_names() {
        assert_eq!(normalize_report_channel("#Ops-1").unwrap(), "ops-1");
        assert_eq!(normalize_report_channel("  general ").unwrap(), "general");
        for bad in ["", "#", "thread:1", "item:1", "a b", "-leading", "_leading"] {
            assert!(normalize_report_channel(bad).is_err(), "{bad}");
        }
        let long = "a".repeat(65);
        assert!(normalize_report_channel(&long).is_err());
    }
}
