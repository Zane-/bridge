//! SQLite persistence for structured Goal check-in rounds and atomic hub-measured finalization.

use std::collections::BTreeSet;

use bridge_core::{
    ApprovalKind, ApprovalRequest, ApprovalState, BridgeError, BridgeResult, CreateApproval,
    CreateGoalCheckin, CreateThread, DEFAULT_GOAL_CHECKINS_LIMIT, DEFAULT_THREAD_CATEGORY,
    FinalizeGoalCheckin, ForumThread, GOAL_CHECKIN_EXTERNAL_REF_PREFIX, Goal, GoalCheckin,
    GoalCheckinActivityContext, GoalCheckinHistory, GoalCheckinStatus, GoalCheckinTrigger,
    GoalDirection, GoalEvidence, GoalKind, GoalStatus, GoalStopReason, MAX_GOAL_CHECKINS_LIMIT,
    MessageSource, PostMessage, SYSTEM_AUTHOR_ID, evaluate_goal_checkin_with_activity,
    format_timestamp, goal_observed_value, goal_target_met, is_full_commit_sha, now_rfc3339,
    now_utc, resolve_goal_decision_transition, validate_checkin_summary, validate_finite_number,
};
use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params, params_from_iter};
use uuid::Uuid;

use crate::approvals::{
    cancel_pending_goal_decision_cards_in_tx, create_approval_in_tx, fetch_approval_by_id,
};
use crate::goals::{
    EVIDENCE_COLUMNS, GOAL_COLUMNS, attach_links_for_goals, attach_live_turn_usage, fetch_goal_raw,
    list_goal_links, row_to_evidence, row_to_goal, verify_and_apply_hub_measurement,
};
use crate::helpers::{
    bool_to_i64, decode_json, encode_json, map_sqlite_err, normalize_tags, parse_stored_enum,
    require_non_empty, usize_to_i64,
};
use crate::messages::{PostedMessageOutcome, insert_message_in_tx};
use crate::threads::fetch_thread_by_id;

const CHECKIN_COLUMNS: &str = "id, goal_id, project_slug, round_number, trigger_kind, trigger_ref, \
     thread_id, message_seq, status, target_sha, verification_run_id, evidence_id, baseline_value, \
     previous_value, measured_value, delta, flat_streak, turns_used_today, daily_turn_budget, \
     regressed, stop_reason, decision_id, decision_applied_at, summary, created_at, completed_at";

fn read_u32(row: &Row<'_>, idx: usize, name: &str) -> BridgeResult<u32> {
    let raw: i64 = row
        .get(idx)
        .map_err(|err| map_sqlite_err(&format!("read goal_checkins.{name}"), &err))?;
    u32::try_from(raw)
        .map_err(|_| BridgeError::Storage(format!("goal_checkins.{name} out of range: {raw}")))
}

fn row_to_checkin(row: &Row<'_>) -> BridgeResult<GoalCheckin> {
    let get_str = |idx: usize, name: &str| -> BridgeResult<String> {
        row.get(idx)
            .map_err(|err| map_sqlite_err(&format!("read goal_checkins.{name}"), &err))
    };
    let get_opt_str = |idx: usize, name: &str| -> BridgeResult<Option<String>> {
        row.get(idx)
            .map_err(|err| map_sqlite_err(&format!("read goal_checkins.{name}"), &err))
    };
    let get_opt_f64 = |idx: usize, name: &str| -> BridgeResult<Option<f64>> {
        row.get(idx)
            .map_err(|err| map_sqlite_err(&format!("read goal_checkins.{name}"), &err))
    };
    let trigger_kind = parse_stored_enum::<GoalCheckinTrigger>(
        "goal_checkins.trigger_kind",
        &get_str(4, "trigger_kind")?,
    )?;
    let status =
        parse_stored_enum::<GoalCheckinStatus>("goal_checkins.status", &get_str(8, "status")?)?;
    let regressed_raw: i64 = row
        .get(19)
        .map_err(|err| map_sqlite_err("read goal_checkins.regressed", &err))?;
    let stop_reason = get_opt_str(20, "stop_reason")?
        .map(|raw| parse_stored_enum::<GoalStopReason>("goal_checkins.stop_reason", &raw))
        .transpose()?;
    Ok(GoalCheckin {
        id: get_str(0, "id")?,
        goal_id: get_str(1, "goal_id")?,
        project_slug: get_str(2, "project_slug")?,
        round_number: read_u32(row, 3, "round_number")?,
        trigger_kind,
        trigger_ref: get_str(5, "trigger_ref")?,
        thread_id: get_opt_str(6, "thread_id")?,
        message_seq: row
            .get(7)
            .map_err(|err| map_sqlite_err("read goal_checkins.message_seq", &err))?,
        status,
        target_sha: get_opt_str(9, "target_sha")?,
        verification_run_id: get_opt_str(10, "verification_run_id")?,
        evidence_id: get_opt_str(11, "evidence_id")?,
        baseline_value: get_opt_f64(12, "baseline_value")?,
        previous_value: get_opt_f64(13, "previous_value")?,
        measured_value: get_opt_f64(14, "measured_value")?,
        delta: get_opt_f64(15, "delta")?,
        flat_streak: read_u32(row, 16, "flat_streak")?,
        turns_used_today: read_u32(row, 17, "turns_used_today")?,
        daily_turn_budget: read_u32(row, 18, "daily_turn_budget")?,
        regressed: regressed_raw != 0,
        stop_reason,
        decision_id: get_opt_str(21, "decision_id")?,
        decision_applied_at: get_opt_str(22, "decision_applied_at")?,
        summary: get_str(23, "summary")?,
        created_at: get_str(24, "created_at")?,
        completed_at: get_opt_str(25, "completed_at")?,
    })
}

fn fetch_checkin_by_id(conn: &Connection, id: &str) -> BridgeResult<Option<GoalCheckin>> {
    conn.query_row(
        &format!("SELECT {CHECKIN_COLUMNS} FROM goal_checkins WHERE id = ?1"),
        params![id.trim()],
        |row| Ok(row_to_checkin(row)),
    )
    .optional()
    .map_err(|err| map_sqlite_err("query goal_checkin by id", &err))?
    .transpose()
}

pub(crate) fn list_active_goals_for_checkin(conn: &Connection) -> BridgeResult<Vec<Goal>> {
    let mut stmt = conn
        .prepare(&format!(
            "SELECT {GOAL_COLUMNS} FROM goals WHERE status = 'active' ORDER BY updated_at ASC, id ASC"
        ))
        .map_err(|err| map_sqlite_err("prepare list_active_goals_for_checkin", &err))?;
    let rows = stmt
        .query_map([], |row| Ok(row_to_goal(row)))
        .map_err(|err| map_sqlite_err("query list_active_goals_for_checkin", &err))?;
    let mut goals = Vec::new();
    for row in rows {
        goals.push(row.map_err(|err| map_sqlite_err("read active goal row", &err))??);
    }
    let mut goals = attach_links_for_goals(conn, goals)?;
    attach_live_turn_usage(conn, &mut goals)?;
    Ok(goals)
}

