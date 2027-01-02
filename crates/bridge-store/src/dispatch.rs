//! Persistent SQLite operations for auto-routing session routes, pause control, and record-first
//! dispatch claims.

use bridge_core::{
    AgentDispatchSettings, AgentRole, BridgeError, BridgeResult, BuildPriority, ClaimDispatch,
    ClaimDispatchOutcome, CompleteDispatchRun, DispatchControl, DispatchRouteFilter, DispatchRun,
    DispatchRunState, GOAL_BUDGET_CLAIM_REASON, MEMBER_LIMIT_CLAIM_REASON, MessageSource, Origin,
    PermissionProfile, PostMessage, ProjectDispatchSettings, ProjectDispatchSettingsPatch,
    RunEvent, SessionRoute, SessionState, SubagentTask, TALK_ONLY_CLAIM_REASON,
    UpdateDispatchRunWorkspace, UsageLimit, UsdCost, WORK_BUSY_CLAIM_REASON, now_rfc3339,
};
use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params, params_from_iter};
use uuid::Uuid;

use crate::claim_guards;
use crate::helpers::{
    decode_json, encode_json, map_sqlite_err, parse_stored_enum, require_non_empty, usize_to_i64,
};

const ROUTE_COLUMNS: &str = "
    id, agent_id, project_slug, scope_key, reply_channel, runtime, session_id, cwd,
    worktree_branch, state, permission_profile, turn_count, consecutive_agent_turns,
    last_dispatched_seq, last_error, created_at, updated_at, reset_at
";

pub(crate) const RUN_COLUMNS: &str = "
    id, route_id, agent_id, project_slug, scope_key, trigger_seq, trigger_source,
    trigger_author_id, trigger_author_role, state, worker_id, summary, error,
    started_at, finished_at, reply_channel, permission_profile, runtime, streams_events,
    reply_message_seq, input_tokens, output_tokens, cache_read_tokens, turn_cost_micros,
    duration_ms, event_count, cancel_requested_at, cancel_requested_by, worktree_branch,
    origin_json, last_event_at
";

fn row_to_route(row: &Row<'_>) -> BridgeResult<SessionRoute> {
    let state_raw: String = row
        .get(9)
        .map_err(|err| map_sqlite_err("read session_routes.state", &err))?;
    let profile_raw: String = row
        .get(10)
        .map_err(|err| map_sqlite_err("read session_routes.permission_profile", &err))?;
    Ok(SessionRoute {
        id: row
            .get(0)
            .map_err(|err| map_sqlite_err("read session_routes.id", &err))?,
        agent_id: row
            .get(1)
            .map_err(|err| map_sqlite_err("read session_routes.agent_id", &err))?,
        project_slug: row
            .get(2)
            .map_err(|err| map_sqlite_err("read session_routes.project_slug", &err))?,
        scope_key: row
            .get(3)
            .map_err(|err| map_sqlite_err("read session_routes.scope_key", &err))?,
        reply_channel: row
            .get(4)
            .map_err(|err| map_sqlite_err("read session_routes.reply_channel", &err))?,
        runtime: row
            .get(5)
            .map_err(|err| map_sqlite_err("read session_routes.runtime", &err))?,
        session_id: row
            .get(6)
            .map_err(|err| map_sqlite_err("read session_routes.session_id", &err))?,
        cwd: row
            .get(7)
            .map_err(|err| map_sqlite_err("read session_routes.cwd", &err))?,
        worktree_branch: row
            .get(8)
            .map_err(|err| map_sqlite_err("read session_routes.worktree_branch", &err))?,
        state: parse_stored_enum::<SessionState>("session_routes.state", &state_raw)?,
        permission_profile: parse_stored_enum::<PermissionProfile>(
            "session_routes.permission_profile",
            &profile_raw,
        )?,
        turn_count: row
            .get(11)
            .map_err(|err| map_sqlite_err("read session_routes.turn_count", &err))?,
        consecutive_agent_turns: row
            .get(12)
            .map_err(|err| map_sqlite_err("read session_routes.consecutive_agent_turns", &err))?,
        last_dispatched_seq: row
            .get(13)
            .map_err(|err| map_sqlite_err("read session_routes.last_dispatched_seq", &err))?,
        last_error: row
            .get(14)
            .map_err(|err| map_sqlite_err("read session_routes.last_error", &err))?,
        created_at: row
            .get(15)
            .map_err(|err| map_sqlite_err("read session_routes.created_at", &err))?,
        updated_at: row
            .get(16)
            .map_err(|err| map_sqlite_err("read session_routes.updated_at", &err))?,
        reset_at: row
            .get(17)
            .map_err(|err| map_sqlite_err("read session_routes.reset_at", &err))?,
    })
}

pub(crate) fn row_to_run(row: &Row<'_>) -> BridgeResult<DispatchRun> {
    let base = row_to_run_base(row)?;
    let col = |name: &str, err: &rusqlite::Error| {
        map_sqlite_err(&format!("read dispatch_runs.{name}"), err)
    };
    let profile_raw: String = row.get(16).map_err(|e| col("permission_profile", &e))?;
    let streams: i64 = row.get(18).map_err(|e| col("streams_events", &e))?;
    let cost: Option<i64> = row.get(23).map_err(|e| col("cost_micros", &e))?;
    Ok(DispatchRun {
        reply_channel: row.get(15).map_err(|e| col("reply_channel", &e))?,
        permission_profile: parse_stored_enum::<PermissionProfile>(
            "dispatch_runs.permission_profile",
            &profile_raw,
        )?,
        runtime: row.get(17).map_err(|e| col("runtime", &e))?,
        streams_events: streams != 0,
        reply_message_seq: row.get(19).map_err(|e| col("reply_message_seq", &e))?,
        input_tokens: row.get(20).map_err(|e| col("input_tokens", &e))?,
        output_tokens: row.get(21).map_err(|e| col("output_tokens", &e))?,
        cache_read_tokens: row.get(22).map_err(|e| col("cache_read_tokens", &e))?,
        cost_usd: cost.map(UsdCost),
        duration_ms: row.get(24).map_err(|e| col("duration_ms", &e))?,
        event_count: row.get(25).map_err(|e| col("event_count", &e))?,
        cancel_requested_at: row.get(26).map_err(|e| col("cancel_requested_at", &e))?,
        cancel_requested_by: row.get(27).map_err(|e| col("cancel_requested_by", &e))?,
        worktree_branch: row.get(28).map_err(|e| col("worktree_branch", &e))?,
        origin: crate::origin::decode(row.get(29).map_err(|e| col("origin_json", &e))?)?,
        last_event_at: row.get(30).map_err(|e| col("last_event_at", &e))?,
        ..base
    })
}

fn row_to_run_base(row: &Row<'_>) -> BridgeResult<DispatchRun> {
    let source_raw: String = row
        .get(6)
        .map_err(|err| map_sqlite_err("read dispatch_runs.trigger_source", &err))?;
    let role_raw: Option<String> = row
        .get(8)
        .map_err(|err| map_sqlite_err("read dispatch_runs.trigger_author_role", &err))?;
    let state_raw: String = row
        .get(9)
        .map_err(|err| map_sqlite_err("read dispatch_runs.state", &err))?;
    Ok(DispatchRun {
        id: row
            .get(0)
            .map_err(|err| map_sqlite_err("read dispatch_runs.id", &err))?,
        route_id: row
            .get(1)
            .map_err(|err| map_sqlite_err("read dispatch_runs.route_id", &err))?,
        agent_id: row
            .get(2)
            .map_err(|err| map_sqlite_err("read dispatch_runs.agent_id", &err))?,
        project_slug: row
            .get(3)
            .map_err(|err| map_sqlite_err("read dispatch_runs.project_slug", &err))?,
        scope_key: row
            .get(4)
            .map_err(|err| map_sqlite_err("read dispatch_runs.scope_key", &err))?,
        trigger_seq: row
            .get(5)
            .map_err(|err| map_sqlite_err("read dispatch_runs.trigger_seq", &err))?,
        trigger_source: parse_stored_enum::<MessageSource>(
            "dispatch_runs.trigger_source",
            &source_raw,
        )?,
        trigger_author_id: row
            .get(7)
            .map_err(|err| map_sqlite_err("read dispatch_runs.trigger_author_id", &err))?,
        trigger_author_role: role_raw
            .as_deref()
            .map(|r| parse_stored_enum::<AgentRole>("dispatch_runs.trigger_author_role", r))
            .transpose()?,
        state: parse_stored_enum::<DispatchRunState>("dispatch_runs.state", &state_raw)?,
        worker_id: row
            .get(10)
            .map_err(|err| map_sqlite_err("read dispatch_runs.worker_id", &err))?,
        summary: row
            .get(11)
            .map_err(|err| map_sqlite_err("read dispatch_runs.summary", &err))?,
        error: row
            .get(12)
            .map_err(|err| map_sqlite_err("read dispatch_runs.error", &err))?,
        started_at: row
            .get(13)
            .map_err(|err| map_sqlite_err("read dispatch_runs.started_at", &err))?,
        finished_at: row
            .get(14)
            .map_err(|err| map_sqlite_err("read dispatch_runs.finished_at", &err))?,
        reply_channel: String::new(),
        worktree_branch: None,
        origin: None,
        permission_profile: PermissionProfile::default(),
        runtime: String::new(),
        streams_events: false,
        reply_message_seq: None,
        input_tokens: None,
        output_tokens: None,
        cache_read_tokens: None,
        cost_usd: None,
        duration_ms: None,
        event_count: 0,
        last_event_at: None,
        cancel_requested_at: None,
        cancel_requested_by: None,
    })
}

fn fetch_route_by_id(conn: &Connection, id: &str) -> BridgeResult<Option<SessionRoute>> {
    let sql = format!("SELECT {ROUTE_COLUMNS} FROM session_routes WHERE id = ?1");
    conn.query_row(&sql, params![id], |row| Ok(row_to_route(row)))
        .optional()
        .map_err(|err| map_sqlite_err("query session_route by id", &err))?
        .transpose()
}

fn fetch_route_by_key(
    conn: &Connection,
    agent_id: &str,
    project_slug: &str,
    scope_key: &str,
) -> BridgeResult<Option<SessionRoute>> {
    let sql = format!(
        "SELECT {ROUTE_COLUMNS} FROM session_routes
         WHERE agent_id = ?1 AND project_slug = ?2 AND scope_key = ?3"
    );
    conn.query_row(&sql, params![agent_id, project_slug, scope_key], |row| {
        Ok(row_to_route(row))
    })
    .optional()
    .map_err(|err| map_sqlite_err("query session_route by key", &err))?
    .transpose()
}

pub(crate) fn get_dispatch_control(conn: &Connection) -> BridgeResult<DispatchControl> {
    let row = conn
        .query_row(
            "SELECT paused, updated_at, updated_by, cursor_seq FROM dispatch_control WHERE id = 1",
            [],
            |row| {
                Ok(DispatchControl {
                    paused: row.get::<_, i64>(0)? != 0,
                    updated_at: row.get(1)?,
                    updated_by: row.get(2)?,
                    cursor_seq: row.get(3)?,
                })
            },
        )
        .optional()
        .map_err(|err| map_sqlite_err("query dispatch_control", &err))?;
    Ok(row.unwrap_or_else(|| DispatchControl {
        paused: false,
        updated_at: now_rfc3339(),
        updated_by: None,
        cursor_seq: None,
    }))
}

