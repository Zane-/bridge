//! SQLite persistence for goals, many-to-many `goal_links`, and append-only `goal_evidence`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use bridge_core::{
    AddGoalLink, ApprovalRequest, BridgeError, BridgeResult, CreateGoal,
    DEFAULT_GOAL_DAILY_TURN_BUDGET, DEFAULT_GOAL_EVIDENCE_LIMIT, DEFAULT_STOP_AFTER_FLAT_CHECKINS,
    ForumThread, Goal, GoalAutonomy, GoalAutonomyLevel, GoalCheckinCadence, GoalChecklistItem,
    GoalCrewMember, GoalDirection, GoalEvidence, GoalEvidenceSource, GoalFilter, GoalKind,
    GoalLink, GoalLinkKind, GoalStatus, GoalStopReason, MAX_GOAL_CHECKLIST_ITEMS,
    MAX_GOAL_CHECKLIST_PROOF_CHARS, MAX_GOAL_CHECKLIST_TEXT_CHARS, MAX_GOAL_DAILY_TURN_BUDGET,
    MAX_GOAL_EVIDENCE_LIMIT, MAX_GOAL_EVIDENCE_SUMMARY_CHARS, MAX_GOAL_METRIC_NAME_CHARS,
    MAX_GOAL_METRIC_UNIT_CHARS, MAX_GOAL_STATEMENT_CHARS, MAX_GOAL_STEERING_FOCUS_CHARS,
    MAX_GOAL_SUITE_NAME_CHARS, MAX_GOAL_TITLE_CHARS, MAX_GOALS_PER_PROJECT,
    MAX_STOP_AFTER_FLAT_CHECKINS, RecordGoalEvidence, SYSTEM_AUTHOR_ID, THREAD_CATEGORY_GOALS,
    THREAD_TAG_GOAL_DRAFT, ThreadWakeMode, UpdateGoal, UpdateGoalAutonomy, VerificationState,
    apply_goal_autonomy_patch, authorize_goal_update, compute_goal_progress, is_full_commit_sha,
    now_rfc3339, now_utc, start_of_utc_day, validate_finite_number, validate_numeric_bounds,
};
use rusqlite::{
    Connection, OptionalExtension, Row, TransactionBehavior, params, params_from_iter, types::Value,
};
use uuid::Uuid;

use crate::helpers::{
    bool_to_i64, decode_json, encode_json, i64_to_bool, map_sqlite_err, parse_stored_enum,
    require_non_empty, usize_to_i64,
};

pub(crate) const GOAL_COLUMNS: &str = "id, project_slug, title, statement, kind, status, metric_name, \
     metric_unit, direction, verify_suite, baseline_value, current_value, target_value, \
     checklist_json, daily_turn_budget, checkin_cadence, stop_after_flat_checkins, thread_id, \
     created_by, created_at, updated_at, agent_edits, auto_merge, autonomy_level, auto_drive, \
     auto_resume_daily, max_concurrent_tasks, crew_json, paused_reason, paused_at, steering_focus";

pub(crate) const EVIDENCE_COLUMNS: &str = "id, goal_id, project_slug, source, value, verification_run_id, \
     commit_sha, attachment_id, summary, recorded_by, created_at";

pub(crate) fn validate_max_len(field: &str, raw: &str, max_chars: usize) -> BridgeResult<String> {
    if raw.chars().count() > max_chars {
        return Err(BridgeError::InvalidInput(format!(
            "{field} exceeds {max_chars} characters"
        )));
    }
    Ok(raw.to_string())
}

pub(crate) fn clean_opt_bounded(
    field: &str,
    raw: Option<String>,
    max_chars: usize,
) -> BridgeResult<Option<String>> {
    match raw {
        None => Ok(None),
        Some(value) => {
            let trimmed = value.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                Ok(Some(validate_max_len(field, trimmed, max_chars)?))
            }
        }
    }
}

fn validate_budget(value: u32) -> BridgeResult<u32> {
    if value == 0 || value > MAX_GOAL_DAILY_TURN_BUDGET {
        return Err(BridgeError::InvalidInput(format!(
            "daily_turn_budget must be between 1 and {MAX_GOAL_DAILY_TURN_BUDGET}"
        )));
    }
    Ok(value)
}

fn validate_stop_after_flat(value: u32) -> BridgeResult<u32> {
    if value == 0 || value > MAX_STOP_AFTER_FLAT_CHECKINS {
        return Err(BridgeError::InvalidInput(format!(
            "stop_after_flat_checkins must be between 1 and {MAX_STOP_AFTER_FLAT_CHECKINS}"
        )));
    }
    Ok(value)
}

fn normalize_checklist(raw: Vec<GoalChecklistItem>) -> BridgeResult<Vec<GoalChecklistItem>> {
    if raw.len() > MAX_GOAL_CHECKLIST_ITEMS {
        return Err(BridgeError::InvalidInput(format!(
            "checklist exceeds {MAX_GOAL_CHECKLIST_ITEMS} items"
        )));
    }
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(raw.len());
    for item in raw {
        let text = require_non_empty("checklist.text", &item.text)?;
        let text = validate_max_len("checklist.text", text, MAX_GOAL_CHECKLIST_TEXT_CHARS)?;
        let id = if item.id.trim().is_empty() {
            format!("chk-{}", Uuid::new_v4().simple())
        } else {
            item.id.trim().to_string()
        };
        if !seen.insert(id.clone()) {
            return Err(BridgeError::InvalidInput(format!(
                "duplicate checklist item id '{id}'"
            )));
        }
        let proof = clean_opt_bounded(
            "checklist.proof",
            item.proof,
            MAX_GOAL_CHECKLIST_PROOF_CHARS,
        )?;
        out.push(GoalChecklistItem {
            id,
            text,
            done: item.done,
            proof,
        });
    }
    Ok(out)
}

pub(crate) fn ensure_same_project_target(
    conn: &Connection,
    table: &str,
    id_col: &str,
    label: &str,
    target_id: &str,
    expected_project: &str,
) -> BridgeResult<()> {
    let sql = format!("SELECT project_slug FROM {table} WHERE {id_col} = ?1");
    let found: Option<String> = conn
        .query_row(&sql, params![target_id], |row| row.get(0))
        .optional()
        .map_err(|err| map_sqlite_err(&format!("verify {label} project"), &err))?;
    let Some(actual_project) = found else {
        return Err(BridgeError::NotFound(format!("{label} '{target_id}'")));
    };
    if !actual_project.eq_ignore_ascii_case(expected_project) {
        return Err(BridgeError::InvalidInput(format!(
            "{label} '{target_id}' belongs to project '{actual_project}', not '{expected_project}'"
        )));
    }
    Ok(())
}

fn row_to_goal_autonomy(row: &Row<'_>) -> BridgeResult<GoalAutonomy> {
    let agent_edits_raw: i64 = row
        .get(21)
        .map_err(|err| map_sqlite_err("read goals.agent_edits", &err))?;
    let auto_merge_raw: i64 = row
        .get(22)
        .map_err(|err| map_sqlite_err("read goals.auto_merge", &err))?;
    let level_raw: String = row
        .get(23)
        .map_err(|err| map_sqlite_err("read goals.autonomy_level", &err))?;
    let auto_drive_raw: i64 = row
        .get(24)
        .map_err(|err| map_sqlite_err("read goals.auto_drive", &err))?;
    let auto_resume_raw: i64 = row
        .get(25)
        .map_err(|err| map_sqlite_err("read goals.auto_resume_daily", &err))?;
    let max_tasks_raw: i64 = row
        .get(26)
        .map_err(|err| map_sqlite_err("read goals.max_concurrent_tasks", &err))?;
    let max_concurrent_tasks = u32::try_from(max_tasks_raw).map_err(|_| {
        BridgeError::Storage(format!(
            "goals.max_concurrent_tasks out of range: {max_tasks_raw}"
        ))
    })?;
    let crew_raw: String = row
        .get(27)
        .map_err(|err| map_sqlite_err("read goals.crew_json", &err))?;
    let crew: Vec<GoalCrewMember> = decode_json("goals.crew_json", &crew_raw)?;
    Ok(GoalAutonomy {
        autonomy_level: parse_stored_enum::<GoalAutonomyLevel>("goals.autonomy_level", &level_raw)?,
        agent_edits: i64_to_bool(agent_edits_raw),
        auto_drive: i64_to_bool(auto_drive_raw),
        auto_merge: i64_to_bool(auto_merge_raw),
        auto_resume_daily: i64_to_bool(auto_resume_raw),
        max_concurrent_tasks,
        crew,
    })
}