pub(crate) fn list_goal_checkins(
    conn: &Connection,
    goal_id: &str,
    limit: usize,
) -> BridgeResult<Vec<GoalCheckin>> {
    let gid = require_non_empty("goal_id", goal_id)?;
    let clamped = if limit == 0 {
        DEFAULT_GOAL_CHECKINS_LIMIT
    } else {
        limit.min(MAX_GOAL_CHECKINS_LIMIT)
    };
    let mut stmt = conn
        .prepare(&format!(
            "SELECT {CHECKIN_COLUMNS} FROM goal_checkins
             WHERE goal_id = ?1
             ORDER BY round_number DESC
             LIMIT ?2"
        ))
        .map_err(|err| map_sqlite_err("prepare list_goal_checkins", &err))?;
    let rows = stmt
        .query_map(params![gid, usize_to_i64("limit", clamped)?], |row| {
            Ok(row_to_checkin(row))
        })
        .map_err(|err| map_sqlite_err("query list_goal_checkins", &err))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|err| map_sqlite_err("read goal_checkins row", &err))??);
    }
    Ok(out)
}

pub(crate) fn list_pending_goal_checkins_for_run(
    conn: &Connection,
    verification_run_id: &str,
) -> BridgeResult<Vec<GoalCheckin>> {
    let run_id = require_non_empty("verification_run_id", verification_run_id)?;
    let mut stmt = conn
        .prepare(&format!(
            "SELECT {CHECKIN_COLUMNS} FROM goal_checkins
             WHERE verification_run_id = ?1 AND status = 'awaiting_measurement'
             ORDER BY created_at ASC, id ASC"
        ))
        .map_err(|err| map_sqlite_err("prepare list_pending_goal_checkins_for_run", &err))?;
    let rows = stmt
        .query_map(params![run_id], |row| Ok(row_to_checkin(row)))
        .map_err(|err| map_sqlite_err("query list_pending_goal_checkins_for_run", &err))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|err| map_sqlite_err("read pending goal_checkin row", &err))??);
    }
    Ok(out)
}

pub(crate) fn list_all_pending_goal_checkins(conn: &Connection) -> BridgeResult<Vec<GoalCheckin>> {
    let mut stmt = conn
        .prepare(&format!(
            "SELECT {CHECKIN_COLUMNS} FROM goal_checkins
             WHERE status = 'awaiting_measurement'
             ORDER BY created_at ASC, id ASC"
        ))
        .map_err(|err| map_sqlite_err("prepare list_all_pending_goal_checkins", &err))?;
    let rows = stmt
        .query_map([], |row| Ok(row_to_checkin(row)))
        .map_err(|err| map_sqlite_err("query list_all_pending_goal_checkins", &err))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|err| map_sqlite_err("read pending goal_checkin row", &err))??);
    }
    Ok(out)
}

pub(crate) fn list_unposted_finalized_goal_checkins(
    conn: &Connection,
    min_age_secs: u64,
) -> BridgeResult<Vec<GoalCheckin>> {
    let mut out = Vec::new();
    if min_age_secs > 0 {
        let secs_i64 = i64::try_from(min_age_secs).unwrap_or(i64::MAX);
        let cutoff = now_utc()
            .checked_sub(jiff::SignedDuration::from_secs(secs_i64))
            .map_or_else(|_| now_rfc3339(), format_timestamp);
        let mut stmt = conn
            .prepare(&format!(
                "SELECT {CHECKIN_COLUMNS} FROM goal_checkins
                 WHERE status IN ('completed', 'stopped')
                   AND completed_at IS NOT NULL
                   AND completed_at <= ?1
                   AND (
                       message_seq IS NULL
                       OR (
                           (stop_reason IS NOT NULL OR regressed != 0)
                           AND decision_id IS NULL
                           AND round_number = (
                               SELECT MAX(g2.round_number) FROM goal_checkins g2
                               WHERE g2.goal_id = goal_checkins.goal_id
                                 AND g2.status IN ('completed', 'stopped')
                           )
                           AND round_number > (
                               SELECT g.checkin_reset_round FROM goals g
                               WHERE g.id = goal_checkins.goal_id
                           )
                       )
                   )
                 ORDER BY completed_at ASC, id ASC
                 LIMIT 50"
            ))
            .map_err(|err| map_sqlite_err("prepare list_unposted_finalized_goal_checkins", &err))?;
        let rows = stmt
            .query_map(params![cutoff], |row| Ok(row_to_checkin(row)))
            .map_err(|err| map_sqlite_err("query list_unposted_finalized_goal_checkins", &err))?;
        for row in rows {
            out.push(row.map_err(|err| map_sqlite_err("read unposted goal_checkin row", &err))??);
        }
    } else {
        let mut stmt = conn
            .prepare(&format!(
                "SELECT {CHECKIN_COLUMNS} FROM goal_checkins
                 WHERE status IN ('completed', 'stopped')
                   AND (
                       message_seq IS NULL
                       OR (
                           (stop_reason IS NOT NULL OR regressed != 0)
                           AND decision_id IS NULL
                           AND round_number = (
                               SELECT MAX(g2.round_number) FROM goal_checkins g2
                               WHERE g2.goal_id = goal_checkins.goal_id
                                 AND g2.status IN ('completed', 'stopped')
                           )
                           AND round_number > (
                               SELECT g.checkin_reset_round FROM goals g
                               WHERE g.id = goal_checkins.goal_id
                           )
                       )
                   )
                 ORDER BY completed_at ASC, id ASC
                 LIMIT 50"
            ))
            .map_err(|err| map_sqlite_err("prepare list_unposted_finalized_goal_checkins", &err))?;
        let rows = stmt
            .query_map([], |row| Ok(row_to_checkin(row)))
            .map_err(|err| map_sqlite_err("query list_unposted_finalized_goal_checkins", &err))?;
        for row in rows {
            out.push(row.map_err(|err| map_sqlite_err("read unposted goal_checkin row", &err))??);
        }
    }
    Ok(out)
}

pub(crate) fn count_daily_goal_turns(
    conn: &Connection,
    project_slug: &str,
    scope_keys: &[String],
    since_iso: &str,
) -> BridgeResult<u64> {
    count_goal_turns_impl(conn, project_slug, scope_keys, since_iso, None, false)
}

/// Counts dispatched turns (excluding `queued` and `retired`) in `[since_iso, until_iso)` for
/// matching scope keys, aligned with `project_agent_activity`.
pub(crate) fn count_goal_turns_between(
    conn: &Connection,
    project_slug: &str,
    scope_keys: &[String],
    since_iso: &str,
    until_iso: &str,
) -> BridgeResult<u64> {
    let until = require_non_empty("until_iso", until_iso)?;
    count_goal_turns_impl(conn, project_slug, scope_keys, since_iso, Some(until), true)
}