pub(crate) fn set_dispatch_paused(
    conn: &mut Connection,
    paused: bool,
    updated_by: &str,
) -> BridgeResult<DispatchControl> {
    let actor = require_non_empty("updated_by", updated_by)?.to_string();
    let now = now_rfc3339();
    conn.execute(
        "INSERT INTO dispatch_control (id, paused, updated_at, updated_by, cursor_seq)
         VALUES (1, ?1, ?2, ?3, NULL)
         ON CONFLICT(id) DO UPDATE SET
            paused = excluded.paused,
            updated_at = excluded.updated_at,
            updated_by = excluded.updated_by",
        params![i64::from(paused), now, actor],
    )
    .map_err(|err| map_sqlite_err("upsert dispatch_control", &err))?;
    get_dispatch_control(conn)
}

pub(crate) fn set_dispatch_cursor(
    conn: &mut Connection,
    cursor_seq: i64,
) -> BridgeResult<DispatchControl> {
    if cursor_seq < 0 {
        return Err(BridgeError::InvalidInput(
            "cursor_seq must be non-negative".to_string(),
        ));
    }
    let now = now_rfc3339();
    conn.execute(
        "INSERT INTO dispatch_control (id, paused, updated_at, updated_by, cursor_seq)
         VALUES (1, 0, ?1, NULL, ?2)
         ON CONFLICT(id) DO UPDATE SET
            cursor_seq = excluded.cursor_seq",
        params![now, cursor_seq],
    )
    .map_err(|err| map_sqlite_err("upsert dispatch_control cursor", &err))?;
    get_dispatch_control(conn)
}

pub(crate) fn get_runner_cursor(conn: &Connection, agent_id: &str) -> BridgeResult<Option<i64>> {
    conn.query_row(
        "SELECT cursor_seq FROM runner_cursors WHERE agent_id = ?1",
        params![agent_id],
        |row| row.get(0),
    )
    .optional()
    .map_err(|err| map_sqlite_err("query runner cursor", &err))
}

pub(crate) fn set_runner_cursor(
    conn: &Connection,
    agent_id: &str,
    cursor_seq: i64,
) -> BridgeResult<()> {
    let agent_id = require_non_empty("agent_id", agent_id)?;
    if cursor_seq < 0 {
        return Err(BridgeError::InvalidInput(
            "cursor_seq must be non-negative".to_string(),
        ));
    }
    conn.execute(
        "INSERT INTO runner_cursors (agent_id, cursor_seq) VALUES (?1, ?2)
         ON CONFLICT(agent_id) DO UPDATE SET cursor_seq = excluded.cursor_seq",
        params![agent_id, cursor_seq],
    )
    .map_err(|err| map_sqlite_err("upsert runner cursor", &err))?;
    Ok(())
}

fn row_to_agent_settings(row: &Row<'_>) -> BridgeResult<AgentDispatchSettings> {
    let enabled_raw: Option<i64> = row
        .get(1)
        .map_err(|err| map_sqlite_err("read dispatch_agent_settings.enabled", &err))?;
    let profile_raw: Option<String> = row
        .get(2)
        .map_err(|err| map_sqlite_err("read dispatch_agent_settings.permission_profile", &err))?;
    let permission_profile = profile_raw
        .as_deref()
        .map(|raw| {
            parse_stored_enum::<PermissionProfile>(
                "dispatch_agent_settings.permission_profile",
                raw,
            )
        })
        .transpose()?;
    let max_conc_raw: Option<i64> = row
        .get(3)
        .map_err(|err| map_sqlite_err("read dispatch_agent_settings.max_concurrent", &err))?;
    let daily_raw: Option<i64> = row
        .get(4)
        .map_err(|err| map_sqlite_err("read dispatch_agent_settings.daily_turn_cap", &err))?;
    let timeout_raw: Option<i64> = row
        .get(5)
        .map_err(|err| map_sqlite_err("read dispatch_agent_settings.turn_timeout_secs", &err))?;
    let bounces_raw: Option<i64> = row
        .get(6)
        .map_err(|err| map_sqlite_err("read dispatch_agent_settings.max_agent_bounces", &err))?;
    let rotate_raw: Option<i64> = row
        .get(7)
        .map_err(|err| map_sqlite_err("read dispatch_agent_settings.rotate_after_turns", &err))?;
    let projects_raw: Option<String> = row.get(8).map_err(|err| {
        map_sqlite_err("read dispatch_agent_settings.allowed_projects_json", &err)
    })?;

    let allowed_projects = projects_raw
        .as_deref()
        .map(|raw| decode_json::<Vec<String>>("dispatch_agent_settings.allowed_projects_json", raw))
        .transpose()?;

    Ok(AgentDispatchSettings {
        agent_id: row
            .get(0)
            .map_err(|err| map_sqlite_err("read dispatch_agent_settings.agent_id", &err))?,
        enabled: enabled_raw.map(|v| v != 0),
        permission_profile,
        max_concurrent: max_conc_raw.and_then(|v| usize::try_from(v).ok()),
        daily_turn_cap: daily_raw.and_then(|v| u64::try_from(v).ok()),
        turn_timeout_secs: timeout_raw.and_then(|v| u64::try_from(v).ok()),
        max_agent_bounces: bounces_raw,
        rotate_after_turns: rotate_raw,
        allowed_projects,
        updated_at: row
            .get(9)
            .map_err(|err| map_sqlite_err("read dispatch_agent_settings.updated_at", &err))?,
        updated_by: row
            .get(10)
            .map_err(|err| map_sqlite_err("read dispatch_agent_settings.updated_by", &err))?,
    })
}

pub(crate) fn list_agent_dispatch_settings(
    conn: &Connection,
) -> BridgeResult<Vec<AgentDispatchSettings>> {
    let mut stmt = conn
        .prepare(
            "SELECT agent_id, enabled, permission_profile, max_concurrent, daily_turn_cap,
                    turn_timeout_secs, max_agent_bounces, rotate_after_turns,
                    allowed_projects_json, updated_at, updated_by
             FROM dispatch_agent_settings
             ORDER BY agent_id ASC",
        )
        .map_err(|err| map_sqlite_err("prepare list_agent_dispatch_settings", &err))?;
    let rows = stmt
        .query_map([], |row| Ok(row_to_agent_settings(row)))
        .map_err(|err| map_sqlite_err("query list_agent_dispatch_settings", &err))?;
    let mut out = Vec::new();
    for row in rows {
        let item = row.map_err(|err| map_sqlite_err("read agent settings row", &err))??;
        out.push(item);
    }
    Ok(out)
}

fn validate_agent_dispatch_settings(settings: &AgentDispatchSettings) -> BridgeResult<()> {
    if let Some(mc) = settings.max_concurrent
        && mc > 64
    {
        return Err(BridgeError::InvalidInput(
            "max_concurrent must be 0 (unlimited) or at most 64".to_string(),
        ));
    }
    if let Some(cap) = settings.daily_turn_cap
        && cap > 10_000
    {
        return Err(BridgeError::InvalidInput(
            "daily_turn_cap must be 0 (unlimited) or at most 10000".to_string(),
        ));
    }
    if let Some(secs) = settings.turn_timeout_secs
        && secs != 0
        && !(30..=7_200).contains(&secs)
    {
        return Err(BridgeError::InvalidInput(
            "turn_timeout_secs must be 0 (unlimited) or between 30 and 7200".to_string(),
        ));
    }
    if let Some(bounces) = settings.max_agent_bounces
        && !(0..=100).contains(&bounces)
    {
        return Err(BridgeError::InvalidInput(
            "max_agent_bounces must be 0 (unlimited) or between 1 and 100".to_string(),
        ));
    }
    if let Some(rot) = settings.rotate_after_turns
        && !(1..=500).contains(&rot)
    {
        return Err(BridgeError::InvalidInput(
            "rotate_after_turns must be between 1 and 500".to_string(),
        ));
    }
    Ok(())
}

fn merge_agent_dispatch_settings(
    agent_id: String,
    patch: AgentDispatchSettings,
    existing: Option<AgentDispatchSettings>,
    actor: String,
) -> AgentDispatchSettings {
    let normalized_projects = patch.allowed_projects.map(|list| {
        let mut set = std::collections::BTreeSet::new();
        for slug in list {
            let trimmed = slug.trim().to_ascii_lowercase();
            if !trimmed.is_empty() {
                set.insert(trimmed);
            }
        }
        set.into_iter().collect::<Vec<_>>()
    });

    AgentDispatchSettings {
        agent_id: existing.as_ref().map_or(agent_id, |e| e.agent_id.clone()),
        enabled: patch.enabled.or(existing.as_ref().and_then(|e| e.enabled)),
        permission_profile: patch
            .permission_profile
            .or(existing.as_ref().and_then(|e| e.permission_profile)),
        max_concurrent: patch
            .max_concurrent
            .or(existing.as_ref().and_then(|e| e.max_concurrent)),
        daily_turn_cap: patch
            .daily_turn_cap
            .or(existing.as_ref().and_then(|e| e.daily_turn_cap)),
        turn_timeout_secs: patch
            .turn_timeout_secs
            .or(existing.as_ref().and_then(|e| e.turn_timeout_secs)),
        max_agent_bounces: patch
            .max_agent_bounces
            .or(existing.as_ref().and_then(|e| e.max_agent_bounces)),
        rotate_after_turns: patch
            .rotate_after_turns
            .or(existing.as_ref().and_then(|e| e.rotate_after_turns)),
        allowed_projects: normalized_projects.or_else(|| existing.and_then(|e| e.allowed_projects)),
        updated_at: Some(now_rfc3339()),
        updated_by: Some(actor),
    }
}