pub(crate) fn row_to_goal(row: &Row<'_>) -> BridgeResult<Goal> {
    let get_str = |idx: usize, name: &str| -> BridgeResult<String> {
        row.get(idx)
            .map_err(|err| map_sqlite_err(&format!("read goals.{name}"), &err))
    };
    let get_opt_str = |idx: usize, name: &str| -> BridgeResult<Option<String>> {
        row.get(idx)
            .map_err(|err| map_sqlite_err(&format!("read goals.{name}"), &err))
    };
    let get_opt_f64 = |idx: usize, name: &str| -> BridgeResult<Option<f64>> {
        row.get(idx)
            .map_err(|err| map_sqlite_err(&format!("read goals.{name}"), &err))
    };
    let kind = parse_stored_enum::<GoalKind>("goals.kind", &get_str(4, "kind")?)?;
    let status = parse_stored_enum::<GoalStatus>("goals.status", &get_str(5, "status")?)?;
    let direction = get_opt_str(8, "direction")?
        .map(|raw| parse_stored_enum::<GoalDirection>("goals.direction", &raw))
        .transpose()?;
    let baseline_value = get_opt_f64(10, "baseline_value")?;
    let current_value = get_opt_f64(11, "current_value")?;
    let target_value = get_opt_f64(12, "target_value")?;
    let checklist: Vec<GoalChecklistItem> =
        decode_json("goals.checklist_json", &get_str(13, "checklist_json")?)?;
    let budget_i64: i64 = row
        .get(14)
        .map_err(|err| map_sqlite_err("read goals.daily_turn_budget", &err))?;
    let daily_turn_budget = u32::try_from(budget_i64).map_err(|_| {
        BridgeError::Storage(format!(
            "goals.daily_turn_budget out of range: {budget_i64}"
        ))
    })?;
    let checkin_cadence = parse_stored_enum::<GoalCheckinCadence>(
        "goals.checkin_cadence",
        &get_str(15, "checkin_cadence")?,
    )?;
    let flat_i64: i64 = row
        .get(16)
        .map_err(|err| map_sqlite_err("read goals.stop_after_flat_checkins", &err))?;
    let stop_after_flat_checkins = u32::try_from(flat_i64).map_err(|_| {
        BridgeError::Storage(format!(
            "goals.stop_after_flat_checkins out of range: {flat_i64}"
        ))
    })?;
    let autonomy = row_to_goal_autonomy(row)?;
    let paused_reason = get_opt_str(28, "paused_reason")?
        .map(|raw| parse_stored_enum::<GoalStopReason>("goals.paused_reason", &raw))
        .transpose()?;
    let (progress_pct, uses_log_scale) = compute_goal_progress(
        kind,
        direction,
        baseline_value,
        current_value,
        target_value,
        &checklist,
    );
    Ok(Goal {
        id: get_str(0, "id")?,
        project_slug: get_str(1, "project_slug")?,
        title: get_str(2, "title")?,
        statement: get_str(3, "statement")?,
        kind,
        status,
        metric_name: get_opt_str(6, "metric_name")?,
        metric_unit: get_opt_str(7, "metric_unit")?,
        direction,
        verify_suite: get_opt_str(9, "verify_suite")?,
        baseline_value,
        current_value,
        target_value,
        checklist,
        daily_turn_budget,
        checkin_cadence,
        stop_after_flat_checkins,
        thread_id: get_opt_str(17, "thread_id")?,
        autonomy,
        paused_reason,
        paused_at: get_opt_str(29, "paused_at")?,
        steering_focus: get_opt_str(30, "steering_focus")?,
        turns_used_today: 0,
        turns_by_agent: BTreeMap::new(),
        created_by: get_str(18, "created_by")?,
        created_at: get_str(19, "created_at")?,
        updated_at: get_str(20, "updated_at")?,
        progress_pct,
        uses_log_scale,
        links: Vec::new(),
    })
}

fn row_to_link(row: &Row<'_>) -> BridgeResult<GoalLink> {
    let kind_raw: String = row
        .get(1)
        .map_err(|err| map_sqlite_err("read goal_links.target_kind", &err))?;
    Ok(GoalLink {
        goal_id: row
            .get(0)
            .map_err(|err| map_sqlite_err("read goal_links.goal_id", &err))?,
        target_kind: parse_stored_enum::<GoalLinkKind>("goal_links.target_kind", &kind_raw)?,
        target_id: row
            .get(2)
            .map_err(|err| map_sqlite_err("read goal_links.target_id", &err))?,
        checklist_item_id: row
            .get(5)
            .map_err(|err| map_sqlite_err("read goal_links.checklist_item_id", &err))?,
        created_by: row
            .get(3)
            .map_err(|err| map_sqlite_err("read goal_links.created_by", &err))?,
        created_at: row
            .get(4)
            .map_err(|err| map_sqlite_err("read goal_links.created_at", &err))?,
    })
}

pub(crate) fn row_to_evidence(row: &Row<'_>) -> BridgeResult<GoalEvidence> {
    let get_str = |idx: usize, name: &str| -> BridgeResult<String> {
        row.get(idx)
            .map_err(|err| map_sqlite_err(&format!("read goal_evidence.{name}"), &err))
    };
    let get_opt_str = |idx: usize, name: &str| -> BridgeResult<Option<String>> {
        row.get(idx)
            .map_err(|err| map_sqlite_err(&format!("read goal_evidence.{name}"), &err))
    };
    let source =
        parse_stored_enum::<GoalEvidenceSource>("goal_evidence.source", &get_str(3, "source")?)?;
    Ok(GoalEvidence {
        id: get_str(0, "id")?,
        goal_id: get_str(1, "goal_id")?,
        project_slug: get_str(2, "project_slug")?,
        source,
        value: row
            .get(4)
            .map_err(|err| map_sqlite_err("read goal_evidence.value", &err))?,
        verification_run_id: get_opt_str(5, "verification_run_id")?,
        commit_sha: get_opt_str(6, "commit_sha")?,
        attachment_id: get_opt_str(7, "attachment_id")?,
        summary: get_str(8, "summary")?,
        recorded_by: get_str(9, "recorded_by")?,
        created_at: get_str(10, "created_at")?,
    })
}

pub(crate) fn fetch_goal_raw(conn: &Connection, goal_id: &str) -> BridgeResult<Option<Goal>> {
    conn.query_row(
        &format!("SELECT {GOAL_COLUMNS} FROM goals WHERE id = ?1"),
        params![goal_id.trim()],
        |row| Ok(row_to_goal(row)),
    )
    .optional()
    .map_err(|err| map_sqlite_err("query goal by id", &err))?
    .transpose()
}

pub(crate) fn list_goal_links(conn: &Connection, goal_id: &str) -> BridgeResult<Vec<GoalLink>> {
    let mut stmt = conn
        .prepare(
            "SELECT goal_id, target_kind, target_id, created_by, created_at, checklist_item_id
             FROM goal_links
             WHERE goal_id = ?1
             ORDER BY target_kind ASC, created_at ASC, target_id ASC",
        )
        .map_err(|err| map_sqlite_err("prepare list goal_links", &err))?;
    let rows = stmt
        .query_map(params![goal_id.trim()], |row| Ok(row_to_link(row)))
        .map_err(|err| map_sqlite_err("query list goal_links", &err))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|err| map_sqlite_err("read goal_links row", &err))??);
    }
    Ok(out)
}

pub(crate) fn attach_links_for_goals(
    conn: &Connection,
    mut goals: Vec<Goal>,
) -> BridgeResult<Vec<Goal>> {
    if goals.is_empty() {
        return Ok(goals);
    }
    let mut by_goal: BTreeMap<String, Vec<GoalLink>> = BTreeMap::new();
    let mut stmt = conn
        .prepare(
            "SELECT l.goal_id, l.target_kind, l.target_id, l.created_by, l.created_at, l.checklist_item_id
             FROM goal_links l
             JOIN goals g ON g.id = l.goal_id
             WHERE g.status = 'active'
             ORDER BY l.target_kind ASC, l.created_at ASC, l.target_id ASC",
        )
        .map_err(|err| map_sqlite_err("prepare attach active goal_links", &err))?;
    let rows = stmt
        .query_map([], |row| Ok(row_to_link(row)))
        .map_err(|err| map_sqlite_err("query attach active goal_links", &err))?;
    for row in rows {
        let link =
            row.map_err(|err| map_sqlite_err("read attach active goal_links row", &err))??;
        by_goal.entry(link.goal_id.clone()).or_default().push(link);
    }
    for goal in &mut goals {
        goal.links = by_goal.remove(&goal.id).unwrap_or_default();
    }
    Ok(goals)
}

