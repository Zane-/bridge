//! Hub verification runs: one row per (project, sha, suite) execution.

use bridge_core::{
    BridgeError, BridgeResult, CreateVerificationRun, UpdateVerificationRun, VERIFY_LOG_TAIL_BYTES,
    VerificationFilter, VerificationRun, VerificationState, is_full_commit_sha, now_rfc3339,
    tail_utf8,
};
use rusqlite::{Connection, OptionalExtension, Row, params, types::Value};
use uuid::Uuid;

use crate::helpers::{
    decode_json, encode_json, i64_to_u64, map_sqlite_err, parse_stored_enum, require_non_empty,
    u64_to_i64, usize_to_i64,
};

const COLUMNS: &str = "id, project_slug, sha, suite, command_json, required, state, exit_code, \
     duration_ms, log_tail, requested_by, created_at, started_at, finished_at";

fn row_to_run(row: &Row<'_>) -> BridgeResult<VerificationRun> {
    let get_str = |idx: usize, name: &str| -> BridgeResult<String> {
        row.get(idx)
            .map_err(|err| map_sqlite_err(&format!("read verification_runs.{name}"), &err))
    };
    let get_opt_str = |idx: usize, name: &str| -> BridgeResult<Option<String>> {
        row.get(idx)
            .map_err(|err| map_sqlite_err(&format!("read verification_runs.{name}"), &err))
    };
    let get_opt_i64 = |idx: usize, name: &str| -> BridgeResult<Option<i64>> {
        row.get(idx)
            .map_err(|err| map_sqlite_err(&format!("read verification_runs.{name}"), &err))
    };
    let command_raw = get_str(4, "command_json")?;
    let required: i64 = row
        .get(5)
        .map_err(|err| map_sqlite_err("read verification_runs.required", &err))?;
    let state_raw = get_str(6, "state")?;
    let exit_code = get_opt_i64(7, "exit_code")?
        .map(|v| {
            i32::try_from(v).map_err(|_| {
                BridgeError::Storage(format!("verification_runs.exit_code out of range: {v}"))
            })
        })
        .transpose()?;
    let duration_ms = get_opt_i64(8, "duration_ms")?
        .map(|v| i64_to_u64("verification_runs.duration_ms", v))
        .transpose()?;
    Ok(VerificationRun {
        id: get_str(0, "id")?,
        project_slug: get_str(1, "project_slug")?,
        sha: get_str(2, "sha")?,
        suite: get_str(3, "suite")?,
        command: decode_json("verification_runs.command_json", &command_raw)?,
        required: required != 0,
        state: parse_stored_enum::<VerificationState>("verification_runs.state", &state_raw)?,
        exit_code,
        duration_ms,
        log_tail: get_str(9, "log_tail")?,
        requested_by: get_str(10, "requested_by")?,
        created_at: get_str(11, "created_at")?,
        started_at: get_opt_str(12, "started_at")?,
        finished_at: get_opt_str(13, "finished_at")?,
    })
}

pub(crate) fn get_verification_run(
    conn: &Connection,
    run_id: &str,
) -> BridgeResult<Option<VerificationRun>> {
    conn.query_row(
        &format!("SELECT {COLUMNS} FROM verification_runs WHERE id = ?1"),
        params![run_id.trim()],
        |row| Ok(row_to_run(row)),
    )
    .optional()
    .map_err(|err| map_sqlite_err("query verification_runs", &err))?
    .transpose()
}

pub(crate) fn create_verification_run(
    conn: &Connection,
    input: &CreateVerificationRun,
) -> BridgeResult<VerificationRun> {
    let project_slug = require_non_empty("project_slug", &input.project_slug)?.to_ascii_lowercase();
    let sha = input.sha.trim().to_ascii_lowercase();
    if !is_full_commit_sha(&sha) {
        return Err(BridgeError::InvalidInput(
            "sha must be a full 40-character commit SHA".to_string(),
        ));
    }
    let suite = require_non_empty("suite", &input.suite)?.to_string();
    if input.command.is_empty() {
        return Err(BridgeError::InvalidInput(
            "command must not be empty".to_string(),
        ));
    }
    let requested_by = require_non_empty("requested_by", &input.requested_by)?.to_string();
    let id = Uuid::new_v4().to_string();
    let now = now_rfc3339();
    conn.execute(
        "INSERT INTO verification_runs (
            id, project_slug, sha, suite, command_json, required, state, log_tail,
            requested_by, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'queued', '', ?7, ?8)",
        params![
            id,
            project_slug,
            sha,
            suite,
            encode_json("verification_runs.command_json", &input.command)?,
            i64::from(input.required),
            requested_by,
            now,
        ],
    )
    .map_err(|err| map_sqlite_err("insert verification_runs", &err))?;
    get_verification_run(conn, &id)?
        .ok_or_else(|| BridgeError::Storage("verification run vanished after insert".to_string()))
}

