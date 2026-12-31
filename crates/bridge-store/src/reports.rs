//! Daily report index, per-project settings, and merge-time lookup queries.

use std::path::Path;

use bridge_core::{
    BridgeResult, DailyReport, MAX_REPORTS_LIMIT, ReportSettings, SaveDailyReport,
    UpdateReportSettings, WorkItem, normalize_report_channel, now_rfc3339, parse_report_time,
};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};

use crate::attachments::{PreparedAttachment, insert_prepared_attachment_in_tx, sanitize_filename};
use crate::helpers::{map_sqlite_err, require_non_empty, usize_to_i64};

const REPORT_SELECT: &str = "
    SELECT r.project_slug, r.report_date, r.revision, r.attachment_id, a.filename, r.summary,
           r.window_start, r.window_end, r.channel, r.message_seq, r.generated_by, r.created_at,
           r.includes_private_activity
    FROM daily_reports r JOIN attachments a ON a.id = r.attachment_id";

const REPORT_INDEX_SELECT: &str = "
    SELECT r.project_slug, r.report_date, r.revision, r.attachment_id, COALESCE(a.filename, ''),
           r.summary, r.window_start, r.window_end, r.channel, r.message_seq, r.generated_by,
           r.created_at, r.includes_private_activity
    FROM daily_reports r LEFT JOIN attachments a ON a.id = r.attachment_id";

fn default_report_filename(date: &str, revision: u32) -> String {
    let suffix = if revision > 1 {
        format!("-r{revision}")
    } else {
        String::new()
    };
    sanitize_filename(&format!("daily-report-{date}{suffix}.md"))
}

fn row_to_report(row: &Row<'_>) -> rusqlite::Result<DailyReport> {
    let report_date: String = row.get(1)?;
    let revision: u32 = row.get(2)?;
    let raw_filename: String = row.get(4)?;
    let filename = if raw_filename.is_empty() {
        default_report_filename(&report_date, revision)
    } else {
        raw_filename
    };
    let includes_private: i64 = row.get(12)?;
    Ok(DailyReport {
        project_slug: row.get(0)?,
        report_date,
        revision,
        attachment_id: row.get(3)?,
        filename,
        summary: row.get(5)?,
        window_start: row.get(6)?,
        window_end: row.get(7)?,
        channel: row.get(8)?,
        message_seq: row.get(9)?,
        generated_by: row.get(10)?,
        includes_private_activity: includes_private != 0,
        created_at: row.get(11)?,
    })
}

fn normalize_slug(raw: &str) -> BridgeResult<String> {
    Ok(require_non_empty("project_slug", raw)?.to_ascii_lowercase())
}

pub(crate) fn get_report_settings(
    conn: &Connection,
    project_slug: &str,
) -> BridgeResult<ReportSettings> {
    let project = normalize_slug(project_slug)?;
    let row = conn
        .query_row(
            "SELECT enabled, time_utc, channel FROM daily_report_settings WHERE project_slug = ?1",
            params![project],
            |row| {
                let enabled: i64 = row.get(0)?;
                Ok(ReportSettings {
                    project_slug: project.clone(),
                    enabled: enabled != 0,
                    time_utc: row.get(1)?,
                    channel: row.get(2)?,
                })
            },
        )
        .optional()
        .map_err(|err| map_sqlite_err("get report settings", &err))?;
    Ok(row.unwrap_or_else(|| ReportSettings::defaults(&project)))
}

pub(crate) fn update_report_settings(
    conn: &mut Connection,
    project_slug: &str,
    update: &UpdateReportSettings,
) -> BridgeResult<ReportSettings> {
    let project = normalize_slug(project_slug)?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin update_report_settings tx", &err))?;
    let mut settings = get_report_settings(&tx, &project)?;
    if let Some(enabled) = update.enabled {
        settings.enabled = enabled;
    }
    if let Some(ref time_patch) = update.time_utc {
        settings.time_utc = match time_patch {
            Some(raw) => {
                let trimmed = raw.trim();
                parse_report_time(trimmed)?;
                Some(trimmed.to_string())
            }
            None => None,
        };
    }
    if let Some(ref channel) = update.channel {
        settings.channel = normalize_report_channel(channel)?;
    }
    tx.execute(
        "INSERT OR REPLACE INTO daily_report_settings (project_slug, enabled, time_utc, channel)
         VALUES (?1, ?2, ?3, ?4)",
        params![
            settings.project_slug,
            i64::from(settings.enabled),
            settings.time_utc,
            settings.channel,
        ],
    )
    .map_err(|err| map_sqlite_err("upsert report settings", &err))?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit update_report_settings tx", &err))?;
    Ok(settings)
}