pub(crate) fn upsert_agent_dispatch_settings(
    conn: &mut Connection,
    patch: AgentDispatchSettings,
    updated_by: &str,
) -> BridgeResult<AgentDispatchSettings> {
    let agent_id = require_non_empty("agent_id", &patch.agent_id)?.to_string();
    let actor = require_non_empty("updated_by", updated_by)?.to_string();
    validate_agent_dispatch_settings(&patch)?;

    let existing = conn
        .query_row(
            "SELECT agent_id, enabled, permission_profile, max_concurrent, daily_turn_cap,
                    turn_timeout_secs, max_agent_bounces, rotate_after_turns,
                    allowed_projects_json, updated_at, updated_by
             FROM dispatch_agent_settings
             WHERE LOWER(agent_id) = LOWER(?1)",
            params![&agent_id],
            |row| Ok(row_to_agent_settings(row)),
        )
        .optional()
        .map_err(|err| map_sqlite_err("query existing dispatch_agent_settings", &err))?
        .transpose()?;

    let merged = merge_agent_dispatch_settings(agent_id, patch, existing, actor);

    let projects_json = merged
        .allowed_projects
        .as_ref()
        .map(|list| encode_json("dispatch_agent_settings.allowed_projects_json", list))
        .transpose()?;
    let max_conc_i64 = merged
        .max_concurrent
        .map(|v| usize_to_i64("max_concurrent", v))
        .transpose()?;
    let daily_i64 = merged
        .daily_turn_cap
        .map(|v| {
            i64::try_from(v)
                .map_err(|_| BridgeError::InvalidInput("daily_turn_cap overflow".to_string()))
        })
        .transpose()?;
    let timeout_i64 = merged
        .turn_timeout_secs
        .map(|v| {
            i64::try_from(v)
                .map_err(|_| BridgeError::InvalidInput("turn_timeout_secs overflow".to_string()))
        })
        .transpose()?;

    conn.execute(
        "INSERT INTO dispatch_agent_settings (
            agent_id, enabled, permission_profile, max_concurrent, daily_turn_cap,
            turn_timeout_secs, max_agent_bounces, rotate_after_turns,
            allowed_projects_json, updated_at, updated_by
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
         ON CONFLICT(agent_id) DO UPDATE SET
            enabled = excluded.enabled,
            permission_profile = excluded.permission_profile,
            max_concurrent = excluded.max_concurrent,
            daily_turn_cap = excluded.daily_turn_cap,
            turn_timeout_secs = excluded.turn_timeout_secs,
            max_agent_bounces = excluded.max_agent_bounces,
            rotate_after_turns = excluded.rotate_after_turns,
            allowed_projects_json = excluded.allowed_projects_json,
            updated_at = excluded.updated_at,
            updated_by = excluded.updated_by",
        params![
            merged.agent_id,
            merged.enabled.map(i64::from),
            merged.permission_profile.map(PermissionProfile::as_str),
            max_conc_i64,
            daily_i64,
            timeout_i64,
            merged.max_agent_bounces,
            merged.rotate_after_turns,
            projects_json,
            merged.updated_at.as_deref().unwrap_or(""),
            merged.updated_by.as_deref(),
        ],
    )
    .map_err(|err| map_sqlite_err("upsert dispatch_agent_settings", &err))?;

    Ok(merged)
}

const PROJECT_SETTINGS_COLUMNS: &str = "
    project_slug, enabled, allow_agent_worktree_edit, max_permission_profile,
    allowed_agents_json, lead_agent, updated_at, updated_by, auto_merge, verify_suites_json,
    model_overrides_json, task_sync_json, toolchains_json, allowed_commands_json,
    build_priority, daily_stall_wakeup_cap
";

fn read_json_col<T: serde::de::DeserializeOwned>(
    row: &Row<'_>,
    idx: usize,
    col: &str,
) -> BridgeResult<Option<T>> {
    let raw: Option<String> = row
        .get(idx)
        .map_err(|err| map_sqlite_err(&format!("read dispatch_project_settings.{col}"), &err))?;
    raw.as_deref()
        .map(|json| decode_json::<T>(&format!("dispatch_project_settings.{col}"), json))
        .transpose()
}

fn row_to_project_settings(row: &Row<'_>) -> BridgeResult<ProjectDispatchSettings> {
    let read_i64 = |idx: usize, col: &str| -> BridgeResult<Option<i64>> {
        row.get(idx)
            .map_err(|err| map_sqlite_err(&format!("read dispatch_project_settings.{col}"), &err))
    };
    let read_opt_str = |idx: usize, col: &str| -> BridgeResult<Option<String>> {
        row.get(idx)
            .map_err(|err| map_sqlite_err(&format!("read dispatch_project_settings.{col}"), &err))
    };
    let max_permission_profile = read_opt_str(3, "max_permission_profile")?
        .as_deref()
        .map(|raw| {
            parse_stored_enum::<PermissionProfile>(
                "dispatch_project_settings.max_permission_profile",
                raw,
            )
        })
        .transpose()?;
    let build_priority = read_opt_str(14, "build_priority")?
        .as_deref()
        .map(|raw| {
            parse_stored_enum::<BuildPriority>("dispatch_project_settings.build_priority", raw)
        })
        .transpose()?;
    let daily_stall_wakeup_cap =
        read_i64(15, "daily_stall_wakeup_cap")?.and_then(|v| u32::try_from(v).ok());
    Ok(ProjectDispatchSettings {
        project_slug: row
            .get(0)
            .map_err(|err| map_sqlite_err("read dispatch_project_settings.project_slug", &err))?,
        enabled: read_i64(1, "enabled")?.map(|v| v != 0),
        allow_agent_worktree_edit: read_i64(2, "allow_agent_worktree_edit")?.map(|v| v != 0),
        max_permission_profile,
        allowed_agents: read_json_col(row, 4, "allowed_agents_json")?,
        lead_agent: read_opt_str(5, "lead_agent")?,
        updated_at: read_opt_str(6, "updated_at")?,
        updated_by: read_opt_str(7, "updated_by")?,
        auto_merge: read_i64(8, "auto_merge")?.map(|v| v != 0),
        verify_suites: read_json_col(row, 9, "verify_suites_json")?,
        model_overrides: read_json_col(row, 10, "model_overrides_json")?,
        task_sync: read_json_col(row, 11, "task_sync_json")?,
        toolchains: read_json_col(row, 12, "toolchains_json")?,
        allowed_commands: read_json_col(row, 13, "allowed_commands_json")?,
        build_priority,
        daily_stall_wakeup_cap,
        local: None,
    })
}

pub(crate) fn list_project_dispatch_settings(
    conn: &Connection,
) -> BridgeResult<Vec<ProjectDispatchSettings>> {
    let mut stmt = conn
        .prepare(&format!(
            "SELECT {PROJECT_SETTINGS_COLUMNS} FROM dispatch_project_settings
             ORDER BY project_slug ASC"
        ))
        .map_err(|err| map_sqlite_err("prepare list_project_dispatch_settings", &err))?;
    let rows = stmt
        .query_map([], |row| Ok(row_to_project_settings(row)))
        .map_err(|err| map_sqlite_err("query list_project_dispatch_settings", &err))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|err| map_sqlite_err("read project settings row", &err))??);
    }
    Ok(out)
}

fn is_valid_agent_handle(handle: &str) -> bool {
    !handle.is_empty()
        && handle.len() <= 64
        && handle
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
}

/// Normalizes and validates a full per-project settings row: lowercase/dedupes agent handles,
/// treats a blank `lead_agent` as unset, and requires the lead to be in `allowed_agents` when
/// both are set.
fn normalize_project_dispatch_settings(
    mut settings: ProjectDispatchSettings,
) -> BridgeResult<ProjectDispatchSettings> {
    settings.project_slug =
        require_non_empty("project_slug", &settings.project_slug)?.to_ascii_lowercase();
    if let Some(list) = settings.allowed_agents.take() {
        let mut set = std::collections::BTreeSet::new();
        for raw in list {
            let handle = raw.trim().trim_start_matches('@').to_ascii_lowercase();
            if handle.is_empty() {
                continue;
            }
            if !is_valid_agent_handle(&handle) {
                return Err(BridgeError::InvalidInput(format!(
                    "allowed_agents contains an invalid agent handle: {handle:?}"
                )));
            }
            set.insert(handle);
        }
        if set.len() > 64 {
            return Err(BridgeError::InvalidInput(
                "allowed_agents may list at most 64 agents".to_string(),
            ));
        }
        settings.allowed_agents = Some(set.into_iter().collect());
    }
    settings.lead_agent = settings
        .lead_agent
        .map(|raw| raw.trim().trim_start_matches('@').to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    if let Some(lead) = settings.lead_agent.as_deref() {
        if !is_valid_agent_handle(lead) {
            return Err(BridgeError::InvalidInput(format!(
                "lead_agent is not a valid agent handle: {lead:?}"
            )));
        }
        if let Some(allowed) = settings.allowed_agents.as_ref()
            && !allowed.iter().any(|a| a == lead)
        {
            return Err(BridgeError::InvalidInput(format!(
                "lead_agent {lead:?} must be one of allowed_agents"
            )));
        }
    }
    if let Some(suites) = settings.verify_suites.take() {
        settings.verify_suites = if suites.is_empty() {
            None
        } else {
            Some(bridge_core::normalize_verify_suites(suites)?)
        };
    }
    if let Some(config) = settings.task_sync.as_ref() {
        config.validate()?;
    }
    if let Some(overrides) = settings.model_overrides.take() {
        let normalized = bridge_core::normalize_model_overrides(overrides)?;
        settings.model_overrides = if normalized.is_empty() {
            None
        } else {
            Some(normalized)
        };
    }
    if let Some(toolchains) = settings.toolchains.take() {
        settings.toolchains = Some(bridge_core::normalize_toolchains(toolchains));
    }
    if let Some(commands) = settings.allowed_commands.take() {
        let normalized = bridge_core::normalize_allowed_commands(commands)?;
        settings.allowed_commands = if normalized.is_empty() {
            None
        } else {
            Some(normalized)
        };
    }
    if let Some(cap) = settings.daily_stall_wakeup_cap
        && cap > bridge_core::MAX_DAILY_STALL_WAKEUP_CAP
    {
        return Err(BridgeError::InvalidInput(format!(
            "daily_stall_wakeup_cap must be 0 (unlimited) or 1..={}",
            bridge_core::MAX_DAILY_STALL_WAKEUP_CAP
        )));
    }
    Ok(settings)
}

/// Applies a merge-patch to one project's settings row in a single `IMMEDIATE` transaction, so
/// concurrent admin patch requests touching different fields never clobber each other.
pub(crate) fn patch_project_dispatch_settings(
    conn: &mut Connection,
    project_slug: &str,
    patch: ProjectDispatchSettingsPatch,
    updated_by: &str,
) -> BridgeResult<ProjectDispatchSettings> {
    let actor = require_non_empty("updated_by", updated_by)?.to_string();
    let slug = require_non_empty("project_slug", project_slug)?.to_ascii_lowercase();
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin patch_project_dispatch_settings tx", &err))?;
    let current = tx
        .query_row(
            &format!(
                "SELECT {PROJECT_SETTINGS_COLUMNS} FROM dispatch_project_settings
                 WHERE project_slug = ?1"
            ),
            params![&slug],
            |row| Ok(row_to_project_settings(row)),
        )
        .optional()
        .map_err(|err| map_sqlite_err("query dispatch_project_settings", &err))?
        .transpose()?
        .unwrap_or_else(|| ProjectDispatchSettings {
            project_slug: slug.clone(),
            ..Default::default()
        });
    let mut row = normalize_project_dispatch_settings(patch.apply(current))?;
    row.updated_at = Some(now_rfc3339());
    row.updated_by = Some(actor);
    let agents_json = row
        .allowed_agents
        .as_ref()
        .map(|list| encode_json("dispatch_project_settings.allowed_agents_json", list))
        .transpose()?;
    let suites_json = row
        .verify_suites
        .as_ref()
        .map(|list| encode_json("dispatch_project_settings.verify_suites_json", list))
        .transpose()?;
    let model_overrides_json = row
        .model_overrides
        .as_ref()
        .map(|map| encode_json("dispatch_project_settings.model_overrides_json", map))
        .transpose()?;
    let task_sync_json = row
        .task_sync
        .as_ref()
        .map(|config| encode_json("dispatch_project_settings.task_sync_json", config))
        .transpose()?;
    let toolchains_json = row
        .toolchains
        .as_ref()
        .map(|list| encode_json("dispatch_project_settings.toolchains_json", list))
        .transpose()?;
    let allowed_commands_json = row
        .allowed_commands
        .as_ref()
        .map(|list| encode_json("dispatch_project_settings.allowed_commands_json", list))
        .transpose()?;
    tx.execute(
        "INSERT INTO dispatch_project_settings (
            project_slug, enabled, allow_agent_worktree_edit, max_permission_profile,
            allowed_agents_json, lead_agent, updated_at, updated_by, auto_merge,
            verify_suites_json, model_overrides_json, task_sync_json,
            toolchains_json, allowed_commands_json, build_priority, daily_stall_wakeup_cap
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)
         ON CONFLICT(project_slug) DO UPDATE SET
            enabled = excluded.enabled,
            allow_agent_worktree_edit = excluded.allow_agent_worktree_edit,
            max_permission_profile = excluded.max_permission_profile,
            allowed_agents_json = excluded.allowed_agents_json,
            lead_agent = excluded.lead_agent,
            updated_at = excluded.updated_at,
            updated_by = excluded.updated_by,
            auto_merge = excluded.auto_merge,
            verify_suites_json = excluded.verify_suites_json,
            model_overrides_json = excluded.model_overrides_json,
            task_sync_json = excluded.task_sync_json,
            toolchains_json = excluded.toolchains_json,
            allowed_commands_json = excluded.allowed_commands_json,
            build_priority = excluded.build_priority,
            daily_stall_wakeup_cap = excluded.daily_stall_wakeup_cap",
        params![
            row.project_slug,
            row.enabled.map(i64::from),
            row.allow_agent_worktree_edit.map(i64::from),
            row.max_permission_profile.map(PermissionProfile::as_str),
            agents_json,
            row.lead_agent,
            row.updated_at.as_deref().unwrap_or(""),
            row.updated_by.as_deref(),
            row.auto_merge.map(i64::from),
            suites_json,
            model_overrides_json,
            task_sync_json,
            toolchains_json,
            allowed_commands_json,
            row.build_priority.map(BuildPriority::as_str),
            row.daily_stall_wakeup_cap.map(i64::from),
        ],
    )
    .map_err(|err| map_sqlite_err("upsert dispatch_project_settings", &err))?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit patch_project_dispatch_settings tx", &err))?;
    Ok(row)
}

