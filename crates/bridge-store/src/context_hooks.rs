//! `SQLite` persistence for per-project context hook settings (`project_hook_settings`)
//! and per-run hook execution traces (`run_hook_traces`).

use std::collections::BTreeSet;

use bridge_core::{
    BridgeError, BridgeResult, HookExecutionTrace, HookPhase, HookRunStatus, HookTraceItem,
    MAX_HOOK_TRACE_ITEMS, MAX_RUN_HOOK_TRACES_PER_PROJECT, ProjectHookSetting, RecordHookTrace,
    UpdateProjectHookSetting, apply_hook_setting_patch, now_rfc3339, redact_secrets,
    validate_hook_id, validate_hook_setting_patch,
};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use uuid::Uuid;

use crate::helpers::{
    bool_to_i64, decode_json, encode_json, i64_to_bool, i64_to_u64, map_sqlite_err,
    parse_stored_enum, require_non_empty, u64_to_i64, usize_to_i64,
};

fn normalize_project_slug(raw: &str) -> BridgeResult<String> {
    if raw.chars().any(char::is_control) {
        return Err(BridgeError::InvalidInput(
            "project_slug must not contain control characters".to_string(),
        ));
    }
    let trimmed = require_non_empty("project_slug", raw)?;
    Ok(trimmed.to_ascii_lowercase())
}

fn validate_run_id(raw: &str) -> BridgeResult<String> {
    if raw.chars().any(char::is_control) {
        return Err(BridgeError::InvalidInput(
            "run_id must not contain control characters".to_string(),
        ));
    }
    let trimmed = require_non_empty("run_id", raw)?;
    Ok(trimmed.to_string())
}

fn row_to_hook_setting(row: &Row<'_>) -> BridgeResult<ProjectHookSetting> {
    let project_slug: String = row
        .get(0)
        .map_err(|err| map_sqlite_err("read project_hook_settings.project_slug", &err))?;
    let hook_id: String = row
        .get(1)
        .map_err(|err| map_sqlite_err("read project_hook_settings.hook_id", &err))?;
    let enabled_i64: i64 = row
        .get(2)
        .map_err(|err| map_sqlite_err("read project_hook_settings.enabled", &err))?;
    let priority_i64: Option<i64> = row
        .get(3)
        .map_err(|err| map_sqlite_err("read project_hook_settings.priority_override", &err))?;
    let priority_override = priority_i64
        .map(|v| {
            u16::try_from(v).map_err(|_| {
                BridgeError::Storage(format!(
                    "invalid stored project_hook_settings.priority_override: {v}"
                ))
            })
        })
        .transpose()?;
    let timeout_i64: Option<i64> = row
        .get(4)
        .map_err(|err| map_sqlite_err("read project_hook_settings.timeout_ms_override", &err))?;
    let timeout_ms_override = timeout_i64
        .map(|v| i64_to_u64("project_hook_settings.timeout_ms_override", v))
        .transpose()?;
    let budget_i64: Option<i64> = row
        .get(5)
        .map_err(|err| map_sqlite_err("read project_hook_settings.char_budget_override", &err))?;
    let char_budget_override = budget_i64
        .map(|v| {
            usize::try_from(v).map_err(|_| {
                BridgeError::Storage(format!(
                    "invalid stored project_hook_settings.char_budget_override: {v}"
                ))
            })
        })
        .transpose()?;
    let updated_at: String = row
        .get(6)
        .map_err(|err| map_sqlite_err("read project_hook_settings.updated_at", &err))?;

    Ok(ProjectHookSetting {
        project_slug,
        hook_id,
        enabled: i64_to_bool(enabled_i64),
        priority_override,
        timeout_ms_override,
        char_budget_override,
        updated_at,
    })
}

fn get_project_hook_setting(
    conn: &Connection,
    project_slug: &str,
    hook_id: &str,
) -> BridgeResult<Option<ProjectHookSetting>> {
    conn.query_row(
        "SELECT project_slug, hook_id, enabled, priority_override,
                timeout_ms_override, char_budget_override, updated_at
         FROM project_hook_settings
         WHERE project_slug = ?1 AND hook_id = ?2",
        params![project_slug, hook_id],
        |row| Ok(row_to_hook_setting(row)),
    )
    .optional()
    .map_err(|err| map_sqlite_err("query project_hook_settings", &err))?
    .transpose()
}