fn count_goal_turns_impl(
    conn: &Connection,
    project_slug: &str,
    scope_keys: &[String],
    since_iso: &str,
    until_iso: Option<&str>,
    exclude_queued: bool,
) -> BridgeResult<u64> {
    let project = require_non_empty("project_slug", project_slug)?;
    let since = require_non_empty("since_iso", since_iso)?;
    let unique: BTreeSet<String> = scope_keys
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if unique.is_empty() {
        return Ok(0);
    }
    let mut values = Vec::with_capacity(unique.len() + 3);
    values.push(Value::Text(project.to_string()));
    values.push(Value::Text(since.to_string()));
    let upper_clause = if let Some(until) = until_iso {
        values.push(Value::Text(until.to_string()));
        format!(" AND started_at < ?{}", values.len())
    } else {
        String::new()
    };
    let state_clause = if exclude_queued {
        "state NOT IN ('queued', 'retired')"
    } else {
        "state != 'retired'"
    };
    let base = values.len();
    let placeholders = (0..unique.len())
        .map(|i| format!("?{}", base + i + 1))
        .collect::<Vec<_>>()
        .join(", ");
    for key in unique {
        values.push(Value::Text(key));
    }
    let sql = format!(
        "SELECT COUNT(*) FROM dispatch_runs
         WHERE project_slug = ?1
           AND started_at >= ?2{upper_clause}
           AND {state_clause}
           AND scope_key IN ({placeholders})"
    );
    let count: i64 = conn
        .query_row(&sql, params_from_iter(values), |row| row.get(0))
        .map_err(|err| map_sqlite_err("count goal turns", &err))?;
    Ok(u64::try_from(count.max(0)).unwrap_or(0))
}

pub(crate) fn ensure_goal_thread(
    conn: &mut Connection,
    goal_id: &str,
    req: &CreateThread,
) -> BridgeResult<(ForumThread, bool)> {
    let gid = require_non_empty("goal_id", goal_id)?.to_string();
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin ensure_goal_thread tx", &err))?;
    let goal =
        fetch_goal_raw(&tx, &gid)?.ok_or_else(|| BridgeError::NotFound(format!("goal '{gid}'")))?;
    if let Some(ref existing_tid) = goal.thread_id
        && let Some(thread) = fetch_thread_by_id(&tx, existing_tid)?
        && thread.project_slug.eq_ignore_ascii_case(&goal.project_slug)
    {
        tx.commit()
            .map_err(|err| map_sqlite_err("commit ensure_goal_thread existing tx", &err))?;
        return Ok((thread, false));
    }

    let title = require_non_empty("title", &req.title)?.to_string();
    let author_id = require_non_empty("author_id", &req.author_id)?.to_string();
    let category = req
        .category
        .as_deref()
        .map(|cat| cat.trim().to_ascii_lowercase())
        .filter(|cat| !cat.is_empty())
        .unwrap_or_else(|| DEFAULT_THREAD_CATEGORY.to_string());
    let tags = normalize_tags(&req.tags);
    let tags_json = encode_json("forum_threads.tags", &tags)?;
    let tid = Uuid::new_v4().to_string();
    let now = now_rfc3339();

    tx.execute(
        "INSERT INTO forum_threads (
            id, project_slug, title, category, body, author_id, author_model,
            pinned, locked, tags_json, reply_count, last_activity_at, created_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 0, ?9, 0, ?10, ?11)",
        params![
            tid,
            goal.project_slug,
            title,
            category,
            req.body,
            author_id,
            req.author_model,
            bool_to_i64(req.pinned),
            tags_json,
            now,
            now,
        ],
    )
    .map_err(|err| map_sqlite_err("insert goal check-in thread", &err))?;

    tx.execute(
        "UPDATE goals SET thread_id = ?1, updated_at = ?2 WHERE id = ?3",
        params![tid, now, goal.id],
    )
    .map_err(|err| map_sqlite_err("bind goal thread_id", &err))?;
    tx.execute(
        "INSERT OR IGNORE INTO goal_links (goal_id, target_kind, target_id, created_by, created_at)
         VALUES (?1, 'thread', ?2, ?3, ?4)",
        params![goal.id, tid, author_id, now],
    )
    .map_err(|err| map_sqlite_err("link goal check-in thread", &err))?;

    let thread = ForumThread {
        id: tid,
        project_slug: goal.project_slug,
        title,
        category,
        body: req.body.clone(),
        author_id,
        author_model: req.author_model.clone(),
        pinned: req.pinned,
        locked: false,
        archived_at: None,
        wake_mode: bridge_core::ThreadWakeMode::DirectMentions,
        tags,
        reply_count: 0,
        last_activity_at: now.clone(),
        created_at: now,
    };
    tx.commit()
        .map_err(|err| map_sqlite_err("commit ensure_goal_thread tx", &err))?;
    Ok((thread, true))
}

pub(crate) fn create_goal_checkin(
    conn: &mut Connection,
    input: &CreateGoalCheckin,
) -> BridgeResult<Option<GoalCheckin>> {
    let goal_id = require_non_empty("goal_id", &input.goal_id)?.to_string();
    let trigger_ref = require_non_empty("trigger_ref", &input.trigger_ref)?.to_string();
    let summary = validate_checkin_summary(&input.summary)?;
    let target_sha = match input.target_sha.as_deref().map(str::trim) {
        Some(s) if !s.is_empty() => {
            let lower = s.to_ascii_lowercase();
            if !is_full_commit_sha(&lower) {
                return Err(BridgeError::InvalidInput(
                    "target_sha must be a full 40-character commit SHA".to_string(),
                ));
            }
            Some(lower)
        }
        _ => None,
    };
    let verification_run_id = input
        .verification_run_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin create_goal_checkin tx", &err))?;
    let goal = fetch_goal_raw(&tx, &goal_id)?
        .ok_or_else(|| BridgeError::NotFound(format!("goal '{goal_id}'")))?;

    if input.skip_if_pending {
        let has_pending: i64 = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM goal_checkins WHERE goal_id = ?1 AND status = 'awaiting_measurement')",
                params![goal.id],
                |row| row.get(0),
            )
            .map_err(|err| map_sqlite_err("check pending goal_checkin", &err))?;
        if has_pending != 0 {
            return Ok(None);
        }
    }

    let dup: i64 = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM goal_checkins WHERE goal_id = ?1 AND trigger_ref = ?2)",
            params![goal.id, trigger_ref],
            |row| row.get(0),
        )
        .map_err(|err| map_sqlite_err("check duplicate goal_checkin trigger_ref", &err))?;
    if dup != 0 {
        return Ok(None);
    }

    let max_round: i64 = tx
        .query_row(
            "SELECT COALESCE(MAX(round_number), 0) FROM goal_checkins WHERE goal_id = ?1",
            params![goal.id],
            |row| row.get(0),
        )
        .map_err(|err| map_sqlite_err("query max goal_checkin round", &err))?;
    let round_number = max_round.saturating_add(1);
    let id = Uuid::new_v4().to_string();
    let now = now_rfc3339();
    let cmd_json = encode_json(
        "goal_checkins.expected_command_json",
        &input.expected_command,
    )?;

    tx.execute(
        "INSERT INTO goal_checkins (
            id, goal_id, project_slug, round_number, trigger_kind, trigger_ref, thread_id,
            status, target_sha, verification_run_id, expected_command_json,
            turns_used_today, daily_turn_budget, summary, created_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'awaiting_measurement', ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
        params![
            id,
            goal.id,
            goal.project_slug,
            round_number,
            input.trigger_kind.as_str(),
            trigger_ref,
            goal.thread_id,
            target_sha,
            verification_run_id,
            cmd_json,
            i64::from(input.turns_used_today),
            i64::from(goal.daily_turn_budget),
            summary,
            now,
        ],
    )
    .map_err(|err| map_sqlite_err("insert goal_checkin", &err))?;

    let created = fetch_checkin_by_id(&tx, &id)?
        .ok_or_else(|| BridgeError::Storage("goal_checkin vanished after insert".to_string()))?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit create_goal_checkin tx", &err))?;
    Ok(Some(created))
}