pub(crate) fn list_session_routes(
    conn: &Connection,
    filter: &DispatchRouteFilter,
) -> BridgeResult<Vec<SessionRoute>> {
    let mut sql = format!("SELECT {ROUTE_COLUMNS} FROM session_routes WHERE 1 = 1");
    let mut values: Vec<Value> = Vec::new();
    if let Some(project) = filter
        .project_slug
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        sql.push_str(" AND project_slug = ?");
        values.push(Value::Text(project.to_string()));
    }
    if let Some(agent) = filter
        .agent_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        sql.push_str(" AND LOWER(agent_id) = LOWER(?)");
        values.push(Value::Text(agent.to_string()));
    }
    if let Some(scope) = filter
        .scope_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        sql.push_str(" AND scope_key = ?");
        values.push(Value::Text(scope.to_string()));
    }
    sql.push_str(" ORDER BY updated_at DESC, id ASC");

    let mut stmt = conn
        .prepare(&sql)
        .map_err(|err| map_sqlite_err("prepare list_session_routes", &err))?;
    let rows = stmt
        .query_map(params_from_iter(values), |row| Ok(row_to_route(row)))
        .map_err(|err| map_sqlite_err("query list_session_routes", &err))?;

    let mut out = Vec::new();
    for row in rows {
        let parsed = row.map_err(|err| map_sqlite_err("decode session_route", &err))?;
        out.push(parsed?);
    }
    Ok(out)
}

pub(crate) fn get_session_route(
    conn: &Connection,
    route_id: &str,
) -> BridgeResult<Option<SessionRoute>> {
    let id = route_id.trim();
    if id.is_empty() {
        return Ok(None);
    }
    fetch_route_by_id(conn, id)
}

pub(crate) fn reset_session_route(
    conn: &mut Connection,
    route_id: &str,
) -> BridgeResult<(SessionRoute, Vec<SubagentTask>)> {
    let id = require_non_empty("route_id", route_id)?.to_string();
    let now = now_rfc3339();
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin reset_session_route tx", &err))?;

    let updated = tx
        .execute(
            "UPDATE session_routes
             SET session_id = '', worktree_branch = NULL, state = 'idle', turn_count = 0,
                 consecutive_agent_turns = 0, last_error = NULL,
                 updated_at = ?1, reset_at = ?1
             WHERE id = ?2",
            params![now, id],
        )
        .map_err(|err| map_sqlite_err("reset session_route", &err))?;
    if updated == 0 {
        return Err(BridgeError::NotFound(format!("session route '{id}'")));
    }

    let subagent_runs = select_stale_subagent_runs(
        &tx,
        "route_id = ? AND state IN ('claimed', 'running')",
        &[Value::Text(id.clone())],
    )?;

    // Retire any still-in-flight runs atomically so their live workers notice via `watch_run`
    // and terminate before another turn reuses the route's worktree. Setting
    // `cancel_requested_at` prevents `may_requeue` from auto-replaying the reset message.
    tx.execute(
        "UPDATE dispatch_runs
         SET state = 'retired',
             error = 'abandoned on session route reset',
             finished_at = ?1,
             cancel_requested_at = COALESCE(cancel_requested_at, ?1)
         WHERE route_id = ?2 AND state IN ('claimed', 'running')",
        params![now, id],
    )
    .map_err(|err| map_sqlite_err("retire runs on session_route reset", &err))?;

    let updated_subagents = crate::subagents::sync_on_runs_retired(
        &tx,
        &subagent_runs,
        "abandoned on session route reset",
        &now,
    )?;

    let route = fetch_route_by_id(&tx, &id)?
        .ok_or_else(|| BridgeError::NotFound(format!("session route '{id}'")))?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit reset_session_route tx", &err))?;
    Ok((route, updated_subagents))
}

pub(crate) fn set_session_route_state(
    conn: &mut Connection,
    route_id: &str,
    state: SessionState,
    note: Option<&str>,
) -> BridgeResult<(SessionRoute, Vec<SubagentTask>)> {
    let id = require_non_empty("route_id", route_id)?.to_string();
    let now = now_rfc3339();
    let cleaned_note = note
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin set_session_route_state tx", &err))?;

    let updated = tx
        .execute(
            "UPDATE session_routes SET state = ?1, last_error = ?2, updated_at = ?3 WHERE id = ?4",
            params![state.as_str(), cleaned_note, now, id],
        )
        .map_err(|err| map_sqlite_err("update session_route state", &err))?;
    if updated == 0 {
        return Err(BridgeError::NotFound(format!("session route '{id}'")));
    }
    let updated_subagents = if state == SessionState::Working {
        Vec::new()
    } else {
        let subagent_runs = select_stale_subagent_runs(
            &tx,
            "route_id = ? AND state IN ('claimed', 'running')",
            &[Value::Text(id.clone())],
        )?;
        tx.execute(
            "UPDATE dispatch_runs
             SET state = 'retired',
                 error = 'abandoned on session route state change',
                 finished_at = ?1,
                 cancel_requested_at = COALESCE(cancel_requested_at, ?1)
             WHERE route_id = ?2 AND state IN ('claimed', 'running')",
            params![now, id],
        )
        .map_err(|err| map_sqlite_err("retire runs on session_route state change", &err))?;
        crate::subagents::sync_on_runs_retired(
            &tx,
            &subagent_runs,
            "abandoned on session route state change",
            &now,
        )?
    };

    let route = fetch_route_by_id(&tx, &id)?
        .ok_or_else(|| BridgeError::NotFound(format!("session route '{id}'")))?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit set_session_route_state tx", &err))?;
    Ok((route, updated_subagents))
}

struct NormalizedClaim {
    agent_id: String,
    project_slug: String,
    scope_key: String,
    reply_channel: String,
    runtime: String,
    worker_id: String,
    trigger_author_id: String,
    trigger_author_role: Option<AgentRole>,
    trigger_seq: i64,
    trigger_source: MessageSource,
    permission_profile: PermissionProfile,
    cwd: String,
    worktree_branch: Option<String>,
    preassigned: Option<String>,
    force_rotate: bool,
    streams_events: bool,
}

fn normalize_claim(input: &ClaimDispatch) -> BridgeResult<NormalizedClaim> {
    Ok(NormalizedClaim {
        agent_id: require_non_empty("agent_id", &input.agent_id)?.to_string(),
        project_slug: require_non_empty("project_slug", &input.project_slug)?.to_string(),
        scope_key: require_non_empty("scope_key", &input.scope_key)?.to_string(),
        reply_channel: require_non_empty("reply_channel", &input.reply_channel)?.to_string(),
        runtime: require_non_empty("runtime", &input.runtime)?.to_string(),
        worker_id: require_non_empty("worker_id", &input.worker_id)?.to_string(),
        trigger_author_id: require_non_empty("trigger_author_id", &input.trigger_author_id)?
            .to_string(),
        trigger_author_role: input.trigger_author_role,
        trigger_seq: input.trigger_seq,
        trigger_source: input.trigger_source,
        permission_profile: input.permission_profile,
        cwd: input.cwd.trim().to_string(),
        worktree_branch: input
            .worktree_branch
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string),
        preassigned: input
            .preassigned_session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string),
        force_rotate: input.force_rotate,
        streams_events: input.streams_events,
    })
}

enum RouteClaimSlot {
    Acquired(String),
    Busy(Box<SessionRoute>),
}