pub(crate) fn attach_links_by_ids(
    conn: &Connection,
    mut goals: Vec<Goal>,
) -> BridgeResult<Vec<Goal>> {
    if goals.is_empty() {
        return Ok(goals);
    }
    let unique: BTreeSet<String> = goals.iter().map(|g| g.id.clone()).collect();
    let placeholders = (1..=unique.len())
        .map(|i| format!("?{i}"))
        .collect::<Vec<_>>()
        .join(", ");
    let args: Vec<Value> = unique.into_iter().map(Value::Text).collect();
    let sql = format!(
        "SELECT goal_id, target_kind, target_id, created_by, created_at, checklist_item_id
         FROM goal_links
         WHERE goal_id IN ({placeholders})
         ORDER BY target_kind ASC, created_at ASC, target_id ASC"
    );
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|err| map_sqlite_err("prepare attach goal_links by ids", &err))?;
    let rows = stmt
        .query_map(params_from_iter(args), |row| Ok(row_to_link(row)))
        .map_err(|err| map_sqlite_err("query attach goal_links by ids", &err))?;
    let mut by_goal: BTreeMap<String, Vec<GoalLink>> = BTreeMap::new();
    for row in rows {
        let link = row.map_err(|err| map_sqlite_err("read goal_links row", &err))??;
        by_goal.entry(link.goal_id.clone()).or_default().push(link);
    }
    for goal in &mut goals {
        goal.links = by_goal.remove(&goal.id).unwrap_or_default();
    }
    Ok(goals)
}

fn attach_links(conn: &Connection, mut goals: Vec<Goal>) -> BridgeResult<Vec<Goal>> {
    if goals.is_empty() {
        return Ok(goals);
    }
    let mut by_goal: BTreeMap<String, Vec<GoalLink>> = BTreeMap::new();
    let project_slug = goals[0].project_slug.clone();
    let mut stmt = conn
        .prepare(
            "SELECT l.goal_id, l.target_kind, l.target_id, l.created_by, l.created_at, l.checklist_item_id
             FROM goal_links l
             JOIN goals g ON g.id = l.goal_id
             WHERE g.project_slug = ?1
             ORDER BY l.target_kind ASC, l.created_at ASC, l.target_id ASC",
        )
        .map_err(|err| map_sqlite_err("prepare attach goal_links", &err))?;
    let rows = stmt
        .query_map(params![project_slug], |row| Ok(row_to_link(row)))
        .map_err(|err| map_sqlite_err("query attach goal_links", &err))?;
    for row in rows {
        let link = row.map_err(|err| map_sqlite_err("read attach goal_links row", &err))??;
        by_goal.entry(link.goal_id.clone()).or_default().push(link);
    }
    for goal in &mut goals {
        goal.links = by_goal.remove(&goal.id).unwrap_or_default();
    }
    Ok(goals)
}

/// Populates live UTC-day turn totals (`turns_used_today` and `turns_by_agent`) from
/// `dispatch_runs` (`started_at >= start_of_utc_day(now_utc())`, `state != 'retired'`) across
/// each goal's [`crate::claim_guards::goal_scope_keys`].
pub(crate) fn attach_live_turn_usage(conn: &Connection, goals: &mut [Goal]) -> BridgeResult<()> {
    if goals.is_empty() {
        return Ok(());
    }
    let since = start_of_utc_day(now_utc());
    let unique_projects: BTreeSet<String> = goals.iter().map(|g| g.project_slug.clone()).collect();
    let mut by_project: BTreeMap<String, BTreeMap<String, Vec<(String, u32)>>> = BTreeMap::new();
    for project_slug in unique_projects {
        let mut stmt = conn
            .prepare(
                "SELECT scope_key, agent_id, COUNT(*)
                 FROM dispatch_runs
                 WHERE project_slug = ?1
                   AND started_at >= ?2
                   AND state != 'retired'
                 GROUP BY scope_key, agent_id",
            )
            .map_err(|err| map_sqlite_err("prepare live goal turn usage", &err))?;
        let rows = stmt
            .query_map(params![project_slug, since], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            })
            .map_err(|err| map_sqlite_err("query live goal turn usage", &err))?;
        let mut by_scope: BTreeMap<String, Vec<(String, u32)>> = BTreeMap::new();
        for row in rows {
            let (scope_key, agent_id, count_i64) =
                row.map_err(|err| map_sqlite_err("read live goal turn usage row", &err))?;
            let count = u32::try_from(count_i64.max(0)).unwrap_or(u32::MAX);
            if count > 0 {
                by_scope
                    .entry(scope_key.trim().to_string())
                    .or_default()
                    .push((agent_id, count));
            }
        }
        by_project.insert(project_slug, by_scope);
    }

    for goal in goals {
        goal.turns_used_today = 0;
        goal.turns_by_agent.clear();
        let Some(by_scope) = by_project.get(&goal.project_slug) else {
            continue;
        };
        if by_scope.is_empty() {
            continue;
        }
        let scopes: BTreeSet<String> = crate::claim_guards::goal_scope_keys(conn, &goal.id)?
            .into_iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        let mut total = 0u32;
        for scope in scopes {
            if let Some(entries) = by_scope.get(&scope) {
                for (agent_id, count) in entries {
                    let entry = goal.turns_by_agent.entry(agent_id.clone()).or_insert(0);
                    *entry = entry.saturating_add(*count);
                    total = total.saturating_add(*count);
                }
            }
        }
        goal.turns_used_today = total;
    }
    Ok(())
}

pub(crate) fn list_goals(conn: &Connection, filter: &GoalFilter) -> BridgeResult<Vec<Goal>> {
    let project_slug = require_non_empty("project_slug", &filter.project_slug)?;
    let mut sql = format!("SELECT {GOAL_COLUMNS} FROM goals WHERE project_slug = ?1");
    let mut args = vec![Value::Text(project_slug.to_string())];
    if let Some(status) = filter.status {
        sql.push_str(" AND status = ?2");
        args.push(Value::Text(status.as_str().to_string()));
    }
    sql.push_str(" ORDER BY updated_at DESC, id ASC");
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|err| map_sqlite_err("prepare list_goals", &err))?;
    let rows = stmt
        .query_map(rusqlite::params_from_iter(args), |row| Ok(row_to_goal(row)))
        .map_err(|err| map_sqlite_err("query list_goals", &err))?;
    let mut goals = Vec::new();
    for row in rows {
        goals.push(row.map_err(|err| map_sqlite_err("read goals row", &err))??);
    }
    let mut goals = attach_links(conn, goals)?;
    attach_live_turn_usage(conn, &mut goals)?;
    Ok(goals)
}

pub(crate) fn get_goal(conn: &Connection, goal_id: &str) -> BridgeResult<Option<Goal>> {
    let Some(mut goal) = fetch_goal_raw(conn, goal_id)? else {
        return Ok(None);
    };
    goal.links = list_goal_links(conn, &goal.id)?;
    attach_live_turn_usage(conn, std::slice::from_mut(&mut goal))?;
    Ok(Some(goal))
}

struct ValidatedCreateGoal {
    project_slug: String,
    created_by: String,
    title: String,
    statement: String,
    kind: GoalKind,
    status: GoalStatus,
    metric_name: Option<String>,
    metric_unit: Option<String>,
    direction: Option<GoalDirection>,
    verify_suite: Option<String>,
    baseline_value: Option<f64>,
    target_value: Option<f64>,
    checklist: Vec<GoalChecklistItem>,
    daily_turn_budget: u32,
    checkin_cadence: GoalCheckinCadence,
    stop_after_flat_checkins: u32,
    thread_id: Option<String>,
}

fn validate_create_goal(input: &CreateGoal) -> BridgeResult<ValidatedCreateGoal> {
    let project_slug = require_non_empty("project_slug", &input.project_slug)?.to_string();
    let created_by = require_non_empty("created_by", &input.created_by)?.to_string();
    let title = validate_max_len(
        "title",
        require_non_empty("title", &input.title)?,
        MAX_GOAL_TITLE_CHARS,
    )?;
    let statement = validate_max_len(
        "statement",
        input.statement.trim(),
        MAX_GOAL_STATEMENT_CHARS,
    )?;
    let (direction, baseline_value, target_value) = match input.kind {
        GoalKind::Numeric => {
            validate_numeric_bounds(input.direction, input.baseline_value, input.target_value)?;
            (input.direction, input.baseline_value, input.target_value)
        }
        GoalKind::Checklist => (None, None, None),
    };
    Ok(ValidatedCreateGoal {
        project_slug,
        created_by,
        title,
        statement,
        kind: input.kind,
        status: input.status.unwrap_or(GoalStatus::Draft),
        metric_name: clean_opt_bounded(
            "metric_name",
            input.metric_name.clone(),
            MAX_GOAL_METRIC_NAME_CHARS,
        )?,
        metric_unit: clean_opt_bounded(
            "metric_unit",
            input.metric_unit.clone(),
            MAX_GOAL_METRIC_UNIT_CHARS,
        )?,
        direction,
        verify_suite: clean_opt_bounded(
            "verify_suite",
            input.verify_suite.clone(),
            MAX_GOAL_SUITE_NAME_CHARS,
        )?,
        baseline_value,
        target_value,
        checklist: normalize_checklist(input.checklist.clone())?,
        daily_turn_budget: validate_budget(
            input
                .daily_turn_budget
                .unwrap_or(DEFAULT_GOAL_DAILY_TURN_BUDGET),
        )?,
        checkin_cadence: input.checkin_cadence.unwrap_or_default(),
        stop_after_flat_checkins: validate_stop_after_flat(
            input
                .stop_after_flat_checkins
                .unwrap_or(DEFAULT_STOP_AFTER_FLAT_CHECKINS),
        )?,
        thread_id: clean_opt_bounded("thread_id", input.thread_id.clone(), 128)?,
    })
}