fn load_checkin_history(
    tx: &Connection,
    goal: &Goal,
    reset_round: i64,
) -> BridgeResult<GoalCheckinHistory> {
    let last_completed_at: Option<String> = tx
        .query_row(
            "SELECT MAX(completed_at) FROM goal_checkins
             WHERE goal_id = ?1 AND status IN ('completed', 'stopped')",
            params![goal.id],
            |row| row.get(0),
        )
        .map_err(|err| map_sqlite_err("query last completed goal_checkin", &err))?;

    let mut stmt = tx
        .prepare(
            "SELECT measured_value, flat_streak
             FROM goal_checkins
             WHERE goal_id = ?1
               AND status IN ('completed', 'stopped')
               AND round_number > ?2
             ORDER BY round_number DESC",
        )
        .map_err(|err| map_sqlite_err("prepare goal_checkin history", &err))?;
    let rows = stmt
        .query_map(params![goal.id, reset_round], |row| {
            let mv: Option<f64> = row.get(0)?;
            let fs: i64 = row.get(1)?;
            Ok((mv, u32::try_from(fs.max(0)).unwrap_or(0)))
        })
        .map_err(|err| map_sqlite_err("query goal_checkin history", &err))?;

    let mut prev_flat_streak = 0_u32;
    let mut has_baseline = false;
    let mut best: Option<f64> = None;
    let mut first = true;
    for row in rows {
        let (mv, fs) = row.map_err(|err| map_sqlite_err("read goal_checkin history row", &err))?;
        if first {
            prev_flat_streak = fs;
            first = false;
        }
        if let Some(val) = mv
            && val.is_finite()
        {
            has_baseline = true;
            best = Some(match (best, goal.kind, goal.direction) {
                (None, _, _) => val,
                (Some(prev_best), GoalKind::Numeric, Some(GoalDirection::Lower)) => {
                    prev_best.min(val)
                }
                (Some(prev_best), GoalKind::Numeric, Some(GoalDirection::Higher))
                | (Some(prev_best), GoalKind::Checklist, _) => prev_best.max(val),
                (Some(prev_best), GoalKind::Numeric, None) => prev_best,
            });
        }
    }

    Ok(GoalCheckinHistory {
        last_completed_at,
        best_value_since_reset: best,
        prev_flat_streak,
        has_baseline_round_since_reset: has_baseline,
    })
}

struct HubMeasurement<'a> {
    goal: &'a Goal,
    measured: f64,
    run_id: &'a str,
    expected_sha: Option<&'a str>,
    expected_command: &'a [String],
    summary: &'a str,
    recorded_by: &'a str,
    now: &'a str,
}

fn record_hub_measured_once(
    tx: &Connection,
    m: &HubMeasurement<'_>,
) -> BridgeResult<Option<GoalEvidence>> {
    validate_finite_number("parsed_metric", m.measured)?;
    let exists: i64 = tx
        .query_row(
            "SELECT EXISTS(
                SELECT 1 FROM goal_evidence
                WHERE goal_id = ?1 AND source = 'hub_measured' AND verification_run_id = ?2
            )",
            params![m.goal.id, m.run_id],
            |row| row.get(0),
        )
        .map_err(|err| map_sqlite_err("check existing hub_measured evidence", &err))?;
    if exists != 0 {
        return Ok(None);
    }
    if !m.expected_command.is_empty() {
        let cmd_raw: Option<String> = tx
            .query_row(
                "SELECT command_json FROM verification_runs WHERE id = ?1",
                params![m.run_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(|err| map_sqlite_err("read verification run command_json", &err))?;
        let Some(raw) = cmd_raw else {
            return Err(BridgeError::NotFound(format!(
                "verification run '{}'",
                m.run_id
            )));
        };
        let actual_cmd: Vec<String> = decode_json("verification_runs.command_json", &raw)?;
        if actual_cmd != m.expected_command {
            return Err(BridgeError::Conflict(format!(
                "verification run '{}' command argv no longer matches the check-in suite snapshot",
                m.run_id
            )));
        }
    }

    let resolved_sha = verify_and_apply_hub_measurement(
        tx,
        m.goal,
        Some(m.measured),
        Some(m.run_id),
        m.expected_sha,
    )?;
    let ev_id = Uuid::new_v4().to_string();
    let actor = if m.recorded_by.trim().is_empty() {
        bridge_core::SYSTEM_AUTHOR_ID
    } else {
        m.recorded_by.trim()
    };
    tx.execute(
        "INSERT INTO goal_evidence (
            id, goal_id, project_slug, source, value, verification_run_id,
            commit_sha, attachment_id, summary, recorded_by, created_at
        ) VALUES (?1, ?2, ?3, 'hub_measured', ?4, ?5, ?6, NULL, ?7, ?8, ?9)",
        params![
            ev_id,
            m.goal.id,
            m.goal.project_slug,
            m.measured,
            m.run_id,
            resolved_sha,
            m.summary,
            actor,
            m.now,
        ],
    )
    .map_err(|err| map_sqlite_err("insert hub_measured goal_evidence", &err))?;

    let evidence = tx
        .query_row(
            &format!("SELECT {EVIDENCE_COLUMNS} FROM goal_evidence WHERE id = ?1"),
            params![ev_id],
            |row| Ok(row_to_evidence(row)),
        )
        .map_err(|err| map_sqlite_err("read inserted hub_measured evidence", &err))??;
    Ok(Some(evidence))
}