pub(crate) fn list_project_hook_settings(
    conn: &Connection,
    project_slug: &str,
) -> BridgeResult<Vec<ProjectHookSetting>> {
    let project_slug = normalize_project_slug(project_slug)?;
    let mut stmt = conn
        .prepare(
            "SELECT project_slug, hook_id, enabled, priority_override,
                    timeout_ms_override, char_budget_override, updated_at
             FROM project_hook_settings
             WHERE project_slug = ?1
             ORDER BY hook_id ASC",
        )
        .map_err(|err| map_sqlite_err("prepare list_project_hook_settings", &err))?;

    let rows = stmt
        .query_map(params![project_slug], |row| Ok(row_to_hook_setting(row)))
        .map_err(|err| map_sqlite_err("query list_project_hook_settings", &err))?;

    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|err| map_sqlite_err("read project_hook_settings row", &err))??);
    }
    Ok(out)
}

pub(crate) fn upsert_project_hook_setting(
    conn: &mut Connection,
    project_slug: &str,
    hook_id: &str,
    patch: &UpdateProjectHookSetting,
) -> BridgeResult<ProjectHookSetting> {
    let project_slug = normalize_project_slug(project_slug)?;
    let hook_id = validate_hook_id(hook_id)?;
    validate_hook_setting_patch(patch)?;

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin upsert_project_hook_setting tx", &err))?;

    let current = get_project_hook_setting(&tx, &project_slug, &hook_id)?
        .unwrap_or_else(|| ProjectHookSetting::default_enabled(&project_slug, &hook_id));
    let mut next = apply_hook_setting_patch(current, patch)?;
    next.updated_at = now_rfc3339();

    let priority_i64 = next.priority_override.map(i64::from);
    let timeout_i64 = next
        .timeout_ms_override
        .map(|v| u64_to_i64("timeout_ms_override", v))
        .transpose()?;
    let budget_i64 = next
        .char_budget_override
        .map(|v| usize_to_i64("char_budget_override", v))
        .transpose()?;

    tx.execute(
        "INSERT INTO project_hook_settings (
             project_slug, hook_id, enabled, priority_override,
             timeout_ms_override, char_budget_override, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT(project_slug, hook_id) DO UPDATE SET
             enabled = excluded.enabled,
             priority_override = excluded.priority_override,
             timeout_ms_override = excluded.timeout_ms_override,
             char_budget_override = excluded.char_budget_override,
             updated_at = excluded.updated_at",
        params![
            next.project_slug,
            next.hook_id,
            bool_to_i64(next.enabled),
            priority_i64,
            timeout_i64,
            budget_i64,
            next.updated_at,
        ],
    )
    .map_err(|err| map_sqlite_err("upsert project_hook_settings", &err))?;

    tx.commit()
        .map_err(|err| map_sqlite_err("commit upsert_project_hook_setting tx", &err))?;
    Ok(next)
}

pub(crate) fn delete_project_hook_setting(
    conn: &Connection,
    project_slug: &str,
    hook_id: &str,
) -> BridgeResult<bool> {
    let project_slug = normalize_project_slug(project_slug)?;
    let hook_id = validate_hook_id(hook_id)?;
    let deleted = conn
        .execute(
            "DELETE FROM project_hook_settings
             WHERE project_slug = ?1 AND hook_id = ?2",
            params![project_slug, hook_id],
        )
        .map_err(|err| map_sqlite_err("delete project_hook_settings", &err))?;
    Ok(deleted > 0)
}

fn sanitize_trace_items(items: &[HookTraceItem]) -> BridgeResult<Vec<HookTraceItem>> {
    let mut sanitized = Vec::with_capacity(items.len().min(MAX_HOOK_TRACE_ITEMS));
    for item in items.iter().take(MAX_HOOK_TRACE_ITEMS) {
        if let Some(score) = item.score
            && !score.is_finite()
        {
            return Err(BridgeError::InvalidInput(
                "hook trace item score must be finite".to_string(),
            ));
        }
        sanitized.push(HookTraceItem {
            item_id: redact_secrets(item.item_id.trim()),
            title: redact_secrets(item.title.trim()),
            kind: redact_secrets(item.kind.trim()),
            score: item.score,
            reason: redact_secrets(item.reason.trim()),
        });
    }
    Ok(sanitized)
}