/// Takes the route for a turn serving `audience` (its origin as JSON). A CLI session remembers
/// what it read, so once the hub has members it is only resumed for the same people.
fn acquire_route_slot(
    tx: &rusqlite::Transaction<'_>,
    claim: &NormalizedClaim,
    audience: &str,
    now: &str,
) -> BridgeResult<RouteClaimSlot> {
    let existing = fetch_route_by_key(tx, &claim.agent_id, &claim.project_slug, &claim.scope_key)?;
    match existing {
        Some(route) if route.state == SessionState::Working => {
            Ok(RouteClaimSlot::Busy(Box::new(route)))
        }
        Some(route) => {
            let served: Option<String> = tx
                .query_row(
                    "SELECT session_origin_json FROM session_routes WHERE id = ?1",
                    params![route.id],
                    |row| row.get(0),
                )
                .map_err(|err| map_sqlite_err("read route session origin", &err))?;
            let empty = route.session_id.trim().is_empty();
            let same_people = served.as_deref() == Some(audience);
            let rotate = claim.force_rotate
                || (!empty && !same_people && crate::delegation::has_members(tx)?);
            let (next_session_id, next_turns, next_reset_at, next_served) = if rotate || empty {
                (
                    claim.preassigned.clone().unwrap_or_default(),
                    0_i64,
                    if rotate {
                        Some(now.to_string())
                    } else {
                        route.reset_at.clone()
                    },
                    Some(audience),
                )
            } else {
                (
                    route.session_id.clone(),
                    route.turn_count,
                    route.reset_at.clone(),
                    // Without members a session may be shared, and is marked as such.
                    same_people.then_some(audience),
                )
            };
            let next_cwd = if claim.cwd.is_empty() {
                route.cwd.clone()
            } else {
                claim.cwd.clone()
            };
            let next_branch = claim.worktree_branch.clone().or(route.worktree_branch);
            tx.execute(
                "UPDATE session_routes
                 SET reply_channel = ?1, runtime = ?2, session_id = ?3, cwd = ?4,
                     worktree_branch = ?5, state = 'working', permission_profile = ?6,
                     turn_count = ?7, last_error = NULL, updated_at = ?8, reset_at = ?9,
                     session_origin_json = ?11
                 WHERE id = ?10",
                params![
                    claim.reply_channel,
                    claim.runtime,
                    next_session_id,
                    next_cwd,
                    next_branch,
                    claim.permission_profile.as_str(),
                    next_turns,
                    now,
                    next_reset_at,
                    route.id,
                    next_served,
                ],
            )
            .map_err(|err| map_sqlite_err("update route for claim_dispatch", &err))?;
            Ok(RouteClaimSlot::Acquired(route.id))
        }
        None => {
            let new_id = format!("rt-{}", Uuid::new_v4());
            let initial_session_id = claim.preassigned.clone().unwrap_or_default();
            tx.execute(
                "INSERT INTO session_routes (
                    id, agent_id, project_slug, scope_key, reply_channel, runtime,
                    session_id, cwd, worktree_branch, state, permission_profile, turn_count,
                    consecutive_agent_turns, last_dispatched_seq, last_error,
                    created_at, updated_at, reset_at, session_origin_json
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'working', ?10, 0, 0, 0, NULL, ?11, ?11, NULL, ?12)",
                params![
                    new_id,
                    claim.agent_id,
                    claim.project_slug,
                    claim.scope_key,
                    claim.reply_channel,
                    claim.runtime,
                    initial_session_id,
                    claim.cwd,
                    claim.worktree_branch,
                    claim.permission_profile.as_str(),
                    now,
                    audience,
                ],
            )
            .map_err(|err| map_sqlite_err("insert route for claim_dispatch", &err))?;
            Ok(RouteClaimSlot::Acquired(new_id))
        }
    }
}

/// Why this turn may not start as asked, if anything. A refusal leaves the route untouched.
fn refusal(
    conn: &Connection,
    claim: &NormalizedClaim,
    coalesced_seqs: &[i64],
    origin: Option<&Origin>,
) -> BridgeResult<Option<&'static str>> {
    if let Some(subagent_id) = bridge_core::subagent_id_from_channel(&claim.scope_key)
        && let Some(sub) = crate::subagents::get_subagent(conn, subagent_id)?
        && sub.status == bridge_core::SubagentStatus::Cancelled
    {
        return Ok(Some("subagent_cancelled"));
    }
    let edits = claim.permission_profile == PermissionProfile::WorktreeEdit;
    // Refused rather than silently downgraded, so the dispatcher prepares a talk workspace and a
    // dispatcher that doesn't know the reason runs nothing.
    if edits && !crate::delegation::may_work(conn, &claim.agent_id, &claim.project_slug, origin)? {
        return Ok(Some(TALK_ONLY_CLAIM_REASON));
    }
    // Budgets bound unattended work: what the owner asks for runs, and still counts.
    let mut seqs = coalesced_seqs.to_vec();
    seqs.push(claim.trigger_seq);
    if claim_guards::member_limit_spent(conn, &claim.agent_id, &claim.project_slug, &seqs)? {
        return Ok(Some(MEMBER_LIMIT_CLAIM_REASON));
    }
    if !claim_guards::owner_asked(conn, &claim.project_slug, &seqs)?
        && claim_guards::goal_budget_spent(conn, &claim.project_slug, &claim.scope_key, &[])?
    {
        return Ok(Some(GOAL_BUDGET_CLAIM_REASON));
    }
    if edits
        && claim_guards::work_is_taken(
            conn,
            &claim.agent_id,
            &claim.project_slug,
            &claim.scope_key,
            &seqs,
        )?
    {
        return Ok(Some(WORK_BUSY_CLAIM_REASON));
    }
    Ok(None)
}

/// What a claim did, and what the caller has to announce.
pub(crate) struct ClaimResult {
    pub(crate) outcome: ClaimDispatchOutcome,
    pub(crate) synced_subagent: Option<SubagentTask>,
    /// A note to post about a cut-off turn that may not run again.
    pub(crate) notice: Option<PostMessage>,
}

impl ClaimResult {
    fn refused(reason: &str, route: Option<SessionRoute>) -> Self {
        Self {
            outcome: ClaimDispatchOutcome {
                claimed: false,
                reason: Some(reason.to_string()),
                route,
                run: None,
            },
            synced_subagent: None,
            notice: None,
        }
    }
}

/// The run that already claimed a message.
struct EarlierClaim {
    run_id: String,
    route_id: String,
    started_at: String,
    coalesced_seqs: Vec<i64>,
    /// Cut off by a restart or a usage limit, not cancelled, and not requeued before.
    interrupted: bool,
    /// Cut off and not cancelled, whether or not it was requeued before.
    cut_off: bool,
    /// `true` when ended by a usage limit rather than a dispatcher restart.
    limited: bool,
    /// When the interrupted run ended (`dispatch_runs.finished_at`), if recorded.
    finished_at: Option<String>,
}

fn earlier_claim(conn: &Connection, claim: &NormalizedClaim) -> BridgeResult<Option<EarlierClaim>> {
    if claim.trigger_seq <= 0 {
        return Ok(None);
    }
    let found = conn
        .query_row(
            "SELECT id, route_id, started_at, coalesced_seqs_json,
                    state = 'retired' AND requeue_count = 0 AND cancel_requested_at IS NULL,
                    error, finished_at,
                    state = 'retired' AND cancel_requested_at IS NULL
             FROM dispatch_runs WHERE agent_id = ?1 AND trigger_seq = ?2",
            params![claim.agent_id, claim.trigger_seq],
            |row| {
                let limited = row
                    .get::<_, Option<String>>(5)?
                    .is_some_and(|error| UsageLimit::parse(&error).is_some());
                Ok((
                    EarlierClaim {
                        run_id: row.get(0)?,
                        route_id: row.get(1)?,
                        started_at: row.get(2)?,
                        coalesced_seqs: Vec::new(),
                        interrupted: row.get(4)?,
                        cut_off: row.get(7)?,
                        limited,
                        finished_at: row.get(6)?,
                    },
                    row.get::<_, Option<String>>(3)?,
                ))
            },
        )
        .optional()
        .map_err(|err| map_sqlite_err("check existing dispatch claim", &err))?;
    let Some((mut earlier, batch)) = found else {
        return Ok(None);
    };
    if let Some(batch) = batch {
        earlier.coalesced_seqs = serde_json::from_str(&batch)
            .map_err(|err| BridgeError::Storage(format!("read a run's batched messages: {err}")))?;
    }
    Ok(Some(earlier))
}

/// Whether a message may run a second time, which is once and only for a turn that a restart or a
/// usage limit cut off.
///
/// Chat and review turns that already posted are left alone so they do not reply twice. A
/// `WorktreeEdit` turn for a claimed `in_progress` task cut off by a restart may still run its one
/// retry if the task has no PR and no pending approval card, because an interim status update is
/// not task completion.
fn may_requeue(
    conn: &Connection,
    claim: &NormalizedClaim,
    earlier: &EarlierClaim,
    now: &str,
) -> BridgeResult<bool> {
    if !earlier.interrupted || overtaken(conn, &earlier.route_id, &earlier.run_id)? {
        return Ok(false);
    }
    if !posted_from(
        conn,
        &earlier.run_id,
        &claim.agent_id,
        claim.trigger_seq,
        &earlier.started_at,
        earlier.finished_at.as_deref(),
    )? {
        return Ok(true);
    }
    Ok(!earlier.limited && unfinished_claimed_item_for_restart(conn, claim, now)?)
}

/// Returns `true` when `claim` is a `WorktreeEdit` turn targeting `item:<id>` whose task is still
/// actively claimed by `claim.agent_id` in `in_progress` with no PR, no open child PR, and no
/// pending approval card awaiting human input.
fn unfinished_claimed_item_for_restart(
    conn: &Connection,
    claim: &NormalizedClaim,
    now: &str,
) -> BridgeResult<bool> {
    if claim.permission_profile != PermissionProfile::WorktreeEdit {
        return Ok(false);
    }
    let Some(item_id) = claim
        .scope_key
        .strip_prefix("item:")
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(false);
    };
    conn.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM work_items w
             WHERE w.id = ?1
               AND w.project_slug = ?2
               AND w.status = 'in_progress'
               AND w.kind != 'pr'
               AND w.pr_number IS NULL
               AND w.is_fork = 0
               AND w.archived_at IS NULL
               AND LOWER(COALESCE(w.assignee_id, '')) = LOWER(?3)
               AND (w.lease_expires_at IS NULL OR TRIM(w.lease_expires_at) = '' OR w.lease_expires_at > ?4)
               AND NOT EXISTS(
                   SELECT 1 FROM work_items sub
                   WHERE sub.parent_id = w.id
                     AND sub.project_slug = w.project_slug
                     AND sub.kind = 'pr'
                     AND sub.status NOT IN ('merged', 'closed')
                     AND sub.archived_at IS NULL
               )
               AND NOT EXISTS(
                   SELECT 1 FROM approvals a
                   WHERE a.project_slug = w.project_slug
                     AND a.channel = ?5
                     AND a.state = 'pending'
                     AND (a.expires_at IS NULL OR TRIM(a.expires_at) = '' OR a.expires_at > ?4)
               )
         )",
        params![
            item_id,
            claim.project_slug,
            claim.agent_id,
            now,
            format!("item:{item_id}"),
        ],
        |row| row.get(0),
    )
    .map_err(|err| map_sqlite_err("check unfinished claimed item for restart requeue", &err))
}

/// Whether a turn that a usage limit has just refused may run again after the reset.
fn may_run_after_limit(conn: &Connection, run: &DispatchRun) -> BridgeResult<bool> {
    let untried: bool = conn
        .query_row(
            "SELECT requeue_count = 0 AND cancel_requested_at IS NULL
             FROM dispatch_runs WHERE id = ?1",
            params![run.id],
            |row| row.get(0),
        )
        .map_err(|err| map_sqlite_err("read a refused run's retries", &err))?;
    Ok(untried
        && !overtaken(conn, &run.route_id, &run.id)?
        && !posted_from(
            conn,
            &run.id,
            &run.agent_id,
            run.trigger_seq,
            &run.started_at,
            None,
        )?)
}