struct GoalTrackingThreadSpec<'a> {
    project_slug: &'a str,
    title: &'a str,
    statement: &'a str,
    metric_name: Option<&'a str>,
    metric_unit: Option<&'a str>,
    baseline_value: Option<f64>,
    target_value: Option<f64>,
    created_by: &'a str,
    draft_thread_id: Option<&'a str>,
}

impl<'a> GoalTrackingThreadSpec<'a> {
    fn from_validated(spec: &'a ValidatedCreateGoal, draft_thread_id: Option<&'a str>) -> Self {
        Self {
            project_slug: &spec.project_slug,
            title: &spec.title,
            statement: &spec.statement,
            metric_name: spec.metric_name.as_deref(),
            metric_unit: spec.metric_unit.as_deref(),
            baseline_value: spec.baseline_value,
            target_value: spec.target_value,
            created_by: &spec.created_by,
            draft_thread_id,
        }
    }
}

fn is_legacy_goal_draft_body(body: &str) -> bool {
    let lower = body.to_ascii_lowercase();
    [
        "let's craft and agree on a new goal for ",
        "let\u{2019}s craft and agree on a new goal for ",
        "let's collaborate to craft and agree on a new goal for ",
        "let\u{2019}s collaborate to craft and agree on a new goal for ",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn is_goal_draft_thread_fields(category: &str, body: &str, tags_json: &str) -> BridgeResult<bool> {
    let tags: Vec<String> = decode_json("forum_threads.tags", tags_json)?;
    if tags
        .iter()
        .any(|t| t.trim().eq_ignore_ascii_case(THREAD_TAG_GOAL_DRAFT))
    {
        return Ok(true);
    }
    Ok(category.trim().eq_ignore_ascii_case(THREAD_CATEGORY_GOALS)
        && is_legacy_goal_draft_body(body))
}

fn is_goal_draft_thread(tx: &Connection, thread_id: &str) -> BridgeResult<bool> {
    let row: Option<(String, String, String)> = tx
        .query_row(
            "SELECT category, body, tags_json FROM forum_threads WHERE id = ?1",
            params![thread_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(|err| map_sqlite_err("check goal draft thread", &err))?;
    match row {
        Some((category, body, tags_json)) => {
            is_goal_draft_thread_fields(&category, &body, &tags_json)
        }
        None => Ok(false),
    }
}

fn archive_goal_draft_thread(
    tx: &Connection,
    thread_id: &str,
    now: &str,
) -> BridgeResult<Option<ForumThread>> {
    let tags_raw: Option<String> = tx
        .query_row(
            "SELECT tags_json FROM forum_threads WHERE id = ?1",
            params![thread_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(|err| map_sqlite_err("read goal draft thread tags", &err))?;
    let Some(tags_raw) = tags_raw else {
        return Ok(None);
    };
    let mut tags: Vec<String> = decode_json("forum_threads.tags", &tags_raw)?;
    if !tags
        .iter()
        .any(|t| t.trim().eq_ignore_ascii_case(THREAD_TAG_GOAL_DRAFT))
    {
        tags.push(THREAD_TAG_GOAL_DRAFT.to_string());
    }
    let next_tags_json = encode_json("forum_threads.tags", &tags)?;
    tx.execute(
        "UPDATE forum_threads
         SET archived_at = COALESCE(archived_at, ?2),
             tags_json = ?3
         WHERE id = ?1",
        params![thread_id, now, next_tags_json],
    )
    .map_err(|err| map_sqlite_err("archive goal draft thread", &err))?;
    crate::threads::fetch_thread_by_id(tx, thread_id)
}

fn build_goal_tracking_thread_body(spec: &GoalTrackingThreadSpec<'_>) -> String {
    let trimmed = spec.statement.trim();
    let mut body = if trimmed.is_empty() {
        format!("Dedicated tracking thread for goal **{}**.", spec.title)
    } else {
        trimmed.to_string()
    };
    if let Some(metric) = spec.metric_name {
        let unit = spec.metric_unit.unwrap_or("");
        let _ = write!(body, "\n\n**Metric:** {metric}");
        if let Some(base) = spec.baseline_value {
            let _ = write!(body, " · baseline `{base}{unit}`");
        }
        if let Some(target) = spec.target_value {
            let _ = write!(body, " · target `{target}{unit}`");
        }
    }
    if let Some(draft_tid) = spec.draft_thread_id {
        let _ = write!(
            body,
            "\n\nCrafted in [draft session](bridge://thread/{draft_tid})."
        );
    }
    body
}

fn insert_goal_tracking_thread(
    tx: &Connection,
    spec: &GoalTrackingThreadSpec<'_>,
    now: &str,
) -> BridgeResult<ForumThread> {
    let tid = Uuid::new_v4().to_string();
    let thread_body = build_goal_tracking_thread_body(spec);
    let tags = vec!["goal".to_string()];
    let tags_json = encode_json("forum_threads.tags", &tags)?;
    tx.execute(
        "INSERT INTO forum_threads (
            id, project_slug, title, category, body, author_id, author_model,
            pinned, locked, tags_json, reply_count, last_activity_at, created_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, 0, 0, ?7, 0, ?8, ?8)",
        params![
            tid,
            spec.project_slug,
            spec.title,
            THREAD_CATEGORY_GOALS,
            thread_body,
            spec.created_by,
            tags_json,
            now,
        ],
    )
    .map_err(|err| map_sqlite_err("insert goal tracking thread", &err))?;
    Ok(ForumThread {
        id: tid,
        project_slug: spec.project_slug.to_string(),
        title: spec.title.to_string(),
        category: THREAD_CATEGORY_GOALS.to_string(),
        body: thread_body,
        author_id: spec.created_by.to_string(),
        author_model: None,
        pinned: false,
        locked: false,
        archived_at: None,
        wake_mode: ThreadWakeMode::DirectMentions,
        tags,
        reply_count: 0,
        last_activity_at: now.to_string(),
        created_at: now.to_string(),
    })
}

struct DraftBoundGoal {
    id: String,
    project_slug: String,
    title: String,
    statement: String,
    metric_name: Option<String>,
    metric_unit: Option<String>,
    baseline_value: Option<f64>,
    target_value: Option<f64>,
    created_by: String,
    draft_thread_id: String,
}

fn list_draft_bound_goals(conn: &Connection) -> BridgeResult<Vec<DraftBoundGoal>> {
    let mut stmt = conn
        .prepare(
            "SELECT g.id, g.project_slug, g.title, g.statement, g.metric_name, g.metric_unit,
                    g.baseline_value, g.target_value, g.created_by, g.thread_id,
                    t.category, t.body, t.tags_json
             FROM goals g
             JOIN forum_threads t ON t.id = g.thread_id
             WHERE g.status != 'archived'
             ORDER BY g.created_at ASC, g.id ASC",
        )
        .map_err(|err| map_sqlite_err("prepare backfill goal tracking threads", &err))?;
    let rows = stmt
        .query_map([], |row| {
            Ok((
                DraftBoundGoal {
                    id: row.get(0)?,
                    project_slug: row.get(1)?,
                    title: row.get(2)?,
                    statement: row.get(3)?,
                    metric_name: row.get(4)?,
                    metric_unit: row.get(5)?,
                    baseline_value: row.get(6)?,
                    target_value: row.get(7)?,
                    created_by: row.get(8)?,
                    draft_thread_id: row.get(9)?,
                },
                row.get::<_, String>(10)?,
                row.get::<_, String>(11)?,
                row.get::<_, String>(12)?,
            ))
        })
        .map_err(|err| map_sqlite_err("query goals needing tracking thread backfill", &err))?;

    let mut pending = Vec::new();
    for row in rows {
        let (goal, category, body, tags_json) =
            row.map_err(|err| map_sqlite_err("read goal for tracking thread backfill", &err))?;
        if is_goal_draft_thread_fields(&category, &body, &tags_json)? {
            pending.push(goal);
        }
    }
    Ok(pending)
}

/// Idempotently creates a dedicated visible `goals` tracking thread for every non-archived goal
/// whose `thread_id` still points to an ephemeral collaborative goal-draft session, updates
/// `goals.thread_id`, and archives the superseded draft session.
pub(crate) fn backfill_goal_tracking_threads(conn: &Connection) -> BridgeResult<usize> {
    let pending = list_draft_bound_goals(conn)?;
    if pending.is_empty() {
        return Ok(0);
    }

    conn.execute_batch("SAVEPOINT backfill_goal_tracking_threads")
        .map_err(|err| map_sqlite_err("begin backfill_goal_tracking_threads savepoint", &err))?;

    let result = (|| -> BridgeResult<usize> {
        let now = now_rfc3339();
        let mut backfilled = 0usize;
        for goal in pending {
            let author_id = if goal.created_by.trim().is_empty() {
                SYSTEM_AUTHOR_ID
            } else {
                goal.created_by.trim()
            };
            let tracking = insert_goal_tracking_thread(
                conn,
                &GoalTrackingThreadSpec {
                    project_slug: &goal.project_slug,
                    title: &goal.title,
                    statement: &goal.statement,
                    metric_name: goal.metric_name.as_deref(),
                    metric_unit: goal.metric_unit.as_deref(),
                    baseline_value: goal.baseline_value,
                    target_value: goal.target_value,
                    created_by: author_id,
                    draft_thread_id: Some(&goal.draft_thread_id),
                },
                &now,
            )?;
            let updated = conn
                .execute(
                    "UPDATE goals
                     SET thread_id = ?1, updated_at = ?2
                     WHERE id = ?3 AND thread_id = ?4",
                    params![tracking.id, now, goal.id, goal.draft_thread_id],
                )
                .map_err(|err| map_sqlite_err("update backfilled goal thread_id", &err))?;
            if updated > 0 {
                let _ = archive_goal_draft_thread(conn, &goal.draft_thread_id, &now)?;
                backfilled += 1;
            } else {
                conn.execute(
                    "DELETE FROM forum_threads WHERE id = ?1",
                    params![tracking.id],
                )
                .map_err(|err| map_sqlite_err("delete orphan backfilled goal thread", &err))?;
            }
        }
        Ok(backfilled)
    })();

    match result {
        Ok(count) => {
            conn.execute_batch("RELEASE SAVEPOINT backfill_goal_tracking_threads")
                .map_err(|err| {
                    map_sqlite_err("release backfill_goal_tracking_threads savepoint", &err)
                })?;
            Ok(count)
        }
        Err(err) => {
            let _ = conn.execute_batch(
                "ROLLBACK TO SAVEPOINT backfill_goal_tracking_threads;
                 RELEASE SAVEPOINT backfill_goal_tracking_threads;",
            );
            Err(err)
        }
    }
}

fn resolve_goal_thread_for_create(
    tx: &Connection,
    spec: &ValidatedCreateGoal,
    now: &str,
) -> BridgeResult<(Option<String>, Vec<ForumThread>)> {
    if let Some(ref tid) = spec.thread_id {
        ensure_same_project_target(tx, "forum_threads", "id", "thread", tid, &spec.project_slug)?;
        if is_goal_draft_thread(tx, tid)? {
            let tracking = insert_goal_tracking_thread(
                tx,
                &GoalTrackingThreadSpec::from_validated(spec, Some(tid)),
                now,
            )?;
            let archived_draft = archive_goal_draft_thread(tx, tid, now)?;
            let tracking_id = tracking.id.clone();
            let mut touched = vec![tracking];
            if let Some(draft) = archived_draft {
                touched.push(draft);
            }
            return Ok((Some(tracking_id), touched));
        }
        return Ok((Some(tid.clone()), Vec::new()));
    }
    let tracking =
        insert_goal_tracking_thread(tx, &GoalTrackingThreadSpec::from_validated(spec, None), now)?;
    Ok((Some(tracking.id.clone()), vec![tracking]))
}

pub(crate) fn create_goal(
    conn: &mut Connection,
    input: &CreateGoal,
) -> BridgeResult<(Goal, Vec<ForumThread>)> {
    let spec = validate_create_goal(input)?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin create_goal tx", &err))?;
    let project_exists: i64 = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM projects WHERE slug = ?1)",
            params![spec.project_slug],
            |row| row.get(0),
        )
        .map_err(|err| map_sqlite_err("check goal project", &err))?;
    if project_exists == 0 {
        return Err(BridgeError::NotFound(format!(
            "project '{}'",
            spec.project_slug
        )));
    }
    let count: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM goals WHERE project_slug = ?1",
            params![spec.project_slug],
            |row| row.get(0),
        )
        .map_err(|err| map_sqlite_err("count project goals", &err))?;
    if count >= usize_to_i64("MAX_GOALS_PER_PROJECT", MAX_GOALS_PER_PROJECT)? {
        return Err(BridgeError::InvalidInput(format!(
            "project '{}' already has {MAX_GOALS_PER_PROJECT} goals",
            spec.project_slug
        )));
    }

    let id = Uuid::new_v4().to_string();
    let now = now_rfc3339();
    let (resolved_thread_id, touched_threads) = resolve_goal_thread_for_create(&tx, &spec, &now)?;

    let checklist_json = encode_json("goals.checklist_json", &spec.checklist)?;
    tx.execute(
        "INSERT INTO goals (
            id, project_slug, title, statement, kind, status, metric_name, metric_unit,
            direction, verify_suite, baseline_value, current_value, target_value,
            checklist_json, daily_turn_budget, checkin_cadence, stop_after_flat_checkins,
            thread_id, created_by, created_at, updated_at
        ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, NULL, ?12, ?13, ?14, ?15, ?16,
            ?17, ?18, ?19, ?19
        )",
        params![
            id,
            spec.project_slug,
            spec.title,
            spec.statement,
            spec.kind.as_str(),
            spec.status.as_str(),
            spec.metric_name,
            spec.metric_unit,
            spec.direction.map(GoalDirection::as_str),
            spec.verify_suite,
            spec.baseline_value,
            spec.target_value,
            checklist_json,
            i64::from(spec.daily_turn_budget),
            spec.checkin_cadence.as_str(),
            i64::from(spec.stop_after_flat_checkins),
            resolved_thread_id,
            spec.created_by,
            now,
        ],
    )
    .map_err(|err| map_sqlite_err("insert goal", &err))?;
    let mut goal = fetch_goal_raw(&tx, &id)?
        .ok_or_else(|| BridgeError::Storage("goal vanished after insert".to_string()))?;
    attach_live_turn_usage(&tx, std::slice::from_mut(&mut goal))?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit create_goal tx", &err))?;
    Ok((goal, touched_threads))
}

fn checklist_done_delta(
    before: &[GoalChecklistItem],
    after: &[GoalChecklistItem],
) -> Option<String> {
    if before == after {
        return None;
    }
    let before_done = before.iter().filter(|i| i.done).count();
    let after_done = after.iter().filter(|i| i.done).count();
    let changed_done = before
        .iter()
        .any(|b| match after.iter().find(|a| a.id == b.id) {
            Some(a) => a.done != b.done,
            None => b.done,
        })
        || after
            .iter()
            .any(|a| !before.iter().any(|b| b.id == a.id) && a.done);
    if !changed_done {
        return None;
    }
    Some(format!(
        "Checklist updated ({before_done}/{} -> {after_done}/{} complete)",
        before.len(),
        after.len()
    ))
}

fn apply_goal_patch(tx: &Connection, g: &mut Goal, patch: UpdateGoal) -> BridgeResult<()> {
    if let Some(title) = patch.title {
        g.title = validate_max_len(
            "title",
            require_non_empty("title", &title)?,
            MAX_GOAL_TITLE_CHARS,
        )?;
    }
    if let Some(statement) = patch.statement {
        g.statement = validate_max_len("statement", statement.trim(), MAX_GOAL_STATEMENT_CHARS)?;
    }
    if let Some(status) = patch.status {
        g.status = status;
    }
    if patch.clear_metric_name {
        g.metric_name = None;
    } else if let Some(val) = patch.metric_name {
        g.metric_name = clean_opt_bounded("metric_name", Some(val), MAX_GOAL_METRIC_NAME_CHARS)?;
    }
    if patch.clear_metric_unit {
        g.metric_unit = None;
    } else if let Some(val) = patch.metric_unit {
        g.metric_unit = clean_opt_bounded("metric_unit", Some(val), MAX_GOAL_METRIC_UNIT_CHARS)?;
    }
    if let Some(direction) = patch.direction {
        g.direction = match g.kind {
            GoalKind::Numeric => Some(direction),
            GoalKind::Checklist => None,
        };
    }
    if patch.clear_verify_suite {
        g.verify_suite = None;
    } else if let Some(val) = patch.verify_suite {
        g.verify_suite = clean_opt_bounded("verify_suite", Some(val), MAX_GOAL_SUITE_NAME_CHARS)?;
    }
    let touches_bounds = patch.direction.is_some()
        || patch.baseline_value.is_some()
        || patch.clear_baseline_value
        || patch.target_value.is_some()
        || patch.clear_target_value;
    if patch.clear_baseline_value {
        g.baseline_value = None;
    } else if let Some(val) = patch.baseline_value {
        g.baseline_value = Some(validate_finite_number("baseline_value", val)?);
    }
    if patch.clear_target_value {
        g.target_value = None;
    } else if let Some(val) = patch.target_value {
        g.target_value = Some(validate_finite_number("target_value", val)?);
    }
    if g.kind == GoalKind::Numeric {
        if touches_bounds {
            validate_numeric_bounds(g.direction, g.baseline_value, g.target_value)?;
        }
    } else {
        g.baseline_value = None;
        g.target_value = None;
        g.direction = None;
    }
    if let Some(checklist) = patch.checklist {
        g.checklist = normalize_checklist(checklist)?;
    }
    if let Some(budget) = patch.daily_turn_budget {
        g.daily_turn_budget = validate_budget(budget)?;
    }
    if let Some(cadence) = patch.checkin_cadence {
        g.checkin_cadence = cadence;
    }
    if let Some(flat) = patch.stop_after_flat_checkins {
        g.stop_after_flat_checkins = validate_stop_after_flat(flat)?;
    }
    if patch.clear_thread_id {
        g.thread_id = None;
    } else if let Some(tid) = patch.thread_id {
        let cleaned = clean_opt_bounded("thread_id", Some(tid), 128)?;
        if let Some(ref thread_id) = cleaned {
            ensure_same_project_target(
                tx,
                "forum_threads",
                "id",
                "thread",
                thread_id,
                &g.project_slug,
            )?;
        }
        g.thread_id = cleaned;
    }
    if patch.clear_steering_focus {
        g.steering_focus = None;
    } else if let Some(focus) = patch.steering_focus {
        g.steering_focus =
            clean_opt_bounded("steering_focus", Some(focus), MAX_GOAL_STEERING_FOCUS_CHARS)?;
    }
    Ok(())
}

pub(crate) fn update_goal(
    conn: &mut Connection,
    goal_id: &str,
    patch: UpdateGoal,
    audit_actor: &str,
    is_admin: bool,
) -> BridgeResult<(Goal, Vec<ApprovalRequest>)> {
    let id = require_non_empty("goal_id", goal_id)?.to_string();
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin update_goal tx", &err))?;
    let mut g =
        fetch_goal_raw(&tx, &id)?.ok_or_else(|| BridgeError::NotFound(format!("goal '{id}'")))?;
    // Enforce authorization atomically against the freshly read row to avoid TOCTOU races.
    authorize_goal_update(is_admin, &g, &patch)?;
    let old_status = g.status;
    let old_checklist = g.checklist.clone();
    apply_goal_patch(&tx, &mut g, patch)?;

    let now = now_rfc3339();
    // Explicitly omit `current_value` from UPDATE so only `hub_measured` evidence modifies it.
    tx.execute(
        "UPDATE goals
         SET title = ?1, statement = ?2, status = ?3, metric_name = ?4, metric_unit = ?5,
             direction = ?6, verify_suite = ?7, baseline_value = ?8, target_value = ?9,
             checklist_json = ?10, daily_turn_budget = ?11, checkin_cadence = ?12,
             stop_after_flat_checkins = ?13, thread_id = ?14, steering_focus = ?15,
             updated_at = ?16
         WHERE id = ?17",
        params![
            g.title,
            g.statement,
            g.status.as_str(),
            g.metric_name,
            g.metric_unit,
            g.direction.map(GoalDirection::as_str),
            g.verify_suite,
            g.baseline_value,
            g.target_value,
            encode_json("goals.checklist_json", &g.checklist)?,
            i64::from(g.daily_turn_budget),
            g.checkin_cadence.as_str(),
            i64::from(g.stop_after_flat_checkins),
            g.thread_id,
            g.steering_focus,
            now,
            g.id,
        ],
    )
    .map_err(|err| map_sqlite_err("update goal", &err))?;

    let mut cancelled_cards = Vec::new();
    if old_status != GoalStatus::Active && g.status == GoalStatus::Active {
        tx.execute(
            "UPDATE goals
             SET paused_reason = NULL,
                 paused_at = NULL,
                 checkin_reset_round = COALESCE(
                     (SELECT MAX(round_number) FROM goal_checkins
                      WHERE goal_id = ?1 AND status IN ('completed', 'stopped')),
                     0
                 )
             WHERE id = ?1",
            params![g.id],
        )
        .map_err(|err| map_sqlite_err("reset goal flat streak round", &err))?;
        cancelled_cards =
            crate::approvals::cancel_pending_goal_decision_cards_in_tx(&tx, &g.id, None, &now)?;
    } else if old_status != g.status && g.status != GoalStatus::Paused {
        tx.execute(
            "UPDATE goals SET paused_reason = NULL, paused_at = NULL WHERE id = ?1",
            params![g.id],
        )
        .map_err(|err| map_sqlite_err("clear goal paused metadata", &err))?;
        if matches!(g.status, GoalStatus::Met | GoalStatus::Archived) {
            cancelled_cards =
                crate::approvals::cancel_pending_goal_decision_cards_in_tx(&tx, &g.id, None, &now)?;
        }
    }

    if g.kind == GoalKind::Checklist
        && let Some(summary) = checklist_done_delta(&old_checklist, &g.checklist)
    {
        let ev_id = Uuid::new_v4().to_string();
        let actor = if audit_actor.trim().is_empty() {
            "admin"
        } else {
            audit_actor.trim()
        };
        #[allow(clippy::cast_precision_loss)]
        let done_val = g.checklist.iter().filter(|i| i.done).count() as f64;
        tx.execute(
            "INSERT INTO goal_evidence (
                id, goal_id, project_slug, source, value, verification_run_id,
                commit_sha, attachment_id, summary, recorded_by, created_at
            ) VALUES (?1, ?2, ?3, 'checklist', ?4, NULL, NULL, NULL, ?5, ?6, ?7)",
            params![ev_id, g.id, g.project_slug, done_val, summary, actor, now],
        )
        .map_err(|err| map_sqlite_err("insert checklist audit evidence", &err))?;
    }

    let mut refreshed = fetch_goal_raw(&tx, &g.id)?
        .ok_or_else(|| BridgeError::Storage("goal vanished after update".to_string()))?;
    refreshed.links = list_goal_links(&tx, &g.id)?;
    attach_live_turn_usage(&tx, std::slice::from_mut(&mut refreshed))?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit update_goal tx", &err))?;
    Ok((refreshed, cancelled_cards))
}

