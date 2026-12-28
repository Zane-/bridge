//! Daily report index, settings, and the queries only reports need.

use bridge_core::{
    AgentTurnCount, BridgeResult, CreateAttachment, DailyReport, MAX_REPORTS_LIMIT, ReportSettings,
    SYSTEM_AUTHOR_ID, SaveDailyReport, UpdateReportSettings, WorkItem, normalize_report_channel,
    now_rfc3339, parse_report_time,
};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};

use crate::attachments::insert_attachment;
use crate::helpers::{i64_to_u64, map_sqlite_err, require_non_empty, usize_to_i64};

const REPORT_SELECT: &str = "
    SELECT r.project_slug, r.report_date, r.revision, r.attachment_id, a.filename, r.summary,
           r.window_start, r.window_end, r.message_seq, r.generated_by, r.created_at
    FROM daily_reports r JOIN attachments a ON a.id = r.attachment_id";

fn row_to_report(row: &Row<'_>) -> rusqlite::Result<DailyReport> {
    Ok(DailyReport {
        project_slug: row.get(0)?,
        report_date: row.get(1)?,
        revision: row.get(2)?,
        attachment_id: row.get(3)?,
        filename: row.get(4)?,
        summary: row.get(5)?,
        window_start: row.get(6)?,
        window_end: row.get(7)?,
        message_seq: row.get(8)?,
        generated_by: row.get(9)?,
        created_at: row.get(10)?,
    })
}

pub(crate) fn get_report_settings(
    conn: &Connection,
    project_slug: &str,
) -> BridgeResult<ReportSettings> {
    let slug = require_non_empty("project_slug", project_slug)?;
    let stored = conn
        .query_row(
            "SELECT enabled, time_utc, channel FROM daily_report_settings WHERE project_slug = ?1",
            params![slug],
            |row| {
                Ok(ReportSettings {
                    project_slug: slug.to_string(),
                    enabled: row.get(0)?,
                    time_utc: row.get(1)?,
                    channel: row.get(2)?,
                })
            },
        )
        .optional()
        .map_err(|err| map_sqlite_err("query daily_report_settings", &err))?;
    Ok(stored.unwrap_or_else(|| ReportSettings::defaults(slug)))
}

pub(crate) fn update_report_settings(
    conn: &mut Connection,
    project_slug: &str,
    update: UpdateReportSettings,
) -> BridgeResult<ReportSettings> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin update_report_settings tx", &err))?;
    let mut settings = get_report_settings(&tx, project_slug)?;
    if let Some(enabled) = update.enabled {
        settings.enabled = enabled;
    }
    if let Some(time) = update.time_utc {
        let time = time.trim();
        parse_report_time(time)?;
        settings.time_utc = time.to_string();
    }
    if let Some(channel) = update.channel {
        settings.channel = normalize_report_channel(&channel)?;
    }
    tx.execute(
        "INSERT INTO daily_report_settings (project_slug, enabled, time_utc, channel)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (project_slug) DO UPDATE SET
             enabled = excluded.enabled, time_utc = excluded.time_utc, channel = excluded.channel",
        params![
            settings.project_slug,
            settings.enabled,
            settings.time_utc,
            settings.channel
        ],
    )
    .map_err(|err| map_sqlite_err("upsert daily_report_settings", &err))?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit update_report_settings tx", &err))?;
    Ok(settings)
}

pub(crate) fn list_daily_reports(
    conn: &Connection,
    project_slug: &str,
    limit: usize,
) -> BridgeResult<Vec<DailyReport>> {
    let limit = usize_to_i64("limit", limit.clamp(1, MAX_REPORTS_LIMIT))?;
    let mut stmt = conn
        .prepare(&format!(
            "{REPORT_SELECT} WHERE r.project_slug = ?1 ORDER BY r.report_date DESC LIMIT ?2"
        ))
        .map_err(|err| map_sqlite_err("prepare list_daily_reports", &err))?;
    let rows = stmt
        .query_map(params![project_slug, limit], row_to_report)
        .map_err(|err| map_sqlite_err("query list_daily_reports", &err))?;
    rows.collect::<Result<_, _>>()
        .map_err(|err| map_sqlite_err("read daily report", &err))
}

pub(crate) fn get_daily_report(
    conn: &Connection,
    project_slug: &str,
    report_date: &str,
) -> BridgeResult<Option<DailyReport>> {
    conn.query_row(
        &format!("{REPORT_SELECT} WHERE r.project_slug = ?1 AND r.report_date = ?2"),
        params![project_slug, report_date],
        row_to_report,
    )
    .optional()
    .map_err(|err| map_sqlite_err("query daily report", &err))
}