pub(crate) fn update_verification_run(
    conn: &Connection,
    run_id: &str,
    update: &UpdateVerificationRun,
) -> BridgeResult<VerificationRun> {
    let current = get_verification_run(conn, run_id)?
        .ok_or_else(|| BridgeError::NotFound(format!("verification run {run_id}")))?;
    if current.state.is_terminal() {
        return Err(BridgeError::Conflict(format!(
            "verification run {} is already {}",
            current.id, current.state
        )));
    }
    let now = now_rfc3339();
    let started_at = match (current.started_at.as_ref(), update.state) {
        (Some(started), _) => Some(started.clone()),
        (None, VerificationState::Queued) => None,
        (None, _) => Some(now.clone()),
    };
    let finished_at = update.state.is_terminal().then(|| now.clone());
    let log_tail = update.log_tail.as_deref().map_or_else(
        || current.log_tail.clone(),
        // Mask anything credential-shaped a suite printed before it is stored or broadcast.
        |text| {
            tail_utf8(
                &bridge_core::runs::redact_secrets(text),
                VERIFY_LOG_TAIL_BYTES,
            )
        },
    );
    let duration = update
        .duration_ms
        .map(|ms| u64_to_i64("duration_ms", ms))
        .transpose()?;
    conn.execute(
        "UPDATE verification_runs SET state = ?2, exit_code = ?3, duration_ms = ?4,
            log_tail = ?5, started_at = ?6, finished_at = ?7
         WHERE id = ?1",
        params![
            current.id,
            update.state.as_str(),
            update.exit_code,
            duration,
            log_tail,
            started_at,
            finished_at,
        ],
    )
    .map_err(|err| map_sqlite_err("update verification_runs", &err))?;
    get_verification_run(conn, &current.id)?
        .ok_or_else(|| BridgeError::Storage("verification run vanished after update".to_string()))
}

pub(crate) fn list_verification_runs(
    conn: &Connection,
    filter: &VerificationFilter,
) -> BridgeResult<Vec<VerificationRun>> {
    let mut sql = format!("SELECT {COLUMNS} FROM verification_runs WHERE 1 = 1");
    let mut values: Vec<Value> = Vec::new();
    let clauses = [
        (
            " AND project_slug = ?",
            filter.project_slug.as_deref().map(str::to_ascii_lowercase),
        ),
        (
            " AND sha = ?",
            filter.sha.as_deref().map(str::to_ascii_lowercase),
        ),
        (" AND suite = ?", filter.suite.clone()),
    ];
    for (clause, value) in clauses {
        if let Some(value) = value
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
        {
            values.push(Value::Text(value));
            sql.push_str(clause);
            sql.push_str(&values.len().to_string());
        }
    }
    let limit = filter.limit.unwrap_or(50).clamp(1, 200);
    values.push(Value::Integer(usize_to_i64("limit", limit)?));
    sql.push_str(" ORDER BY created_at DESC, rowid DESC LIMIT ?");
    sql.push_str(&values.len().to_string());
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|err| map_sqlite_err("prepare list_verification_runs", &err))?;
    let rows = stmt
        .query_map(rusqlite::params_from_iter(values), |row| {
            Ok(row_to_run(row))
        })
        .map_err(|err| map_sqlite_err("query list_verification_runs", &err))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|err| map_sqlite_err("read verification run row", &err))??);
    }
    Ok(out)
}

/// Marks every non-terminal run as `error` with `reason` appended to its log tail.
pub(crate) fn fail_stale_verification_runs(conn: &Connection, reason: &str) -> BridgeResult<usize> {
    let now = now_rfc3339();
    conn.execute(
        "UPDATE verification_runs
            SET state = 'error', finished_at = ?1,
                log_tail = CASE WHEN log_tail = '' THEN ?2 ELSE log_tail || char(10) || ?2 END
          WHERE state IN ('queued', 'running')",
        params![now, reason],
    )
    .map_err(|err| map_sqlite_err("fail stale verification_runs", &err))
}