pub(crate) fn delete_goal(
    conn: &mut Connection,
    goal_id: &str,
) -> BridgeResult<(String, Option<ForumThread>)> {
    let id = require_non_empty("goal_id", goal_id)?.to_string();
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin delete_goal tx", &err))?;
    let (project_slug, thread_id): (String, Option<String>) = tx
        .query_row(
            "SELECT project_slug, thread_id FROM goals WHERE id = ?1",
            params![id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(|err| map_sqlite_err("query goal for delete", &err))?
        .ok_or_else(|| BridgeError::NotFound(format!("goal '{id}'")))?;
    tx.execute("DELETE FROM goals WHERE id = ?1", params![id])
        .map_err(|err| map_sqlite_err("delete goal", &err))?;
    // Archive any ephemeral goal-draft session thread that was bound exclusively to this goal so
    // deleting the goal does not resurrect an unbound draft card in the Goals tab.
    let mut archived_thread = None;
    if let Some(ref tid) = thread_id {
        let still_linked: i64 = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM goals WHERE thread_id = ?1)",
                params![tid],
                |row| row.get(0),
            )
            .map_err(|err| map_sqlite_err("check remaining goal thread links", &err))?;
        if still_linked == 0 {
            let now = now_rfc3339();
            let updated = tx
                .execute(
                    "UPDATE forum_threads
                     SET archived_at = ?2
                     WHERE id = ?1
                       AND archived_at IS NULL
                       AND EXISTS (SELECT 1 FROM json_each(tags_json) WHERE LOWER(value) = ?3)",
                    params![tid, now, THREAD_TAG_GOAL_DRAFT],
                )
                .map_err(|err| map_sqlite_err("archive deleted goal draft thread", &err))?;
            if updated > 0 {
                archived_thread = crate::threads::fetch_thread_by_id(&tx, tid)?;
            }
        }
    }
    tx.commit()
        .map_err(|err| map_sqlite_err("commit delete_goal tx", &err))?;
    Ok((project_slug, archived_thread))
}