/// Saves a report revision. A regeneration adds a new attachment and repoints the index, so
/// links to earlier revisions keep working.
pub(crate) fn save_daily_report(
    conn: &mut Connection,
    input: &SaveDailyReport,
) -> BridgeResult<(DailyReport, bool)> {
    let project = require_non_empty("project_slug", &input.project_slug)?;
    let date = require_non_empty("report_date", &input.report_date)?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin save_daily_report tx", &err))?;
    let existing = get_daily_report(&tx, project, date)?;
    if let Some(ref report) = existing
        && !input.regenerate
    {
        return Ok((report.clone(), false));
    }
    let revision = existing.map_or(1, |report| report.revision.saturating_add(1));
    let suffix = if revision > 1 {
        format!("-r{revision}")
    } else {
        String::new()
    };
    let attachment = insert_attachment(
        &tx,
        &CreateAttachment {
            project_slug: project.to_string(),
            uploader_id: SYSTEM_AUTHOR_ID.to_string(),
            filename: format!("daily-report-{date}{suffix}.md"),
            content_type: "text/markdown".to_string(),
            data: input.markdown.clone().into_bytes(),
        },
    )?;
    let report = DailyReport {
        project_slug: project.to_string(),
        report_date: date.to_string(),
        revision,
        attachment_id: attachment.id,
        filename: attachment.filename,
        summary: input.summary.clone(),
        window_start: input.window_start.clone(),
        window_end: input.window_end.clone(),
        message_seq: None,
        generated_by: input.generated_by.clone(),
        created_at: now_rfc3339(),
    };
    tx.execute(
        "INSERT OR REPLACE INTO daily_reports (
             project_slug, report_date, revision, attachment_id, summary, window_start,
             window_end, message_seq, generated_by, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, ?8, ?9)",
        params![
            report.project_slug,
            report.report_date,
            report.revision,
            report.attachment_id,
            report.summary,
            report.window_start,
            report.window_end,
            report.generated_by,
            report.created_at,
        ],
    )
    .map_err(|err| map_sqlite_err("upsert daily report", &err))?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit save_daily_report tx", &err))?;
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
    since: &str,
    until: &str,
) -> BridgeResult<Vec<WorkItem>> {
    let mut stmt = conn
        .prepare(
            "SELECT w.id FROM item_merge_times m JOIN work_items w ON w.id = m.item_id
             WHERE w.project_slug = ?1 AND w.status = 'merged'
               AND m.merged_at >= ?2 AND m.merged_at < ?3
             ORDER BY m.merged_at, w.id",
        )
        .map_err(|err| map_sqlite_err("prepare merged items", &err))?;
    let ids: Vec<String> = stmt
        .query_map(params![project_slug, since, until], |row| row.get(0))
        .and_then(Iterator::collect)
        .map_err(|err| map_sqlite_err("query merged items", &err))?;
    let mut items = Vec::with_capacity(ids.len());
    for id in ids {
        if let Some(item) = crate::items::get_item(conn, &id)? {
            items.push(item);
        }
    }
    Ok(items)
}

pub(crate) fn count_dispatch_turns_by_agent(
    conn: &Connection,
    project_slug: &str,
    since: &str,
    until: &str,
) -> BridgeResult<Vec<AgentTurnCount>> {
    let mut stmt = conn
        .prepare(
            "SELECT agent_id, COUNT(*), SUM(state IN ('failed', 'timed_out'))
             FROM dispatch_runs
             WHERE project_slug = ?1 AND started_at >= ?2 AND started_at < ?3
               AND state NOT IN ('retired', 'queued')
             GROUP BY agent_id ORDER BY COUNT(*) DESC, agent_id",
        )
        .map_err(|err| map_sqlite_err("prepare turns by agent", &err))?;
    let rows: Vec<(String, i64, i64)> = stmt
        .query_map(params![project_slug, since, until], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .and_then(Iterator::collect)
        .map_err(|err| map_sqlite_err("query turns by agent", &err))?;
    rows.into_iter()
        .map(|(agent_id, turns, failed)| {
            Ok(AgentTurnCount {
                agent_id,
                turns: i64_to_u64("turns", turns)?,
                failed: i64_to_u64("failed", failed)?,
            })
        })
        .collect()
}