/// Whether the agent has posted from this run, up to `until` if that is known.
fn posted_from(
    conn: &Connection,
    run_id: &str,
    agent_id: &str,
    trigger_seq: i64,
    started_at: &str,
    until: Option<&str>,
) -> BridgeResult<bool> {
    // Dispatched posts record their own `dispatch_run_id`, so a sibling run posting into this
    // run's channel never counts against us. Messages without a recorded run ID fall back to
    // channel/window attribution so legacy and direct posts behave as before.
    conn.query_row(
        "SELECT EXISTS(
                 SELECT 1 FROM messages m
                 WHERE m.seq > ?2 AND LOWER(m.author_id) = LOWER(?1) AND m.created_at >= ?3
                   -- The dispatcher's own note that the agent stopped answering other agents.
                   AND COALESCE(m.external_ref, '') NOT GLOB 'bounce-cap:*'
                   -- The hub writes a send-to's opening post under the thread author's name.
                   AND COALESCE(m.external_ref, '') NOT GLOB 'thread_op:*'
                   AND (
                       -- A post tagged with this run's own ID always belongs to it, even if an
                       -- in-flight request finished just after retirement stamped `finished_at`.
                       m.dispatch_run_id = ?4
                       OR (
                           m.dispatch_run_id IS NULL
                           -- Bound untagged posts to when the run ended so later posts never
                           -- retroactively block requeue.
                           AND m.created_at <= COALESCE(?5, m.created_at)
                           AND NOT EXISTS(
                               SELECT 1 FROM dispatch_runs own, dispatch_runs d
                               WHERE own.id = ?4 AND d.id != ?4 AND LOWER(d.agent_id) = LOWER(?1)
                                 AND (own.project_slug != m.project_slug OR own.reply_channel != m.channel)
                                 AND d.project_slug = m.project_slug AND d.reply_channel = m.channel
                                 AND d.started_at <= m.created_at
                                 AND (d.finished_at IS NULL OR d.finished_at >= m.created_at)
                           )
                       )
                   )
             ) OR EXISTS(
                 SELECT 1 FROM forum_threads t
                 WHERE LOWER(t.author_id) = LOWER(?1) AND t.created_at >= ?3
                   AND t.created_at <= COALESCE(?5, t.created_at)
             )",
        params![agent_id, trigger_seq, started_at, run_id, until,],
        |row| row.get(0),
    )
    .map_err(|err| map_sqlite_err("check whether an interrupted turn posted", &err))
}

/// The note to post when a restart cut off a turn that may not run again. None when a later turn on
/// the route has already picked the conversation up.
fn dropped_turn_notice(
    conn: &Connection,
    earlier: &EarlierClaim,
) -> BridgeResult<Option<PostMessage>> {
    // A turn held by a usage limit is stored as retired too, and no restart cut it off.
    if !earlier.cut_off || earlier.limited || overtaken(conn, &earlier.route_id, &earlier.run_id)? {
        return Ok(None);
    }
    crate::restart_drop::notice(conn, &earlier.run_id)
}

/// Record-first atomic dispatch claim:
/// 1. Rejects if global dispatcher is paused.
/// 2. Upserts or loads the route for `(agent_id, project_slug, scope_key)` and refuses if already `working`.
/// 3. Inserts the `dispatch_runs` claim row (protected by `UNIQUE(agent_id, trigger_seq)` when `trigger_seq > 0`).
/// 4. Transitions the route to `working` (storing pre-assigned `session_id` if cold-starting or rotating).
///
/// A message whose turn a restart or a usage limit cut off may be claimed once more, which reopens
/// its run. A refusal to run a cut-off turn again comes with a note for the caller to post.
///
/// Before touching the route it also refuses a turn that may not edit, whose goal has spent its
/// daily turns, or whose PR or item another editing turn is on.
#[allow(clippy::too_many_lines)]
pub(crate) fn claim_dispatch(
    conn: &mut Connection,
    input: &ClaimDispatch,
) -> BridgeResult<ClaimResult> {
    let claim = normalize_claim(input)?;
    let now = now_rfc3339();
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin claim_dispatch tx", &err))?;

    if get_dispatch_control(&tx)?.paused {
        tx.commit()
            .map_err(|err| map_sqlite_err("commit paused claim_dispatch tx", &err))?;
        return Ok(ClaimResult::refused("paused", None));
    }

    let mut coalesced_seqs = input.coalesced_seqs.clone();
    let mut requeued: Option<(String, &str)> = None;
    if let Some(earlier) = earlier_claim(&tx, &claim)? {
        if may_requeue(&tx, &claim, &earlier, &now)? {
            // The batch it was claimed with still decides who the turn is for.
            for seq in &earlier.coalesced_seqs {
                if !coalesced_seqs.contains(seq) {
                    coalesced_seqs.push(*seq);
                }
            }
            let why = if earlier.limited {
                "started again after a usage limit"
            } else {
                "requeued after a restart"
            };
            requeued = Some((earlier.run_id, why));
        } else {
            let existing_route =
                fetch_route_by_key(&tx, &claim.agent_id, &claim.project_slug, &claim.scope_key)?;
            let notice = dropped_turn_notice(&tx, &earlier)?;
            tx.commit()
                .map_err(|err| map_sqlite_err("commit duplicate claim_dispatch tx", &err))?;
            let mut refused = ClaimResult::refused("already_claimed", existing_route);
            refused.notice = notice;
            return Ok(refused);
        }
    }

    let origin = crate::origin::for_claim(
        &tx,
        &claim.agent_id,
        &claim.project_slug,
        claim.trigger_seq,
        &coalesced_seqs,
    )?;
    if let Some(reason) = refusal(&tx, &claim, &coalesced_seqs, origin.as_ref())? {
        tx.commit()
            .map_err(|err| map_sqlite_err("commit refused claim_dispatch tx", &err))?;
        return Ok(ClaimResult::refused(reason, None));
    }

    // `null` for a turn with nobody on record.
    let audience = encode_json("session_origin_json", &origin)?;
    let route_id = match acquire_route_slot(&tx, &claim, &audience, &now)? {
        RouteClaimSlot::Acquired(id) => id,
        RouteClaimSlot::Busy(route) => {
            tx.commit()
                .map_err(|err| map_sqlite_err("commit busy claim_dispatch tx", &err))?;
            return Ok(ClaimResult::refused("route_working", Some(*route)));
        }
    };

    let origin_json = crate::origin::encode(origin.as_ref())?;
    let coalesced_seqs_json = serde_json::to_string(&coalesced_seqs)
        .map_err(|err| BridgeError::Storage(format!("encode batched messages: {err}")))?;

    let run_id = if let Some((run_id, why)) = requeued {
        tx.execute(
            "UPDATE dispatch_runs
             SET state = 'claimed', requeue_count = requeue_count + 1, worker_id = ?1,
                 summary = NULL, error = NULL, started_at = ?2, finished_at = NULL,
                 duration_ms = NULL, reply_channel = ?3, permission_profile = ?4, runtime = ?5,
                 streams_events = ?6, worktree_branch = ?7, origin_json = ?8,
                 coalesced_seqs_json = ?9
             WHERE id = ?10",
            params![
                claim.worker_id,
                now,
                claim.reply_channel,
                claim.permission_profile.as_str(),
                claim.runtime,
                i64::from(claim.streams_events),
                claim.worktree_branch,
                origin_json,
                coalesced_seqs_json,
                run_id,
            ],
        )
        .map_err(|err| map_sqlite_err("requeue dispatch_run", &err))?;
        crate::runs::record_requeue_event(&tx, &run_id, why)?;
        run_id
    } else {
        let run_id = format!("drun-{}", Uuid::new_v4());
        tx.execute(
            "INSERT INTO dispatch_runs (
            id, route_id, agent_id, project_slug, scope_key, trigger_seq,
            trigger_source, trigger_author_id, trigger_author_role, state,
            worker_id, summary, error, started_at, finished_at,
            reply_channel, permission_profile, runtime, streams_events, worktree_branch,
            origin_json, coalesced_seqs_json
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'claimed', ?10, NULL, NULL, ?11, NULL,
                   ?12, ?13, ?14, ?15, ?16, ?17, ?18)",
            params![
                run_id,
                route_id,
                claim.agent_id,
                claim.project_slug,
                claim.scope_key,
                claim.trigger_seq,
                claim.trigger_source.as_str(),
                claim.trigger_author_id,
                claim.trigger_author_role.map(AgentRole::as_str),
                claim.worker_id,
                now,
                claim.reply_channel,
                claim.permission_profile.as_str(),
                claim.runtime,
                i64::from(claim.streams_events),
                claim.worktree_branch,
                origin_json,
                coalesced_seqs_json,
            ],
        )
        .map_err(|err| map_sqlite_err("insert dispatch_run claim", &err))?;
        run_id
    };

    let route = fetch_route_by_id(&tx, &route_id)?
        .ok_or_else(|| BridgeError::Storage("claimed session_route disappeared".to_string()))?;
    let run = fetch_run_by_id(&tx, &run_id)?
        .ok_or_else(|| BridgeError::Storage("claimed dispatch_run disappeared".to_string()))?;
    let synced_subagent = crate::subagents::sync_on_run_claimed(&tx, &run, &now)?;

    tx.commit()
        .map_err(|err| map_sqlite_err("commit claim_dispatch tx", &err))?;

    Ok(ClaimResult {
        outcome: ClaimDispatchOutcome {
            claimed: true,
            reason: None,
            route: Some(route),
            run: Some(run),
        },
        synced_subagent,
        notice: None,
    })
}

/// Whether a later run has claimed the route since `run_id` did, as happens when the route is
/// reset or the run retired. The route, and its record of whom the session served, then belong to
/// the later run, so the overtaken one must leave it alone.
fn overtaken(conn: &Connection, route_id: &str, run_id: &str) -> BridgeResult<bool> {
    let latest: String = conn
        .query_row(
            "SELECT id FROM dispatch_runs WHERE route_id = ?1 ORDER BY rowid DESC LIMIT 1",
            params![route_id],
            |row| row.get(0),
        )
        .map_err(|err| map_sqlite_err("read latest run for route", &err))?;
    Ok(latest != run_id)
}