/// Result of [`finalize_goal_checkin`], including any superseded pending goal decision cards
/// cancelled in the same transaction so the store wrapper can emit [`bridge_core::HubEvent`]s.
pub(crate) struct FinalizeGoalCheckinOutcome {
    pub(crate) checkin: GoalCheckin,
    pub(crate) goal: Goal,
    pub(crate) evidence: Option<GoalEvidence>,
    pub(crate) cancelled_cards: Vec<ApprovalRequest>,
}

/// Computes live work-item and step-submission activity around `goal` (including items belonging
/// to linked milestones and their children) inside the finalize transaction.
fn compute_checkin_activity_context(
    tx: &Connection,
    goal: &Goal,
    last_completed_at: Option<&str>,
) -> BridgeResult<GoalCheckinActivityContext> {
    const LINKED_ITEMS_CTE: &str = "WITH linked_items AS (
        SELECT w.id, w.status, w.archived_at, w.updated_at
        FROM work_items w
        WHERE w.project_slug = ?1
          AND (
              w.id IN (SELECT target_id FROM goal_links WHERE goal_id = ?2 AND target_kind = 'item')
              OR w.parent_id IN (SELECT target_id FROM goal_links WHERE goal_id = ?2 AND target_kind = 'item')
              OR w.milestone_id IN (SELECT target_id FROM goal_links WHERE goal_id = ?2 AND target_kind = 'milestone')
              OR w.parent_id IN (
                  SELECT p.id FROM work_items p
                  WHERE p.project_slug = ?1
                    AND p.milestone_id IN (SELECT target_id FROM goal_links WHERE goal_id = ?2 AND target_kind = 'milestone')
              )
          )
    )";

    let has_active_linked_work: bool = tx
        .query_row(
            &format!(
                "{LINKED_ITEMS_CTE}
                 SELECT EXISTS(
                     SELECT 1 FROM linked_items
                     WHERE archived_at IS NULL AND status IN ('in_progress', 'in_review')
                 )"
            ),
            params![goal.project_slug, goal.id],
            |row| row.get(0),
        )
        .map_err(|err| map_sqlite_err("check active linked goal work", &err))?;

    let merged_items_since_prev: u32 = if let Some(prev_ts) = last_completed_at {
        let count: i64 = tx
            .query_row(
                &format!(
                    "{LINKED_ITEMS_CTE}
                     SELECT COUNT(*) FROM linked_items li
                     LEFT JOIN item_merge_times m ON m.item_id = li.id
                     WHERE li.status = 'merged'
                       AND COALESCE(m.merged_at, li.updated_at) > ?3"
                ),
                params![goal.project_slug, goal.id, prev_ts],
                |row| row.get(0),
            )
            .map_err(|err| map_sqlite_err("count merged linked goal items", &err))?;
        u32::try_from(count.max(0)).unwrap_or(u32::MAX)
    } else {
        0
    };

    let pending_raw: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM goal_step_submissions
             WHERE goal_id = ?1 AND status = 'pending_review'",
            params![goal.id],
            |row| row.get(0),
        )
        .map_err(|err| map_sqlite_err("count pending goal step submissions", &err))?;
    let pending_step_submissions = u32::try_from(pending_raw.max(0)).unwrap_or(u32::MAX);

    Ok(GoalCheckinActivityContext {
        has_active_linked_work,
        merged_items_since_prev,
        pending_step_submissions,
    })
}

fn cancel_goal_checkin_in_tx(
    tx: &Connection,
    checkin_id: &str,
    mut goal: Goal,
    summary: String,
    now: &str,
) -> BridgeResult<FinalizeGoalCheckinOutcome> {
    let cancel_note = if summary.is_empty() {
        format!("Cancelled: goal is '{}'", goal.status)
    } else {
        summary
    };
    tx.execute(
        "UPDATE goal_checkins
         SET status = 'cancelled', summary = ?1, completed_at = ?2
         WHERE id = ?3",
        params![cancel_note, now, checkin_id],
    )
    .map_err(|err| map_sqlite_err("cancel goal_checkin", &err))?;
    let checkin = fetch_checkin_by_id(tx, checkin_id)?
        .ok_or_else(|| BridgeError::Storage("goal_checkin vanished after cancel".into()))?;
    goal.links = list_goal_links(tx, &goal.id)?;
    Ok(FinalizeGoalCheckinOutcome {
        checkin,
        goal,
        evidence: None,
        cancelled_cards: Vec::new(),
    })
}

fn apply_checkin_stop_status(
    tx: &Connection,
    goal_id: &str,
    stop_reason: Option<GoalStopReason>,
    now: &str,
) -> BridgeResult<GoalCheckinStatus> {
    let (next_checkin_status, next_goal_status) = match stop_reason {
        None => (GoalCheckinStatus::Completed, None),
        // TargetMet pauses for human sign-off; never auto-flips to Met.
        Some(GoalStopReason::TargetMet | GoalStopReason::BudgetExhausted) => {
            (GoalCheckinStatus::Stopped, Some(GoalStatus::Paused))
        }
        Some(GoalStopReason::FlatStreak) => (GoalCheckinStatus::Stopped, Some(GoalStatus::Stalled)),
    };
    if let Some(new_status) = next_goal_status {
        let (paused_reason, paused_at) = if new_status == GoalStatus::Paused {
            (stop_reason.map(GoalStopReason::as_str), Some(now))
        } else {
            (None, None)
        };
        tx.execute(
            "UPDATE goals
             SET status = ?1, paused_reason = ?2, paused_at = ?3, updated_at = ?4
             WHERE id = ?5",
            params![new_status.as_str(), paused_reason, paused_at, now, goal_id],
        )
        .map_err(|err| map_sqlite_err("update goal status on check-in stop", &err))?;
    }
    Ok(next_checkin_status)
}

struct FinalizeCheckinRow<'a> {
    checkin_id: &'a str,
    status: GoalCheckinStatus,
    evidence_id: Option<&'a str>,
    goal: &'a Goal,
    previous_value: Option<f64>,
    measured_value: Option<f64>,
    eval: bridge_core::CheckinEvaluation,
    turns_used_today: u32,
    summary: &'a str,
    now: &'a str,
}

fn write_finalized_checkin_row(tx: &Connection, row: &FinalizeCheckinRow<'_>) -> BridgeResult<()> {
    tx.execute(
        "UPDATE goal_checkins
         SET status = ?1, evidence_id = ?2, baseline_value = ?3, previous_value = ?4,
             measured_value = ?5, delta = ?6, flat_streak = ?7, turns_used_today = ?8,
             daily_turn_budget = ?9, regressed = ?10, stop_reason = ?11, summary = ?12,
             completed_at = ?13
         WHERE id = ?14",
        params![
            row.status.as_str(),
            row.evidence_id,
            row.goal.baseline_value,
            row.previous_value,
            row.measured_value,
            row.eval.delta,
            i64::from(row.eval.flat_streak),
            i64::from(row.turns_used_today),
            i64::from(row.goal.daily_turn_budget),
            bool_to_i64(row.eval.regressed),
            row.eval.stop_reason.map(GoalStopReason::as_str),
            row.summary,
            row.now,
            row.checkin_id,
        ],
    )
    .map_err(|err| map_sqlite_err("finalize goal_checkin row", &err))?;
    Ok(())
}