pub(crate) fn add_goal_link(
    conn: &mut Connection,
    input: &AddGoalLink,
) -> BridgeResult<(String, GoalLink)> {
    let goal_id = require_non_empty("goal_id", &input.goal_id)?.to_string();
    let target_id = require_non_empty("target_id", &input.target_id)?.to_string();
    let created_by = require_non_empty("created_by", &input.created_by)?.to_string();
    let checklist_item_id =
        clean_opt_bounded("checklist_item_id", input.checklist_item_id.clone(), 128)?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin add_goal_link tx", &err))?;
    let goal = fetch_goal_raw(&tx, &goal_id)?
        .ok_or_else(|| BridgeError::NotFound(format!("goal '{goal_id}'")))?;
    if let Some(ref cid) = checklist_item_id
        && !goal.checklist.iter().any(|item| item.id == *cid)
    {
        return Err(BridgeError::InvalidInput(format!(
            "checklist item '{cid}' not found on goal '{goal_id}'"
        )));
    }
    let project_slug = goal.project_slug;

    match input.target_kind {
        GoalLinkKind::Milestone => {
            ensure_same_project_target(
                &tx,
                "milestones",
                "id",
                "milestone",
                &target_id,
                &project_slug,
            )?;
        }
        GoalLinkKind::Item => {
            ensure_same_project_target(&tx, "work_items", "id", "item", &target_id, &project_slug)?;
        }
        GoalLinkKind::Thread => {
            ensure_same_project_target(
                &tx,
                "forum_threads",
                "id",
                "thread",
                &target_id,
                &project_slug,
            )?;
        }
    }

    let now = now_rfc3339();
    tx.execute(
        "INSERT INTO goal_links (
             goal_id, target_kind, target_id, created_by, created_at, checklist_item_id
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(goal_id, target_kind, target_id) DO UPDATE
         SET checklist_item_id = COALESCE(excluded.checklist_item_id, goal_links.checklist_item_id)",
        params![
            goal_id,
            input.target_kind.as_str(),
            target_id,
            created_by,
            now,
            checklist_item_id,
        ],
    )
    .map_err(|err| map_sqlite_err("insert goal_link", &err))?;
    let link = tx
        .query_row(
            "SELECT goal_id, target_kind, target_id, created_by, created_at, checklist_item_id
             FROM goal_links
             WHERE goal_id = ?1 AND target_kind = ?2 AND target_id = ?3",
            params![goal_id, input.target_kind.as_str(), target_id],
            |row| Ok(row_to_link(row)),
        )
        .map_err(|err| map_sqlite_err("read inserted goal_link", &err))??;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit add_goal_link tx", &err))?;
    Ok((project_slug, link))
}