pub(crate) fn get_daily_report(
    conn: &Connection,
    project_slug: &str,
    report_date: &str,
) -> BridgeResult<Option<DailyReport>> {
    let project = normalize_slug(project_slug)?;
    let date = require_non_empty("report_date", report_date)?;
    let sql = format!("{REPORT_INDEX_SELECT} WHERE r.project_slug = ?1 AND r.report_date = ?2");
    conn.query_row(&sql, params![project, date], row_to_report)
        .optional()
        .map_err(|err| map_sqlite_err("get daily report", &err))
}

pub(crate) fn get_daily_report_before(
    conn: &Connection,
    project_slug: &str,
    before_date: &str,
) -> BridgeResult<Option<DailyReport>> {
    let project = normalize_slug(project_slug)?;
    let before = require_non_empty("before_date", before_date)?;
    let sql = format!(
        "{REPORT_INDEX_SELECT} WHERE r.project_slug = ?1 AND r.report_date < ?2
         ORDER BY r.report_date DESC LIMIT 1"
    );
    conn.query_row(&sql, params![project, before], row_to_report)
        .optional()
        .map_err(|err| map_sqlite_err("get daily report before", &err))
}

pub(crate) fn latest_daily_report_end(
    conn: &Connection,
    project_slug: &str,
) -> BridgeResult<Option<String>> {
    let project = normalize_slug(project_slug)?;
    let mut stmt = conn
        .prepare("SELECT window_end FROM daily_reports WHERE project_slug = ?1")
        .map_err(|err| map_sqlite_err("prepare latest_daily_report_end", &err))?;
    let rows = stmt
        .query_map(params![project], |row| row.get::<_, String>(0))
        .map_err(|err| map_sqlite_err("query latest_daily_report_end", &err))?;
    let mut latest: Option<(jiff::Timestamp, String)> = None;
    for row in rows {
        let raw = row.map_err(|err| map_sqlite_err("read daily report window_end", &err))?;
        let Ok(ts) = bridge_core::parse_timestamp(&raw) else {
            continue;
        };
        if latest.as_ref().is_none_or(|(best, _)| ts > *best) {
            latest = Some((ts, raw));
        }
    }
    Ok(latest.map(|(_, raw)| raw))
}

pub(crate) fn list_daily_reports(
    conn: &Connection,
    project_slug: &str,
    limit: usize,
) -> BridgeResult<Vec<DailyReport>> {
    let project = normalize_slug(project_slug)?;
    let limit = usize_to_i64("limit", limit.clamp(1, MAX_REPORTS_LIMIT))?;
    let sql =
        format!("{REPORT_SELECT} WHERE r.project_slug = ?1 ORDER BY r.report_date DESC LIMIT ?2");
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|err| map_sqlite_err("prepare list_daily_reports", &err))?;
    stmt.query_map(params![project, limit], row_to_report)
        .and_then(Iterator::collect)
        .map_err(|err| map_sqlite_err("list daily reports", &err))
}

pub(crate) fn list_unannounced_daily_reports(conn: &Connection) -> BridgeResult<Vec<DailyReport>> {
    let sql = format!("{REPORT_SELECT} WHERE r.message_seq IS NULL ORDER BY r.created_at ASC");
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|err| map_sqlite_err("prepare list_unannounced_daily_reports", &err))?;
    stmt.query_map([], row_to_report)
        .and_then(Iterator::collect)
        .map_err(|err| map_sqlite_err("list unannounced daily reports", &err))
}