fn maybe_record_checkin_measurement(
    tx: &Connection,
    goal_before: &Goal,
    input: &FinalizeGoalCheckin,
    stored_target_sha: Option<&str>,
    expected_cmd_raw: &str,
    evidence_summary: &str,
    now: &str,
) -> BridgeResult<Option<GoalEvidence>> {
    let run_id_clean = input
        .verification_run_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let Some((measured, run_id)) = input.parsed_metric.zip(run_id_clean) else {
        return Ok(None);
    };
    let expected_command: Vec<String> =
        decode_json("goal_checkins.expected_command_json", expected_cmd_raw)?;
    let expected_sha = input
        .expected_sha
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(stored_target_sha);
    let ev_summary = if evidence_summary.is_empty() {
        format!("Hub check-in measurement from verification run {run_id}")
    } else {
        evidence_summary.to_string()
    };
    record_hub_measured_once(
        tx,
        &HubMeasurement {
            goal: goal_before,
            measured,
            run_id,
            expected_sha,
            expected_command: &expected_command,
            summary: &ev_summary,
            recorded_by: &input.recorded_by,
            now,
        },
    )
}

pub(crate) fn finalize_goal_checkin(
    conn: &mut Connection,
    input: &FinalizeGoalCheckin,
) -> BridgeResult<Option<FinalizeGoalCheckinOutcome>> {
    let checkin_id = require_non_empty("checkin_id", &input.checkin_id)?.to_string();
    let summary = validate_checkin_summary(&input.summary)?;
    let evidence_summary = validate_checkin_summary(&input.evidence_summary)?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin finalize_goal_checkin tx", &err))?;

    let meta: Option<(String, String, Option<String>, String)> = tx
        .query_row(
            "SELECT goal_id, status, target_sha, expected_command_json
             FROM goal_checkins WHERE id = ?1",
            params![checkin_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()
        .map_err(|err| map_sqlite_err("query goal_checkin for finalize", &err))?;
    let Some((goal_id, status_raw, stored_target_sha, expected_cmd_raw)) = meta else {
        return Err(BridgeError::NotFound(format!(
            "goal check-in '{checkin_id}'"
        )));
    };
    if parse_stored_enum::<GoalCheckinStatus>("goal_checkins.status", &status_raw)?
        != GoalCheckinStatus::AwaitingMeasurement
    {
        return Ok(None);
    }

    let goal_before = fetch_goal_raw(&tx, &goal_id)?
        .ok_or_else(|| BridgeError::NotFound(format!("goal '{goal_id}'")))?;
    let now = now_rfc3339();
    if input.cancel || goal_before.status != GoalStatus::Active {
        let outcome = cancel_goal_checkin_in_tx(&tx, &checkin_id, goal_before, summary, &now)?;
        tx.commit()
            .map_err(|err| map_sqlite_err("commit cancel goal_checkin tx", &err))?;
        return Ok(Some(outcome));
    }

    let previous_value = goal_observed_value(&goal_before);
    let fresh_evidence = maybe_record_checkin_measurement(
        &tx,
        &goal_before,
        input,
        stored_target_sha.as_deref(),
        &expected_cmd_raw,
        &evidence_summary,
        &now,
    )?;

    let goal_after = fetch_goal_raw(&tx, &goal_before.id)?
        .ok_or_else(|| BridgeError::Storage("goal vanished during finalize".into()))?;
    let reset_round: i64 = tx
        .query_row(
            "SELECT checkin_reset_round FROM goals WHERE id = ?1",
            params![goal_after.id],
            |row| row.get(0),
        )
        .map_err(|err| map_sqlite_err("read goals.checkin_reset_round", &err))?;
    let history = load_checkin_history(&tx, &goal_after, reset_round)?;
    let activity =
        compute_checkin_activity_context(&tx, &goal_after, history.last_completed_at.as_deref())?;
    let measured_value = goal_observed_value(&goal_after);
    let eval = evaluate_goal_checkin_with_activity(
        &goal_after,
        previous_value,
        measured_value,
        fresh_evidence.is_some(),
        input.turns_used_today,
        &history,
        input.allow_flat_increment,
        &activity,
    );
    let next_checkin_status =
        apply_checkin_stop_status(&tx, &goal_after.id, eval.stop_reason, &now)?;
    write_finalized_checkin_row(
        &tx,
        &FinalizeCheckinRow {
            checkin_id: &checkin_id,
            status: next_checkin_status,
            evidence_id: fresh_evidence.as_ref().map(|ev| ev.id.as_str()),
            goal: &goal_after,
            previous_value,
            measured_value,
            eval,
            turns_used_today: input.turns_used_today,
            summary: &summary,
            now: &now,
        },
    )?;

    let cancelled_cards =
        cancel_pending_goal_decision_cards_in_tx(&tx, &goal_after.id, None, &now)?;
    let updated_checkin = fetch_checkin_by_id(&tx, &checkin_id)?
        .ok_or_else(|| BridgeError::Storage("goal_checkin vanished after finalize".into()))?;
    let mut updated_goal = fetch_goal_raw(&tx, &goal_after.id)?
        .ok_or_else(|| BridgeError::Storage("goal vanished after finalize".into()))?;
    updated_goal.links = list_goal_links(&tx, &updated_goal.id)?;
    attach_live_turn_usage(&tx, std::slice::from_mut(&mut updated_goal))?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit finalize_goal_checkin tx", &err))?;
    Ok(Some(FinalizeGoalCheckinOutcome {
        checkin: updated_checkin,
        goal: updated_goal,
        evidence: fresh_evidence,
        cancelled_cards,
    }))
}

pub(crate) fn attach_goal_checkin_message(
    conn: &mut Connection,
    checkin_id: &str,
    thread_id: Option<&str>,
    message_seq: Option<i64>,
    decision_id: Option<&str>,
) -> BridgeResult<GoalCheckin> {
    let id = require_non_empty("checkin_id", checkin_id)?;
    let tid = thread_id.map(str::trim).filter(|s| !s.is_empty());
    let did = decision_id.map(str::trim).filter(|s| !s.is_empty());
    let changed = conn
        .execute(
            "UPDATE goal_checkins
             SET thread_id = COALESCE(thread_id, ?1),
                 message_seq = COALESCE(message_seq, ?2),
                 decision_id = COALESCE(decision_id, ?3)
             WHERE id = ?4",
            params![tid, message_seq, did, id],
        )
        .map_err(|err| map_sqlite_err("attach goal_checkin message", &err))?;
    if changed == 0 {
        return Err(BridgeError::NotFound(format!("goal check-in '{id}'")));
    }
    fetch_checkin_by_id(conn, id)?
        .ok_or_else(|| BridgeError::Storage("goal_checkin vanished after attach".into()))
}

/// Hub-internal helper that inserts (or deduplicates) a `goal-checkin:` round message and
/// attaches `thread_id`/`message_seq` to `goal_checkins` in one `BEGIN IMMEDIATE` transaction.
pub(crate) fn post_goal_checkin_message(
    conn: &mut Connection,
    checkin_id: &str,
    thread_id: Option<&str>,
    input: PostMessage,
) -> BridgeResult<(PostedMessageOutcome, GoalCheckin)> {
    let cid = require_non_empty("checkin_id", checkin_id)?.to_string();
    if input.source != MessageSource::System || input.author_id != SYSTEM_AUTHOR_ID {
        return Err(BridgeError::Forbidden);
    }
    let valid_ref = input
        .external_ref
        .as_deref()
        .map(str::trim)
        .is_some_and(|r| r.starts_with(GOAL_CHECKIN_EXTERNAL_REF_PREFIX));
    if !valid_ref {
        return Err(BridgeError::InvalidInput(format!(
            "goal check-in message external_ref must start with '{GOAL_CHECKIN_EXTERNAL_REF_PREFIX}'"
        )));
    }
    let tid = thread_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin post_goal_checkin_message tx", &err))?;
    if fetch_checkin_by_id(&tx, &cid)?.is_none() {
        return Err(BridgeError::NotFound(format!("goal check-in '{cid}'")));
    }
    let outcome = insert_message_in_tx(&tx, input)?;
    tx.execute(
        "UPDATE goal_checkins
         SET thread_id = COALESCE(thread_id, ?1),
             message_seq = COALESCE(message_seq, ?2)
         WHERE id = ?3",
        params![tid, outcome.message.seq, cid],
    )
    .map_err(|err| map_sqlite_err("attach posted goal_checkin message", &err))?;
    let updated = fetch_checkin_by_id(&tx, &cid)?
        .ok_or_else(|| BridgeError::Storage("goal_checkin vanished after message post".into()))?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit post_goal_checkin_message tx", &err))?;
    Ok((outcome, updated))
}

/// Result of [`ensure_goal_checkin_decision_card`], carrying newly created/posted/cancelled
/// records so the store wrapper can emit [`bridge_core::HubEvent`]s after commit.
pub(crate) struct EnsureGoalDecisionOutcome {
    pub(crate) decision_id: Option<String>,
    pub(crate) created: Option<ApprovalRequest>,
    pub(crate) posted: Option<PostedMessageOutcome>,
    pub(crate) cancelled: Vec<ApprovalRequest>,
}

/// Atomically creates a hub decision card for `checkin_id` and records `goal_checkins.decision_id`
/// ONLY when `decision_id IS NULL` and the round is still the goal's latest finalized round after
/// `goals.checkin_reset_round`, cancelling any older pending hub decision cards for the same goal
/// inside the same `BEGIN IMMEDIATE` transaction.
pub(crate) fn ensure_goal_checkin_decision_card(
    conn: &mut Connection,
    checkin_id: &str,
    input: &CreateApproval,
) -> BridgeResult<EnsureGoalDecisionOutcome> {
    let cid = require_non_empty("checkin_id", checkin_id)?.to_string();
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin ensure_goal_checkin_decision_card tx", &err))?;
    let row: Option<(String, i64, String, Option<String>)> = tx
        .query_row(
            "SELECT goal_id, round_number, status, decision_id FROM goal_checkins WHERE id = ?1",
            params![cid],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()
        .map_err(|err| map_sqlite_err("query goal_checkin decision_id", &err))?;
    let Some((goal_id, round_number, status_raw, existing_decision_id)) = row else {
        return Err(BridgeError::NotFound(format!("goal check-in '{cid}'")));
    };
    if let Some(existing_id) = existing_decision_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let existing_id = existing_id.to_string();
        tx.commit().map_err(|err| {
            map_sqlite_err("commit ensure_goal_checkin_decision_card existing tx", &err)
        })?;
        return Ok(EnsureGoalDecisionOutcome {
            decision_id: Some(existing_id),
            created: None,
            posted: None,
            cancelled: Vec::new(),
        });
    }

    let checkin_status =
        parse_stored_enum::<GoalCheckinStatus>("goal_checkins.status", &status_raw)?;
    let latest_finalized_round: Option<i64> = tx
        .query_row(
            "SELECT MAX(round_number) FROM goal_checkins
             WHERE goal_id = ?1 AND status IN ('completed', 'stopped')",
            params![goal_id],
            |r| r.get(0),
        )
        .map_err(|err| map_sqlite_err("query latest finalized round for card", &err))?;
    let reset_round: Option<i64> = tx
        .query_row(
            "SELECT checkin_reset_round FROM goals WHERE id = ?1",
            params![goal_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|err| map_sqlite_err("query checkin_reset_round for card", &err))?;
    let eligible = matches!(
        checkin_status,
        GoalCheckinStatus::Completed | GoalCheckinStatus::Stopped
    ) && latest_finalized_round == Some(round_number)
        && reset_round.is_some_and(|reset| round_number > reset);
    if !eligible {
        tx.commit().map_err(|err| {
            map_sqlite_err("commit ensure_goal_checkin_decision_card skipped tx", &err)
        })?;
        return Ok(EnsureGoalDecisionOutcome {
            decision_id: None,
            created: None,
            posted: None,
            cancelled: Vec::new(),
        });
    }

    let (created, posted) = create_approval_in_tx(&tx, input)?;
    tx.execute(
        "UPDATE goal_checkins
         SET decision_id = ?1
         WHERE id = ?2 AND decision_id IS NULL",
        params![created.id, cid],
    )
    .map_err(|err| map_sqlite_err("attach goal_checkin decision_id", &err))?;
    let cancelled = cancel_pending_goal_decision_cards_in_tx(
        &tx,
        &goal_id,
        Some(&created.id),
        &created.created_at,
    )?;
    let decision_id = created.id.clone();
    tx.commit()
        .map_err(|err| map_sqlite_err("commit ensure_goal_checkin_decision_card tx", &err))?;
    Ok(EnsureGoalDecisionOutcome {
        decision_id: Some(decision_id),
        created: Some(created),
        posted,
        cancelled,
    })
}

/// Lists decided hub-created goal decision cards linked to `goal_checkins` that have not yet been
/// reconciled (`decision_applied_at IS NULL`).
pub(crate) fn list_unapplied_goal_checkin_decisions(
    conn: &Connection,
) -> BridgeResult<Vec<String>> {
    let mut stmt = conn
        .prepare(
            "SELECT a.id
             FROM goal_checkins c
             JOIN approvals a ON a.id = c.decision_id
             WHERE c.decision_id IS NOT NULL
               AND c.decision_applied_at IS NULL
               AND a.kind = 'decision'
               AND a.state = 'decided'
               AND a.requester_id = ?1
             ORDER BY a.decided_at ASC, a.id ASC
             LIMIT 100",
        )
        .map_err(|err| map_sqlite_err("prepare list_unapplied_goal_checkin_decisions", &err))?;
    let rows = stmt
        .query_map(params![SYSTEM_AUTHOR_ID], |row| row.get::<_, String>(0))
        .map_err(|err| map_sqlite_err("query list_unapplied_goal_checkin_decisions", &err))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|err| map_sqlite_err("read unapplied goal decision id", &err))?);
    }
    Ok(out)
}