/// Records where a claimed run will work, which the dispatcher knows once it has prepared the
/// worktree. Refused once the run has started: whether its work may auto-merge depends on this.
pub(crate) fn update_dispatch_run_workspace(
    conn: &mut Connection,
    input: &UpdateDispatchRunWorkspace,
) -> BridgeResult<(DispatchRun, SessionRoute, Option<SubagentTask>)> {
    let run_id = require_non_empty("run_id", &input.run_id)?.to_string();
    let cwd = require_non_empty("cwd", &input.cwd)?.to_string();
    let now = now_rfc3339();
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin update_dispatch_run_workspace tx", &err))?;

    let existing_run = fetch_run_by_id(&tx, &run_id)?
        .ok_or_else(|| BridgeError::NotFound(format!("dispatch run '{run_id}'")))?;

    if let Some(expected) = input
        .expected_agent_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && !existing_run.agent_id.eq_ignore_ascii_case(expected)
    {
        return Err(BridgeError::Forbidden);
    }
    require_worker(&existing_run, input.expected_worker_id.as_deref())?;

    if existing_run.state != DispatchRunState::Claimed {
        return Err(BridgeError::Conflict(format!(
            "dispatch run '{run_id}' is {}; its workspace is fixed once it starts",
            existing_run.state
        )));
    }

    if input.permission_profile == PermissionProfile::WorktreeEdit
        && !crate::delegation::may_work(
            &tx,
            &existing_run.agent_id,
            &existing_run.project_slug,
            existing_run.origin.as_ref(),
        )?
    {
        return Err(BridgeError::Forbidden);
    }

    let route = fetch_route_by_id(&tx, &existing_run.route_id)?.ok_or_else(|| {
        BridgeError::NotFound(format!("session route '{}'", existing_run.route_id))
    })?;
    // An error, not the route: the caller would adopt the later run's session from it.
    if overtaken(&tx, &route.id, &run_id)? {
        return Err(BridgeError::Conflict(format!(
            "dispatch run '{run_id}' was overtaken by a later run on its route"
        )));
    }

    let worktree_branch = input
        .worktree_branch
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let next_session_id = if input.clear_session_id {
        input
            .session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("")
            .to_string()
    } else {
        route.session_id.clone()
    };

    tx.execute(
        "UPDATE dispatch_runs
         SET permission_profile = ?1, worktree_branch = ?2
         WHERE id = ?3",
        params![input.permission_profile.as_str(), worktree_branch, run_id],
    )
    .map_err(|err| map_sqlite_err("update dispatch_run workspace", &err))?;
    crate::delegation::note_run_change(
        &tx,
        &existing_run,
        input.permission_profile,
        worktree_branch.as_deref(),
    )?;

    tx.execute(
        "UPDATE session_routes
         SET cwd = ?1, worktree_branch = ?2, permission_profile = ?3,
             session_id = ?4, updated_at = ?5
         WHERE id = ?6",
        params![
            cwd,
            worktree_branch,
            input.permission_profile.as_str(),
            next_session_id,
            now,
            route.id,
        ],
    )
    .map_err(|err| map_sqlite_err("update session_route workspace", &err))?;

    let updated_route = fetch_route_by_id(&tx, &route.id)?
        .ok_or_else(|| BridgeError::Storage("updated session_route missing".to_string()))?;
    let updated_run = fetch_run_by_id(&tx, &run_id)?
        .ok_or_else(|| BridgeError::Storage("updated dispatch_run missing".to_string()))?;
    let synced_subagent = crate::subagents::sync_on_run_workspace_updated(&tx, &updated_run, &now)?;

    tx.commit()
        .map_err(|err| map_sqlite_err("commit update_dispatch_run_workspace tx", &err))?;
    Ok((updated_run, updated_route, synced_subagent))
}

#[allow(clippy::too_many_lines)]
pub(crate) fn complete_dispatch_run(
    conn: &mut Connection,
    input: &CompleteDispatchRun,
) -> BridgeResult<(
    DispatchRun,
    SessionRoute,
    Vec<RunEvent>,
    Option<SubagentTask>,
)> {
    let run_id = require_non_empty("run_id", &input.run_id)?.to_string();
    // Anything else would reopen the run.
    if !input.run_state.is_terminal() {
        return Err(BridgeError::InvalidInput(format!(
            "a run can't complete as '{}'",
            input.run_state
        )));
    }
    let now = now_rfc3339();
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin complete_dispatch_run tx", &err))?;

    let existing_run = fetch_run_by_id(&tx, &run_id)?
        .ok_or_else(|| BridgeError::NotFound(format!("dispatch run '{run_id}'")))?;

    if let Some(expected) = input
        .expected_agent_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && !existing_run.agent_id.eq_ignore_ascii_case(expected)
    {
        return Err(BridgeError::Forbidden);
    }
    require_worker(&existing_run, input.expected_worker_id.as_deref())?;

    // A repeat of a report whose answer got lost. Applying it again would count the turn twice.
    let limited = input.run_state == DispatchRunState::Retired
        && input.error.as_deref().and_then(UsageLimit::parse).is_some();
    let already_failed = limited
        && existing_run.state == DispatchRunState::Failed
        && existing_run.error == input.error;
    if existing_run.state.is_terminal() && (existing_run.state == input.run_state || already_failed)
    {
        let route = fetch_route_by_id(&tx, &existing_run.route_id)?.ok_or_else(|| {
            BridgeError::NotFound(format!("session route '{}'", existing_run.route_id))
        })?;
        tx.commit()
            .map_err(|err| map_sqlite_err("commit repeated complete_dispatch_run tx", &err))?;
        return Ok((existing_run, route, Vec::new(), None));
    }

    // `retired` says that the message will run again, so one that may not has failed.
    let (run_state, session_state) = if limited && !may_run_after_limit(&tx, &existing_run)? {
        (DispatchRunState::Failed, SessionState::Failed)
    } else {
        (input.run_state, input.session_state)
    };

    let clean = |v: &Option<String>| {
        v.as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
    };
    let summary = clean(&input.summary);
    let error = clean(&input.error);
    let final_branch = clean(&input.worktree_branch);

    let duration_ms = crate::runs::duration_ms(&existing_run.started_at, &now);
    let state = run_state.as_str();
    tx.execute(
        "UPDATE dispatch_runs
         SET state = ?1, summary = ?2, error = ?3, finished_at = ?4, duration_ms = ?5,
             worktree_branch = COALESCE(?6, worktree_branch)
         WHERE id = ?7",
        params![
            state,
            summary,
            error,
            now,
            duration_ms,
            final_branch,
            run_id
        ],
    )
    .map_err(|err| map_sqlite_err("update dispatch_run completion", &err))?;
    if final_branch.is_some() {
        crate::delegation::note_run_change(
            &tx,
            &existing_run,
            existing_run.permission_profile,
            final_branch.as_deref(),
        )?;
    }
    let events = crate::runs::record_completion_events(
        &tx,
        &run_id,
        input.usage.clone(),
        run_state,
        error.clone(),
    )?;

    let route = fetch_route_by_id(&tx, &existing_run.route_id)?.ok_or_else(|| {
        BridgeError::NotFound(format!("session route '{}'", existing_run.route_id))
    })?;

    // The run's own record is complete; an overtaken or already-retired run (e.g. from a route
    // reset, manual state change, or stale-run recovery) must never write its old session or state
    // back onto the route.
    if overtaken(&tx, &route.id, &run_id)? || existing_run.state == DispatchRunState::Retired {
        let updated_run = fetch_run_by_id(&tx, &run_id)?
            .ok_or_else(|| BridgeError::Storage("completed dispatch_run missing".to_string()))?;
        tx.commit()
            .map_err(|err| map_sqlite_err("commit overtaken complete_dispatch_run tx", &err))?;
        return Ok((updated_run, route, events, None));
    }

    let next_session_id = if input.clear_session_id {
        String::new()
    } else {
        input
            .session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map_or_else(|| route.session_id.clone(), ToString::to_string)
    };
    let next_turn_count = if run_state == DispatchRunState::Succeeded {
        route.turn_count.saturating_add(1)
    } else {
        route.turn_count
    };
    let next_agent_turns = if input.human_triggered {
        0
    } else if run_state == DispatchRunState::Succeeded {
        route.consecutive_agent_turns.saturating_add(1)
    } else {
        route.consecutive_agent_turns
    };
    let next_seq = input
        .last_dispatched_seq
        .map_or(route.last_dispatched_seq, |seq| {
            route.last_dispatched_seq.max(seq)
        });

    tx.execute(
        "UPDATE session_routes
         SET state = ?1, session_id = ?2, turn_count = ?3,
             consecutive_agent_turns = ?4, last_dispatched_seq = ?5,
             last_error = ?6, updated_at = ?7,
             worktree_branch = COALESCE(?8, worktree_branch)
         WHERE id = ?9",
        params![
            session_state.as_str(),
            next_session_id,
            next_turn_count,
            next_agent_turns,
            next_seq,
            error,
            now,
            final_branch,
            route.id,
        ],
    )
    .map_err(|err| map_sqlite_err("update session_route on run completion", &err))?;

    let updated_route = fetch_route_by_id(&tx, &route.id)?
        .ok_or_else(|| BridgeError::Storage("updated session_route missing".to_string()))?;
    let updated_run = fetch_run_by_id(&tx, &run_id)?
        .ok_or_else(|| BridgeError::Storage("completed dispatch_run missing".to_string()))?;
    let synced_subagent = crate::subagents::sync_on_run_completed(&tx, &updated_run, &now)?;

    tx.commit()
        .map_err(|err| map_sqlite_err("commit complete_dispatch_run tx", &err))?;
    Ok((updated_run, updated_route, events, synced_subagent))
}

/// Refuses a report about a run that another dispatcher has claimed since.
pub(crate) fn require_worker(run: &DispatchRun, expected: Option<&str>) -> BridgeResult<()> {
    match expected.map(str::trim).filter(|s| !s.is_empty()) {
        Some(expected) if run.worker_id != expected => Err(BridgeError::Conflict(format!(
            "dispatch run '{}' belongs to another dispatcher now",
            run.id
        ))),
        _ => Ok(()),
    }
}

pub(crate) fn fetch_run_by_id(conn: &Connection, id: &str) -> BridgeResult<Option<DispatchRun>> {
    let sql = format!("SELECT {RUN_COLUMNS} FROM dispatch_runs WHERE id = ?1");
    conn.query_row(&sql, params![id], |row| Ok(row_to_run(row)))
        .optional()
        .map_err(|err| map_sqlite_err("query dispatch_run by id", &err))?
        .transpose()
}

pub(crate) fn list_dispatch_runs(
    conn: &Connection,
    project_slug: Option<&str>,
    agent_id: Option<&str>,
    limit: usize,
) -> BridgeResult<Vec<DispatchRun>> {
    let clamped = limit.clamp(1, 200);
    let mut sql = format!("SELECT {RUN_COLUMNS} FROM dispatch_runs WHERE 1 = 1");
    let mut values: Vec<Value> = Vec::new();
    if let Some(project) = project_slug.map(str::trim).filter(|s| !s.is_empty()) {
        sql.push_str(" AND project_slug = ?");
        values.push(Value::Text(project.to_string()));
    }
    if let Some(agent) = agent_id.map(str::trim).filter(|s| !s.is_empty()) {
        sql.push_str(" AND LOWER(agent_id) = LOWER(?)");
        values.push(Value::Text(agent.to_string()));
    }
    sql.push_str(" ORDER BY started_at DESC, id DESC LIMIT ?");
    values.push(Value::Integer(usize_to_i64("limit", clamped)?));

    let mut stmt = conn
        .prepare(&sql)
        .map_err(|err| map_sqlite_err("prepare list_dispatch_runs", &err))?;
    let rows = stmt
        .query_map(params_from_iter(values), |row| Ok(row_to_run(row)))
        .map_err(|err| map_sqlite_err("query list_dispatch_runs", &err))?;

    let mut out = Vec::new();
    for row in rows {
        let parsed = row.map_err(|err| map_sqlite_err("decode dispatch_run", &err))?;
        out.push(parsed?);
    }
    Ok(out)
}