fn upsert_single_trace(
    conn: &Connection,
    entry: &RecordHookTrace,
    now: &str,
) -> BridgeResult<HookExecutionTrace> {
    let project_slug = normalize_project_slug(&entry.project_slug)?;
    let run_id = validate_run_id(&entry.run_id)?;
    let hook_id = validate_hook_id(&entry.hook_id)?;
    let duration_ms_i64 = u64_to_i64("duration_ms", entry.duration_ms)?;
    let chars_injected_i64 = usize_to_i64("chars_injected", entry.chars_injected)?;
    let items = sanitize_trace_items(&entry.items)?;
    let items_json = encode_json("run_hook_traces.items_json", &items)?;
    let note = entry
        .note
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(redact_secrets);

    let existing_id: Option<String> = conn
        .query_row(
            "SELECT id FROM run_hook_traces
             WHERE project_slug = ?1
               AND run_id = ?2
               AND hook_id = ?3
               AND phase = ?4
             ORDER BY created_at DESC, rowid DESC
             LIMIT 1",
            params![project_slug, run_id, hook_id, entry.phase.as_str()],
            |row| row.get(0),
        )
        .optional()
        .map_err(|err| map_sqlite_err("lookup existing run_hook_traces row", &err))?;

    let id = if let Some(existing_id) = existing_id {
        conn.execute(
            "UPDATE run_hook_traces
             SET status = ?2,
                 duration_ms = ?3,
                 cache_hit = ?4,
                 chars_injected = ?5,
                 items_json = ?6,
                 note = ?7,
                 created_at = ?8
             WHERE id = ?1 AND project_slug = ?9",
            params![
                existing_id,
                entry.status.as_str(),
                duration_ms_i64,
                bool_to_i64(entry.cache_hit),
                chars_injected_i64,
                items_json,
                note,
                now,
                project_slug,
            ],
        )
        .map_err(|err| map_sqlite_err("update existing run_hook_traces row", &err))?;
        existing_id
    } else {
        let new_id = Uuid::new_v4().to_string();
        conn.execute(
            "INSERT INTO run_hook_traces (
                 id, project_slug, run_id, hook_id, phase, status,
                 duration_ms, cache_hit, chars_injected, items_json, note, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                new_id,
                project_slug,
                run_id,
                hook_id,
                entry.phase.as_str(),
                entry.status.as_str(),
                duration_ms_i64,
                bool_to_i64(entry.cache_hit),
                chars_injected_i64,
                items_json,
                note,
                now,
            ],
        )
        .map_err(|err| map_sqlite_err("insert run_hook_traces row", &err))?;
        new_id
    };

    Ok(HookExecutionTrace {
        id,
        project_slug,
        run_id,
        hook_id,
        phase: entry.phase,
        status: entry.status,
        duration_ms: entry.duration_ms,
        cache_hit: entry.cache_hit,
        chars_injected: entry.chars_injected,
        items,
        note,
        created_at: now.to_string(),
    })
}

pub(crate) fn record_hook_traces(
    conn: &mut Connection,
    entries: &[RecordHookTrace],
) -> BridgeResult<Vec<HookExecutionTrace>> {
    if entries.is_empty() {
        return Ok(Vec::new());
    }

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin record_hook_traces tx", &err))?;

    let now = now_rfc3339();
    let mut recorded: Vec<HookExecutionTrace> = Vec::with_capacity(entries.len());
    let mut touched_projects = BTreeSet::new();

    for entry in entries {
        let trace = upsert_single_trace(&tx, entry, &now)?;
        touched_projects.insert(trace.project_slug.clone());
        if let Some(pos) = recorded.iter().position(|prev| prev.id == trace.id) {
            recorded[pos] = trace;
        } else {
            recorded.push(trace);
        }
    }

    let retain_limit = usize_to_i64("run_hook_traces.limit", MAX_RUN_HOOK_TRACES_PER_PROJECT)?;
    for slug in touched_projects {
        let count: i64 = tx
            .query_row(
                "SELECT COUNT(*) FROM run_hook_traces WHERE project_slug = ?1",
                params![slug],
                |row| row.get(0),
            )
            .map_err(|err| map_sqlite_err("count run_hook_traces for prune", &err))?;
        if count > retain_limit {
            tx.execute(
                "DELETE FROM run_hook_traces
                 WHERE project_slug = ?1
                   AND rowid NOT IN (
                       SELECT rowid FROM run_hook_traces
                       WHERE project_slug = ?1
                       ORDER BY created_at DESC, rowid DESC
                       LIMIT ?2
                   )",
                params![slug, retain_limit],
            )
            .map_err(|err| map_sqlite_err("prune run_hook_traces", &err))?;
        }
    }

    tx.commit()
        .map_err(|err| map_sqlite_err("commit record_hook_traces tx", &err))?;
    Ok(recorded)
}