fn mark_decision_applied(tx: &Connection, checkin_id: &str, now: &str) -> BridgeResult<()> {
    tx.execute(
        "UPDATE goal_checkins
         SET decision_applied_at = ?1
         WHERE id = ?2 AND decision_applied_at IS NULL",
        params![now, checkin_id],
    )
    .map_err(|err| map_sqlite_err("stamp goal_checkins.decision_applied_at", &err))?;
    Ok(())
}

fn decision_transition_for_checkin(
    tx: &Connection,
    approval: &ApprovalRequest,
    goal_id: &str,
    round_number: i64,
    status_raw: &str,
) -> BridgeResult<Option<(Goal, GoalStatus)>> {
    let transition = if approval.selected_options.len() == 1
        && approval
            .decided_by
            .as_deref()
            .map(str::trim)
            .is_some_and(|s| !s.is_empty())
    {
        resolve_goal_decision_transition(&approval.action_kind, &approval.selected_options[0])
    } else {
        None
    };
    let Some((expected_status, next_status)) = transition else {
        return Ok(None);
    };
    if approval.target.trim() != format!("goal:{goal_id}") {
        return Ok(None);
    }
    let Some(goal) = fetch_goal_raw(tx, goal_id)? else {
        return Ok(None);
    };
    let checkin_status =
        parse_stored_enum::<GoalCheckinStatus>("goal_checkins.status", status_raw)?;
    let latest_finalized_round: Option<i64> = tx
        .query_row(
            "SELECT MAX(round_number) FROM goal_checkins
             WHERE goal_id = ?1 AND status IN ('completed', 'stopped')",
            params![goal.id],
            |row| row.get(0),
        )
        .map_err(|err| map_sqlite_err("query latest finalized goal_checkin round", &err))?;
    let reset_round: i64 = tx
        .query_row(
            "SELECT checkin_reset_round FROM goals WHERE id = ?1",
            params![goal.id],
            |row| row.get(0),
        )
        .map_err(|err| map_sqlite_err("query goals.checkin_reset_round", &err))?;

    let eligible = goal
        .project_slug
        .eq_ignore_ascii_case(&approval.project_slug)
        && matches!(
            checkin_status,
            GoalCheckinStatus::Completed | GoalCheckinStatus::Stopped
        )
        && latest_finalized_round == Some(round_number)
        && round_number > reset_round
        && goal.status == expected_status
        && (next_status != GoalStatus::Met || goal_target_met(&goal));

    Ok(eligible.then_some((goal, next_status)))
}