pub(crate) fn remove_goal_link(
    conn: &mut Connection,
    goal_id: &str,
    target_kind: GoalLinkKind,
    target_id: &str,
) -> BridgeResult<(String, bool)> {
    let goal_id = require_non_empty("goal_id", goal_id)?.to_string();
    let target_id = require_non_empty("target_id", target_id)?.to_string();
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin remove_goal_link tx", &err))?;
    let project_slug: String = tx
        .query_row(
            "SELECT project_slug FROM goals WHERE id = ?1",
            params![goal_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(|err| map_sqlite_err("check goal for unlink", &err))?
        .ok_or_else(|| BridgeError::NotFound(format!("goal '{goal_id}'")))?;
    let removed = tx
        .execute(
            "DELETE FROM goal_links WHERE goal_id = ?1 AND target_kind = ?2 AND target_id = ?3",
            params![goal_id, target_kind.as_str(), target_id],
        )
        .map_err(|err| map_sqlite_err("delete goal_link", &err))?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit remove_goal_link tx", &err))?;
    Ok((project_slug, removed > 0))
}

/// Shortest item ID prefix accepted as a PR task ref.
const MIN_ITEM_REF_LEN: usize = 8;

/// Ties PR `pr_number` to every project item matching one of `item_refs`, for good (idempotent).
pub(crate) fn record_pr_task_refs(
    conn: &Connection,
    project_slug: &str,
    pr_number: u64,
    item_refs: &[String],
) -> BridgeResult<()> {
    let pr_number = i64::try_from(pr_number)
        .map_err(|_| BridgeError::InvalidInput("pr_number is out of range".to_string()))?;
    for item_ref in item_refs {
        let item_ref = item_ref.trim().to_ascii_lowercase();
        if item_ref.len() < MIN_ITEM_REF_LEN {
            continue;
        }
        conn.execute(
            "INSERT OR IGNORE INTO pr_task_refs (project_slug, pr_number, item_id)
             SELECT project_slug, ?2, id FROM work_items
             WHERE project_slug = ?1 AND substr(lower(id), 1, length(?3)) = ?3",
            params![project_slug.trim(), pr_number, item_ref],
        )
        .map_err(|err| map_sqlite_err("record pr task ref", &err))?;
    }
    Ok(())
}

pub(crate) fn set_goal_autonomy(
    conn: &mut Connection,
    goal_id: &str,
    patch: &UpdateGoalAutonomy,
) -> BridgeResult<Goal> {
    let id = require_non_empty("goal_id", goal_id)?.to_string();
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin set_goal_autonomy tx", &err))?;
    let existing =
        fetch_goal_raw(&tx, &id)?.ok_or_else(|| BridgeError::NotFound(format!("goal '{id}'")))?;
    let next = apply_goal_autonomy_patch(&existing.autonomy, patch)?;
    let crew_json = encode_json("goals.crew_json", &next.crew)?;
    tx.execute(
        "UPDATE goals
         SET autonomy_level = ?1,
             agent_edits = ?2,
             auto_drive = ?3,
             auto_merge = ?4,
             auto_resume_daily = ?5,
             max_concurrent_tasks = ?6,
             crew_json = ?7,
             updated_at = ?8
         WHERE id = ?9",
        params![
            next.autonomy_level.as_str(),
            bool_to_i64(next.agent_edits),
            bool_to_i64(next.auto_drive),
            bool_to_i64(next.auto_merge),
            bool_to_i64(next.auto_resume_daily),
            i64::from(next.max_concurrent_tasks),
            crew_json,
            now_rfc3339(),
            id,
        ],
    )
    .map_err(|err| map_sqlite_err("set goal autonomy", &err))?;
    let mut goal =
        fetch_goal_raw(&tx, &id)?.ok_or_else(|| BridgeError::NotFound(format!("goal '{id}'")))?;
    goal.links = list_goal_links(&tx, &id)?;
    attach_live_turn_usage(&tx, std::slice::from_mut(&mut goal))?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit set_goal_autonomy tx", &err))?;
    Ok(goal)
}

/// A scope is a goal's when its item was ever a goal task, its PR was ever tied to one, or its
/// thread was ever a goal's thread. An item tied to a goal's PR counts too, so the PR's own item
/// follows the PR. Channel scopes belong to no goal.
pub(crate) fn goal_scope_allows_agent_edits(
    conn: &Connection,
    project_slug: &str,
    scope_key: &str,
) -> BridgeResult<bool> {
    let Some((kind, id)) = scope_key.trim().split_once(':') else {
        return Ok(true);
    };
    let goal_ids = match kind {
        "item" => {
            "SELECT goal_id FROM goal_item_holds WHERE item_id = ?2
             UNION SELECT h.goal_id FROM pr_task_refs mine
             JOIN pr_task_refs peer
               ON peer.project_slug = mine.project_slug AND peer.pr_number = mine.pr_number
             JOIN goal_item_holds h ON h.item_id = peer.item_id
             WHERE mine.project_slug = ?1 AND mine.item_id = ?2"
        }
        "pr" => {
            "SELECT h.goal_id FROM pr_task_refs r
             JOIN goal_item_holds h ON h.item_id = r.item_id
             WHERE r.project_slug = ?1 AND r.pr_number = CAST(?2 AS INTEGER)"
        }
        "thread" => "SELECT goal_id FROM goal_thread_holds WHERE thread_id = ?2",
        _ => return Ok(true),
    };
    let sql = format!(
        "SELECT NOT EXISTS (
             SELECT 1 FROM goals
             WHERE project_slug = ?1 AND agent_edits = 0 AND id IN ({goal_ids})
         )"
    );
    conn.query_row(&sql, params![project_slug.trim(), id.trim()], |row| {
        row.get(0)
    })
    .map_err(|err| map_sqlite_err("query goal scope autonomy", &err))
}

/// Returns a goal that any task ever tied to this PR has ever belonged to and that has not opted
/// into auto-merge, preferring one that still exists. A deleted goal cannot opt in.
pub(crate) fn goal_holding_pr(
    conn: &Connection,
    project_slug: &str,
    pr_number: u64,
) -> BridgeResult<Option<String>> {
    let pr_number = i64::try_from(pr_number)
        .map_err(|_| BridgeError::InvalidInput("pr_number is out of range".to_string()))?;
    conn.query_row(
        "SELECT h.goal_id FROM pr_task_refs r
         JOIN goal_item_holds h ON h.item_id = r.item_id
         LEFT JOIN goals g ON g.id = h.goal_id
         WHERE r.project_slug = ?1 AND r.pr_number = ?2 AND COALESCE(g.auto_merge, 0) = 0
         ORDER BY (g.id IS NOT NULL) DESC, h.goal_id
         LIMIT 1",
        params![project_slug.trim(), pr_number],
        |row| row.get(0),
    )
    .optional()
    .map_err(|err| map_sqlite_err("query goal holding pr", &err))
}

pub(crate) fn list_goal_evidence(
    conn: &Connection,
    goal_id: &str,
    source: Option<GoalEvidenceSource>,
    limit: usize,
) -> BridgeResult<Vec<GoalEvidence>> {
    let goal_id = require_non_empty("goal_id", goal_id)?;
    let clamped = if limit == 0 {
        DEFAULT_GOAL_EVIDENCE_LIMIT
    } else {
        limit.min(MAX_GOAL_EVIDENCE_LIMIT)
    };
    let mut sql = format!("SELECT {EVIDENCE_COLUMNS} FROM goal_evidence WHERE goal_id = ?1");
    let mut args = vec![Value::Text(goal_id.to_string())];
    if let Some(src) = source {
        sql.push_str(" AND source = ?2");
        args.push(Value::Text(src.as_str().to_string()));
        sql.push_str(" ORDER BY created_at DESC, id DESC LIMIT ?3");
    } else {
        sql.push_str(" ORDER BY created_at DESC, id DESC LIMIT ?2");
    }
    args.push(Value::Integer(usize_to_i64("limit", clamped)?));
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|err| map_sqlite_err("prepare list_goal_evidence", &err))?;
    let rows = stmt
        .query_map(rusqlite::params_from_iter(args), |row| {
            Ok(row_to_evidence(row))
        })
        .map_err(|err| map_sqlite_err("query list_goal_evidence", &err))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|err| map_sqlite_err("read goal_evidence row", &err))??);
    }
    Ok(out)
}