/// Atomically persists a report attachment and updates `(project_slug, report_date)`.
///
/// Determines the exact revision inside the `IMMEDIATE` transaction so concurrent writers cannot
/// collide on revision numbers, and updates `prepared.meta.filename` before inserting.
pub(crate) fn save_daily_report(
    conn: &mut Connection,
    input: &SaveDailyReport,
    mut prepared: PreparedAttachment,
    inline_data: &[u8],
    staged_blob: Option<(&Path, &Path)>,
    max_total_bytes: u64,
) -> BridgeResult<(DailyReport, bool)> {
    let project = normalize_slug(&input.project_slug)?;
    let date = require_non_empty("report_date", &input.report_date)?;
    let channel = normalize_report_channel(&input.channel)?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin save_daily_report tx", &err))?;
    let existing = get_daily_report(&tx, &project, date)?;
    if let Some(ref report) = existing
        && !input.regenerate
    {
        return Ok((report.clone(), false));
    }
    let revision = existing.map_or(1, |report| report.revision.saturating_add(1));
    prepared.meta.project_slug.clone_from(&project);
    prepared.meta.filename = default_report_filename(date, revision);
    prepared.meta.includes_private_activity = input.includes_private_activity;
    let (attachment, moved_to) = insert_prepared_attachment_in_tx(
        &tx,
        &prepared,
        inline_data,
        staged_blob,
        max_total_bytes,
    )?;
    let report = DailyReport {
        project_slug: project,
        report_date: date.to_string(),
        revision,
        attachment_id: attachment.id,
        filename: attachment.filename,
        summary: input.summary.clone(),
        window_start: input.window_start.clone(),
        window_end: input.window_end.clone(),
        channel,
        message_seq: None,
        generated_by: input.generated_by.clone(),
        includes_private_activity: input.includes_private_activity,
        created_at: now_rfc3339(),
    };
    if let Err(err) = tx.execute(
        "INSERT OR REPLACE INTO daily_reports (
             project_slug, report_date, revision, attachment_id, summary, window_start,
             window_end, channel, message_seq, generated_by, includes_private_activity, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, NULL, ?9, ?10, ?11)",
        params![
            report.project_slug,
            report.report_date,
            report.revision,
            report.attachment_id,
            report.summary,
            report.window_start,
            report.window_end,
            report.channel,
            report.generated_by,
            i64::from(report.includes_private_activity),
            report.created_at,
        ],
    ) {
        if let Some(final_path) = moved_to {
            let _ = std::fs::remove_file(final_path);
        }
        return Err(map_sqlite_err("upsert daily report", &err));
    }
    if let Err(err) = tx.commit() {
        if let Some(final_path) = moved_to {
            let _ = std::fs::remove_file(final_path);
        }
        return Err(map_sqlite_err("commit save_daily_report tx", &err));
    }
    Ok((report, true))
}

pub(crate) fn set_daily_report_message(
    conn: &Connection,
    attachment_id: &str,
    message_seq: i64,
) -> BridgeResult<()> {
    conn.execute(
        "UPDATE daily_reports SET message_seq = ?2 WHERE attachment_id = ?1",
        params![attachment_id, message_seq],
    )
    .map_err(|err| map_sqlite_err("set daily report message", &err))?;
    Ok(())
}

pub(crate) fn list_items_merged_between(
    conn: &Connection,
    project_slug: &str,
    since_iso: &str,
    until_iso: &str,
) -> BridgeResult<Vec<WorkItem>> {
    let project = normalize_slug(project_slug)?;
    let mut stmt = conn
        .prepare(
            "SELECT w.id FROM item_merge_times m JOIN work_items w ON w.id = m.item_id
             WHERE w.project_slug = ?1 AND w.status = 'merged'
               AND m.merged_at >= ?2 AND m.merged_at < ?3
             ORDER BY m.merged_at, w.id",
        )
        .map_err(|err| map_sqlite_err("prepare list_items_merged_between", &err))?;
    let ids: Vec<String> = stmt
        .query_map(params![project, since_iso, until_iso], |row| row.get(0))
        .and_then(Iterator::collect)
        .map_err(|err| map_sqlite_err("query list_items_merged_between", &err))?;
    let mut items = Vec::with_capacity(ids.len());
    for id in ids {
        if let Some(item) = crate::items::get_item(conn, &id)? {
            items.push(item);
        }
    }
    Ok(items)
}