/// Atomically validates and reconciles a decided hub-created goal decision card once inside a
/// `BEGIN IMMEDIATE` transaction.
///
/// Only transitions the goal when the card belongs to the goal's latest finalized
/// (`completed`/`stopped`) round, `round_number > goals.checkin_reset_round`, `goal.status`
/// matches the expected pre-state, and (for `"Mark met"`) `goal_target_met(&goal)` still holds.
/// Stale or advisory decided cards are stamped `decision_applied_at` once so they never spin or
/// fire later; storage errors roll back so the 60s sweep retries.
pub(crate) fn apply_goal_checkin_decision(
    conn: &mut Connection,
    approval_id: &str,
) -> BridgeResult<(Option<Goal>, Vec<ApprovalRequest>)> {
    let aid = approval_id.trim();
    if aid.is_empty() {
        return Ok((None, Vec::new()));
    }
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin apply_goal_checkin_decision tx", &err))?;

    let Some(approval) = fetch_approval_by_id(&tx, aid)? else {
        return Ok((None, Vec::new()));
    };
    if approval.kind != ApprovalKind::Decision
        || approval.state != ApprovalState::Decided
        || approval.requester_id != SYSTEM_AUTHOR_ID
    {
        return Ok((None, Vec::new()));
    }

    let linked: Option<(String, String, i64, String, Option<String>)> = tx
        .query_row(
            "SELECT id, goal_id, round_number, status, decision_applied_at
             FROM goal_checkins
             WHERE decision_id = ?1
             LIMIT 1",
            params![approval.id],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .optional()
        .map_err(|err| map_sqlite_err("lookup goal_checkin by decision_id", &err))?;

    let Some((checkin_id, goal_id, round_number, status_raw, applied_at)) = linked else {
        return Ok((None, Vec::new()));
    };
    if applied_at.is_some() {
        return Ok((None, Vec::new()));
    }

    let now = now_rfc3339();
    let Some((goal, next_status)) =
        decision_transition_for_checkin(&tx, &approval, &goal_id, round_number, &status_raw)?
    else {
        mark_decision_applied(&tx, &checkin_id, &now)?;
        tx.commit()
            .map_err(|err| map_sqlite_err("commit non-actionable goal decision tx", &err))?;
        return Ok((None, Vec::new()));
    };

    let paused_at_val = if next_status == GoalStatus::Paused {
        Some(now.as_str())
    } else {
        None
    };
    tx.execute(
        "UPDATE goals
         SET status = ?1, paused_reason = NULL, paused_at = ?2, updated_at = ?3
         WHERE id = ?4",
        params![next_status.as_str(), paused_at_val, now, goal.id],
    )
    .map_err(|err| map_sqlite_err("apply goal decision status update", &err))?;

    if goal.status != GoalStatus::Active && next_status == GoalStatus::Active {
        tx.execute(
            "UPDATE goals
             SET checkin_reset_round = COALESCE(
                 (SELECT MAX(round_number) FROM goal_checkins
                  WHERE goal_id = ?1 AND status IN ('completed', 'stopped')),
                 0
             )
             WHERE id = ?1",
            params![goal.id],
        )
        .map_err(|err| map_sqlite_err("reset goal flat streak round on decision resume", &err))?;
    }

    mark_decision_applied(&tx, &checkin_id, &now)?;
    let cancelled =
        cancel_pending_goal_decision_cards_in_tx(&tx, &goal.id, Some(&approval.id), &now)?;

    let mut refreshed = fetch_goal_raw(&tx, &goal.id)?
        .ok_or_else(|| BridgeError::Storage("goal vanished after applying decision".into()))?;
    refreshed.links = list_goal_links(&tx, &goal.id)?;
    attach_live_turn_usage(&tx, std::slice::from_mut(&mut refreshed))?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit apply_goal_checkin_decision tx", &err))?;
    Ok((Some(refreshed), cancelled))
}