pub(crate) fn verify_and_apply_hub_measurement(
    tx: &Connection,
    goal: &Goal,
    value: Option<f64>,
    verification_run_id: Option<&str>,
    supplied_sha: Option<&str>,
) -> BridgeResult<String> {
    if goal.kind != GoalKind::Numeric {
        return Err(BridgeError::InvalidInput(
            "hub_measured evidence is only valid for numeric goals".to_string(),
        ));
    }
    let measured = value.ok_or_else(|| {
        BridgeError::InvalidInput("hub_measured evidence requires a numeric 'value'".to_string())
    })?;
    let run_id = verification_run_id.ok_or_else(|| {
        BridgeError::InvalidInput(
            "hub_measured evidence requires a passing 'verification_run_id'".to_string(),
        )
    })?;
    let run_row: Option<(String, String, String, String)> = tx
        .query_row(
            "SELECT project_slug, sha, suite, state FROM verification_runs WHERE id = ?1",
            params![run_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()
        .map_err(|err| map_sqlite_err("query verification run for goal evidence", &err))?;
    let Some((run_project, run_sha, run_suite, run_state_raw)) = run_row else {
        return Err(BridgeError::NotFound(format!(
            "verification run '{run_id}'"
        )));
    };
    if !run_project.eq_ignore_ascii_case(&goal.project_slug) {
        return Err(BridgeError::InvalidInput(format!(
            "verification run '{run_id}' belongs to project '{run_project}', not '{}'",
            goal.project_slug
        )));
    }
    let run_state =
        parse_stored_enum::<VerificationState>("verification_runs.state", &run_state_raw)?;
    if run_state != VerificationState::Passed {
        return Err(BridgeError::InvalidInput(format!(
            "verification run '{run_id}' is '{run_state}', expected 'passed'"
        )));
    }
    if let Some(expected_suite) = goal.verify_suite.as_deref()
        && !run_suite.eq_ignore_ascii_case(expected_suite)
    {
        return Err(BridgeError::InvalidInput(format!(
            "verification run '{run_id}' is for suite '{run_suite}', expected '{expected_suite}'"
        )));
    }
    if let Some(sha) = supplied_sha
        && !sha.eq_ignore_ascii_case(&run_sha)
    {
        return Err(BridgeError::InvalidInput(format!(
            "commit_sha '{sha}' does not match verification run sha '{run_sha}'"
        )));
    }
    let should_seed_baseline = goal.baseline_value.is_none()
        && match (goal.direction, goal.target_value) {
            (Some(GoalDirection::Lower), Some(target)) => target < measured,
            (Some(GoalDirection::Higher), Some(target)) => target > measured,
            _ => true,
        };
    let next_baseline = if should_seed_baseline {
        Some(measured)
    } else {
        goal.baseline_value
    };
    let now = now_rfc3339();
    tx.execute(
        "UPDATE goals
         SET current_value = ?1,
             baseline_value = ?2,
             updated_at = ?3
         WHERE id = ?4",
        params![measured, next_baseline, now, goal.id],
    )
    .map_err(|err| map_sqlite_err("advance goal current_value", &err))?;
    Ok(run_sha)
}

pub(crate) fn record_goal_evidence(
    conn: &mut Connection,
    input: &RecordGoalEvidence,
) -> BridgeResult<(GoalEvidence, Goal)> {
    let goal_id = require_non_empty("goal_id", &input.goal_id)?.to_string();
    let recorded_by = require_non_empty("recorded_by", &input.recorded_by)?.to_string();
    let summary = validate_max_len(
        "summary",
        input.summary.trim(),
        MAX_GOAL_EVIDENCE_SUMMARY_CHARS,
    )?;
    if input.source == GoalEvidenceSource::Checklist {
        return Err(BridgeError::InvalidInput(
            "checklist evidence is recorded automatically when updating checklist items"
                .to_string(),
        ));
    }
    let value = input
        .value
        .map(|v| validate_finite_number("value", v))
        .transpose()?;
    let attachment_id = clean_opt_bounded("attachment_id", input.attachment_id.clone(), 128)?;
    let supplied_sha = match input.commit_sha.as_deref().map(str::trim) {
        Some(s) if !s.is_empty() => {
            let lower = s.to_ascii_lowercase();
            if !is_full_commit_sha(&lower) {
                return Err(BridgeError::InvalidInput(
                    "commit_sha must be a full 40-character commit SHA".to_string(),
                ));
            }
            Some(lower)
        }
        _ => None,
    };
    let verification_run_id = clean_opt_bounded(
        "verification_run_id",
        input.verification_run_id.clone(),
        128,
    )?;

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin record_goal_evidence tx", &err))?;
    let goal = fetch_goal_raw(&tx, &goal_id)?
        .ok_or_else(|| BridgeError::NotFound(format!("goal '{goal_id}'")))?;
    if let Some(ref att_id) = attachment_id {
        ensure_same_project_target(
            &tx,
            "attachments",
            "id",
            "attachment",
            att_id,
            &goal.project_slug,
        )?;
    }

    let resolved_sha = match input.source {
        GoalEvidenceSource::HubMeasured => Some(verify_and_apply_hub_measurement(
            &tx,
            &goal,
            value,
            verification_run_id.as_deref(),
            supplied_sha.as_deref(),
        )?),
        GoalEvidenceSource::Hypothesis => supplied_sha,
        GoalEvidenceSource::Checklist => unreachable!(),
    };

    let ev_id = Uuid::new_v4().to_string();
    let now = now_rfc3339();
    tx.execute(
        "INSERT INTO goal_evidence (
            id, goal_id, project_slug, source, value, verification_run_id,
            commit_sha, attachment_id, summary, recorded_by, created_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            ev_id,
            goal.id,
            goal.project_slug,
            input.source.as_str(),
            value,
            verification_run_id,
            resolved_sha,
            attachment_id,
            summary,
            recorded_by,
            now,
        ],
    )
    .map_err(|err| map_sqlite_err("insert goal_evidence", &err))?;

    let evidence = tx
        .query_row(
            &format!("SELECT {EVIDENCE_COLUMNS} FROM goal_evidence WHERE id = ?1"),
            params![ev_id],
            |row| Ok(row_to_evidence(row)),
        )
        .map_err(|err| map_sqlite_err("read inserted goal_evidence", &err))??;
    let mut updated_goal = fetch_goal_raw(&tx, &goal.id)?
        .ok_or_else(|| BridgeError::Storage("goal vanished after evidence insert".to_string()))?;
    updated_goal.links = list_goal_links(&tx, &goal.id)?;
    attach_live_turn_usage(&tx, std::slice::from_mut(&mut updated_goal))?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit record_goal_evidence tx", &err))?;
    Ok((evidence, updated_goal))
}