pub(crate) fn count_daily_dispatch_runs(
    conn: &Connection,
    agent_id: &str,
    since_iso: &str,
) -> BridgeResult<u64> {
    let agent = require_non_empty("agent_id", agent_id)?;
    let since = require_non_empty("since_iso", since_iso)?;
    let count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM dispatch_runs
             WHERE LOWER(agent_id) = LOWER(?1)
               AND started_at >= ?2
               AND state != 'retired'",
            params![agent, since],
            |row| row.get(0),
        )
        .map_err(|err| map_sqlite_err("count daily dispatch_runs", &err))?;
    Ok(u64::try_from(count.max(0)).unwrap_or(0))
}

fn select_stale_subagent_runs(
    tx: &rusqlite::Transaction<'_>,
    where_clause: &str,
    filter_values: &[Value],
) -> BridgeResult<Vec<(String, String)>> {
    let sql = format!(
        "SELECT id, scope_key FROM dispatch_runs
         WHERE {where_clause} AND scope_key LIKE 'subagent:%'"
    );
    let mut stmt = tx
        .prepare(&sql)
        .map_err(|err| map_sqlite_err("prepare select stale subagent runs", &err))?;
    let rows = stmt
        .query_map(params_from_iter(filter_values.iter().cloned()), |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(|err| map_sqlite_err("query stale subagent runs", &err))?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r.map_err(|err| map_sqlite_err("decode stale subagent run", &err))?);
    }
    Ok(out)
}

/// Retires orphaned in-flight `claimed`/`running` dispatch runs, whose messages may then be claimed
/// once more, returning affected `working` routes to `idle`, marking orphaned subagents `failed`,
/// and returning `(retired_count, updated_routes, updated_subagents)`.
pub(crate) fn retire_stale_dispatch_runs(
    conn: &mut Connection,
    exclude_worker_id: Option<&str>,
    agent_id: Option<&str>,
) -> BridgeResult<(usize, Vec<SessionRoute>, Vec<SubagentTask>)> {
    let now = now_rfc3339();
    let exclude = exclude_worker_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let agent = agent_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin retire_stale_dispatch_runs tx", &err))?;

    let mut where_clause = String::from("state IN ('claimed', 'running')");
    let mut filter_values: Vec<Value> = Vec::new();
    if let Some(wid) = exclude {
        where_clause.push_str(" AND worker_id != ?");
        filter_values.push(Value::Text(wid));
    }
    if let Some(aid) = agent {
        where_clause.push_str(" AND LOWER(agent_id) = LOWER(?)");
        filter_values.push(Value::Text(aid));
    } else {
        // Members' agents run on their own machines, so whoever is restarting can't have
        // orphaned their turns. Each of those runners retires its own by name.
        where_clause.push_str(
            " AND LOWER(agent_id) NOT IN (SELECT LOWER(agent_id) FROM api_tokens
               WHERE member_id IS NOT NULL AND revoked_at IS NULL)",
        );
    }

    let route_ids: Vec<String> = {
        let sql = format!("SELECT DISTINCT route_id FROM dispatch_runs WHERE {where_clause}");
        let mut stmt = tx
            .prepare(&sql)
            .map_err(|err| map_sqlite_err("prepare select stale route_ids", &err))?;
        let rows = stmt
            .query_map(params_from_iter(filter_values.clone()), |row| {
                row.get::<_, String>(0)
            })
            .map_err(|err| map_sqlite_err("query stale route_ids", &err))?;
        let mut ids = Vec::new();
        for r in rows {
            ids.push(r.map_err(|err| map_sqlite_err("decode stale route_id", &err))?);
        }
        ids
    };

    let stale_subagent_runs = select_stale_subagent_runs(&tx, &where_clause, &filter_values)?;

    let update_sql = format!(
        "UPDATE dispatch_runs
         SET state = 'retired', error = 'retired on worker recovery', finished_at = ?
         WHERE {where_clause}"
    );
    let mut update_values = Vec::with_capacity(filter_values.len() + 1);
    update_values.push(Value::Text(now.clone()));
    update_values.extend(filter_values);
    let retired = tx
        .execute(&update_sql, params_from_iter(update_values))
        .map_err(|err| map_sqlite_err("retire stale dispatch_runs", &err))?;

    let mut updated_routes = Vec::new();
    for rid in route_ids {
        let changed = tx
            .execute(
                "UPDATE session_routes
                 SET state = 'idle', last_error = 'previous run retired on recovery', updated_at = ?1
                 WHERE id = ?2 AND state = 'working'",
                params![now, rid],
            )
            .map_err(|err| map_sqlite_err("reset stale working route", &err))?;
        if changed > 0
            && let Some(route) = fetch_route_by_id(&tx, &rid)?
        {
            updated_routes.push(route);
        }
    }

    let updated_subagents = crate::subagents::sync_on_runs_retired(
        &tx,
        &stale_subagent_runs,
        "retired on dispatcher recovery",
        &now,
    )?;

    tx.commit()
        .map_err(|err| map_sqlite_err("commit retire_stale_dispatch_runs tx", &err))?;
    Ok((retired, updated_routes, updated_subagents))
}

/// Returns `true` when `run_id` was triggered or coalesced with any untrusted external message
/// (`Discord` or `GitHub`).
pub(crate) fn dispatch_run_has_untrusted_trigger(
    conn: &Connection,
    run_id: &str,
) -> BridgeResult<bool> {
    let row: Option<(String, i64, String, Option<String>)> = conn
        .query_row(
            "SELECT project_slug, trigger_seq, trigger_source, coalesced_seqs_json
             FROM dispatch_runs
             WHERE id = ?1",
            params![run_id.trim()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()
        .map_err(|err| map_sqlite_err("query dispatch_run trigger provenance", &err))?;

    let Some((project_slug, trigger_seq, trigger_source, coalesced_raw)) = row else {
        return Ok(false);
    };
    if matches!(
        trigger_source.trim().to_ascii_lowercase().as_str(),
        "discord" | "github"
    ) {
        return Ok(true);
    }

    let mut seqs: Vec<i64> = match coalesced_raw
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => serde_json::from_str(raw).map_err(|err| {
            BridgeError::Storage(format!("decode dispatch_runs.coalesced_seqs_json: {err}"))
        })?,
        None => Vec::new(),
    };
    if trigger_seq > 0 && !seqs.contains(&trigger_seq) {
        seqs.push(trigger_seq);
    }

    for seq in seqs {
        if seq <= 0 {
            continue;
        }
        let source_opt: Option<String> = conn
            .query_row(
                "SELECT source FROM messages WHERE seq = ?1 AND project_slug = ?2",
                params![seq, project_slug],
                |r| r.get(0),
            )
            .optional()
            .map_err(|err| map_sqlite_err("query coalesced trigger message source", &err))?;
        if source_opt.as_deref().is_some_and(|src| {
            matches!(
                src.trim().to_ascii_lowercase().as_str(),
                "discord" | "github"
            )
        }) {
            return Ok(true);
        }
    }

    Ok(false)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use super::*;

    #[test]
    fn project_dispatch_settings_persists_and_clears_build_priority() {
        let mut conn = Connection::open_in_memory().unwrap();
        crate::schema::init_schema(&conn).unwrap();

        // Set build_priority = High.
        let set_high: ProjectDispatchSettingsPatch =
            serde_json::from_str(r#"{"build_priority":"high"}"#).unwrap();
        let updated = patch_project_dispatch_settings(&mut conn, "alpha", set_high, "admin")
            .expect("set high build_priority");
        assert_eq!(updated.build_priority, Some(BuildPriority::High));

        // Patching an unrelated field leaves build_priority intact.
        let toggle_enabled: ProjectDispatchSettingsPatch =
            serde_json::from_str(r#"{"enabled":false}"#).unwrap();
        let kept = patch_project_dispatch_settings(&mut conn, "alpha", toggle_enabled, "admin")
            .expect("patch enabled");
        assert_eq!(kept.enabled, Some(false));
        assert_eq!(kept.build_priority, Some(BuildPriority::High));

        // Reading back from SQLite round-trips build_priority.
        let listed = list_project_dispatch_settings(&conn).expect("list project settings");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].project_slug, "alpha");
        assert_eq!(listed[0].build_priority, Some(BuildPriority::High));

        // Updating to Low overwrites the stored column.
        let set_low: ProjectDispatchSettingsPatch =
            serde_json::from_str(r#"{"build_priority":"low"}"#).unwrap();
        let low = patch_project_dispatch_settings(&mut conn, "alpha", set_low, "admin")
            .expect("set low build_priority");
        assert_eq!(low.build_priority, Some(BuildPriority::Low));

        // Explicit JSON null clears build_priority back to None.
        let clear: ProjectDispatchSettingsPatch =
            serde_json::from_str(r#"{"build_priority":null}"#).unwrap();
        let cleared = patch_project_dispatch_settings(&mut conn, "alpha", clear, "admin")
            .expect("clear build_priority");
        assert_eq!(cleared.build_priority, None);

        let listed_after = list_project_dispatch_settings(&conn).expect("list after clear");
        assert_eq!(listed_after[0].build_priority, None);
    }

    #[test]
    fn project_dispatch_settings_persists_validates_and_clears_daily_stall_wakeup_cap() {
        let mut conn = Connection::open_in_memory().unwrap();
        crate::schema::init_schema(&conn).unwrap();

        let set_cap: ProjectDispatchSettingsPatch =
            serde_json::from_str(r#"{"daily_stall_wakeup_cap":24}"#).unwrap();
        let updated = patch_project_dispatch_settings(&mut conn, "alpha", set_cap, "admin")
            .expect("set daily_stall_wakeup_cap");
        assert_eq!(updated.daily_stall_wakeup_cap, Some(24));

        // Zero means unlimited and persists distinctly from None (default 12).
        let set_unlimited: ProjectDispatchSettingsPatch =
            serde_json::from_str(r#"{"daily_stall_wakeup_cap":0}"#).unwrap();
        let unlimited = patch_project_dispatch_settings(&mut conn, "alpha", set_unlimited, "admin")
            .expect("set unlimited daily_stall_wakeup_cap");
        assert_eq!(unlimited.daily_stall_wakeup_cap, Some(0));

        // Exceeding MAX_DAILY_STALL_WAKEUP_CAP is rejected cleanly.
        let too_high: ProjectDispatchSettingsPatch =
            serde_json::from_str(r#"{"daily_stall_wakeup_cap":201}"#).unwrap();
        assert!(patch_project_dispatch_settings(&mut conn, "alpha", too_high, "admin").is_err());

        // Null resets back to default (None).
        let clear: ProjectDispatchSettingsPatch =
            serde_json::from_str(r#"{"daily_stall_wakeup_cap":null}"#).unwrap();
        let cleared = patch_project_dispatch_settings(&mut conn, "alpha", clear, "admin")
            .expect("clear daily_stall_wakeup_cap");
        assert_eq!(cleared.daily_stall_wakeup_cap, None);

        let listed = list_project_dispatch_settings(&conn).expect("list after clear");
        assert_eq!(listed[0].daily_stall_wakeup_cap, None);
    }
}