fn row_to_hook_trace(row: &Row<'_>) -> BridgeResult<HookExecutionTrace> {
    let id: String = row
        .get(0)
        .map_err(|err| map_sqlite_err("read run_hook_traces.id", &err))?;
    let project_slug: String = row
        .get(1)
        .map_err(|err| map_sqlite_err("read run_hook_traces.project_slug", &err))?;
    let run_id: String = row
        .get(2)
        .map_err(|err| map_sqlite_err("read run_hook_traces.run_id", &err))?;
    let hook_id: String = row
        .get(3)
        .map_err(|err| map_sqlite_err("read run_hook_traces.hook_id", &err))?;
    let phase_raw: String = row
        .get(4)
        .map_err(|err| map_sqlite_err("read run_hook_traces.phase", &err))?;
    let phase = parse_stored_enum::<HookPhase>("run_hook_traces.phase", &phase_raw)?;
    let status_raw: String = row
        .get(5)
        .map_err(|err| map_sqlite_err("read run_hook_traces.status", &err))?;
    let status = parse_stored_enum::<HookRunStatus>("run_hook_traces.status", &status_raw)?;
    let duration_ms_i64: i64 = row
        .get(6)
        .map_err(|err| map_sqlite_err("read run_hook_traces.duration_ms", &err))?;
    let duration_ms = i64_to_u64("run_hook_traces.duration_ms", duration_ms_i64)?;
    let cache_hit_i64: i64 = row
        .get(7)
        .map_err(|err| map_sqlite_err("read run_hook_traces.cache_hit", &err))?;
    let chars_injected_i64: i64 = row
        .get(8)
        .map_err(|err| map_sqlite_err("read run_hook_traces.chars_injected", &err))?;
    let chars_injected = usize::try_from(chars_injected_i64).map_err(|_| {
        BridgeError::Storage(format!(
            "invalid stored run_hook_traces.chars_injected: {chars_injected_i64}"
        ))
    })?;
    let items_raw: String = row
        .get(9)
        .map_err(|err| map_sqlite_err("read run_hook_traces.items_json", &err))?;
    let items: Vec<HookTraceItem> = decode_json("run_hook_traces.items_json", &items_raw)?;
    let note: Option<String> = row
        .get(10)
        .map_err(|err| map_sqlite_err("read run_hook_traces.note", &err))?;
    let created_at: String = row
        .get(11)
        .map_err(|err| map_sqlite_err("read run_hook_traces.created_at", &err))?;

    Ok(HookExecutionTrace {
        id,
        project_slug,
        run_id,
        hook_id,
        phase,
        status,
        duration_ms,
        cache_hit: i64_to_bool(cache_hit_i64),
        chars_injected,
        items,
        note,
        created_at,
    })
}

pub(crate) fn list_run_hook_traces(
    conn: &Connection,
    run_id: &str,
) -> BridgeResult<Vec<HookExecutionTrace>> {
    let run_id = run_id.trim();
    if run_id.is_empty() {
        return Ok(Vec::new());
    }

    let mut stmt = conn
        .prepare(
            "SELECT id, project_slug, run_id, hook_id, phase, status,
                    duration_ms, cache_hit, chars_injected, items_json, note, created_at
             FROM run_hook_traces
             WHERE run_id = ?1
             ORDER BY created_at ASC, rowid ASC, id ASC",
        )
        .map_err(|err| map_sqlite_err("prepare list_run_hook_traces", &err))?;

    let rows = stmt
        .query_map(params![run_id], |row| Ok(row_to_hook_trace(row)))
        .map_err(|err| map_sqlite_err("query list_run_hook_traces", &err))?;

    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|err| map_sqlite_err("read run_hook_traces row", &err))??);
    }
    Ok(out)
}
