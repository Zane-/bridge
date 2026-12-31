//! `SQLite` persistence for project autopilot rules and capped trigger audit runs.

use bridge_core::{
    AutopilotAction, AutopilotRule, AutopilotRun, AutopilotRunOutcome, AutopilotTrigger,
    BridgeError, BridgeResult, CreateAutopilotRule, MAX_AUTOPILOT_RULES_PER_PROJECT,
    MAX_AUTOPILOT_RUNS_PER_RULE, RecordAutopilotRun, UpdateAutopilotRule, now_rfc3339,
    validate_autopilot_spec,
};
use rusqlite::{Connection, OptionalExtension, Row, params};
use uuid::Uuid;

use crate::helpers::{
    i64_to_u64, map_sqlite_err, parse_stored_enum, require_non_empty, u64_to_i64, usize_to_i64,
};

const RULE_COLUMNS: &str = "id, project_slug, name, description, enabled, trigger_kind, \
     schedule_interval_mins, action_kind, target_agent, channel, prompt_template, \
     cooldown_secs, created_by, last_fired_at, last_fire_summary, fire_count, \
     created_at, updated_at";

const RUN_COLUMNS: &str =
    "id, rule_id, project_slug, trigger_ref, scope_key, outcome, summary, created_at";

fn row_to_rule(row: &Row<'_>) -> BridgeResult<AutopilotRule> {
    let get_str = |idx: usize, name: &str| -> BridgeResult<String> {
        row.get(idx)
            .map_err(|err| map_sqlite_err(&format!("read autopilot_rules.{name}"), &err))
    };
    let get_opt_str = |idx: usize, name: &str| -> BridgeResult<Option<String>> {
        row.get(idx)
            .map_err(|err| map_sqlite_err(&format!("read autopilot_rules.{name}"), &err))
    };
    let enabled: i64 = row
        .get(4)
        .map_err(|err| map_sqlite_err("read autopilot_rules.enabled", &err))?;
    let trigger_raw = get_str(5, "trigger_kind")?;
    let schedule_raw: Option<i64> = row
        .get(6)
        .map_err(|err| map_sqlite_err("read autopilot_rules.schedule_interval_mins", &err))?;
    let schedule_interval_mins = schedule_raw
        .map(|v| {
            u32::try_from(v).map_err(|_| {
                BridgeError::Storage(format!(
                    "autopilot_rules.schedule_interval_mins out of range: {v}"
                ))
            })
        })
        .transpose()?;
    let action_raw = get_str(7, "action_kind")?;
    let cooldown_raw: i64 = row
        .get(11)
        .map_err(|err| map_sqlite_err("read autopilot_rules.cooldown_secs", &err))?;
    let fire_count_raw: i64 = row
        .get(15)
        .map_err(|err| map_sqlite_err("read autopilot_rules.fire_count", &err))?;

    Ok(AutopilotRule {
        id: get_str(0, "id")?,
        project_slug: get_str(1, "project_slug")?,
        name: get_str(2, "name")?,
        description: get_str(3, "description")?,
        enabled: enabled != 0,
        trigger: parse_stored_enum::<AutopilotTrigger>(
            "autopilot_rules.trigger_kind",
            &trigger_raw,
        )?,
        schedule_interval_mins,
        action: parse_stored_enum::<AutopilotAction>("autopilot_rules.action_kind", &action_raw)?,
        target_agent: get_opt_str(8, "target_agent")?,
        channel: get_str(9, "channel")?,
        prompt_template: get_str(10, "prompt_template")?,
        cooldown_secs: i64_to_u64("autopilot_rules.cooldown_secs", cooldown_raw)?,
        created_by: get_str(12, "created_by")?,
        last_fired_at: get_opt_str(13, "last_fired_at")?,
        last_fire_summary: get_opt_str(14, "last_fire_summary")?,
        fire_count: i64_to_u64("autopilot_rules.fire_count", fire_count_raw)?,
        created_at: get_str(16, "created_at")?,
        updated_at: get_str(17, "updated_at")?,
    })
}

fn row_to_run(row: &Row<'_>) -> BridgeResult<AutopilotRun> {
    let get_str = |idx: usize, name: &str| -> BridgeResult<String> {
        row.get(idx)
            .map_err(|err| map_sqlite_err(&format!("read autopilot_runs.{name}"), &err))
    };
    let outcome_raw = get_str(5, "outcome")?;
    Ok(AutopilotRun {
        id: get_str(0, "id")?,
        rule_id: get_str(1, "rule_id")?,
        project_slug: get_str(2, "project_slug")?,
        trigger_ref: get_str(3, "trigger_ref")?,
        scope_key: get_str(4, "scope_key")?,
        outcome: parse_stored_enum::<AutopilotRunOutcome>("autopilot_runs.outcome", &outcome_raw)?,
        summary: get_str(6, "summary")?,
        created_at: get_str(7, "created_at")?,
    })
}

pub(crate) fn get_autopilot_rule(
    conn: &Connection,
    rule_id: &str,
) -> BridgeResult<Option<AutopilotRule>> {
    conn.query_row(
        &format!("SELECT {RULE_COLUMNS} FROM autopilot_rules WHERE id = ?1"),
        params![rule_id.trim()],
        |row| Ok(row_to_rule(row)),
    )
    .optional()
    .map_err(|err| map_sqlite_err("query autopilot_rules", &err))?
    .transpose()
}

pub(crate) fn list_autopilot_rules(
    conn: &Connection,
    project_slug: Option<&str>,
) -> BridgeResult<Vec<AutopilotRule>> {
    let mut out = Vec::new();
    if let Some(slug) = project_slug.map(str::trim).filter(|s| !s.is_empty()) {
        let mut stmt = conn
            .prepare(&format!(
                "SELECT {RULE_COLUMNS} FROM autopilot_rules
                 WHERE project_slug = ?1
                 ORDER BY created_at ASC, id ASC"
            ))
            .map_err(|err| map_sqlite_err("prepare list_autopilot_rules", &err))?;
        let rows = stmt
            .query_map(params![slug.to_ascii_lowercase()], |row| {
                Ok(row_to_rule(row))
            })
            .map_err(|err| map_sqlite_err("query list_autopilot_rules", &err))?;
        for row in rows {
            out.push(row.map_err(|err| map_sqlite_err("read autopilot_rule row", &err))??);
        }
    } else {
        let mut stmt = conn
            .prepare(&format!(
                "SELECT {RULE_COLUMNS} FROM autopilot_rules
                 ORDER BY project_slug ASC, created_at ASC, id ASC"
            ))
            .map_err(|err| map_sqlite_err("prepare list_all_autopilot_rules", &err))?;
        let rows = stmt
            .query_map([], |row| Ok(row_to_rule(row)))
            .map_err(|err| map_sqlite_err("query list_all_autopilot_rules", &err))?;
        for row in rows {
            out.push(row.map_err(|err| map_sqlite_err("read autopilot_rule row", &err))??);
        }
    }
    Ok(out)
}

pub(crate) fn create_autopilot_rule(
    conn: &Connection,
    input: &CreateAutopilotRule,
) -> BridgeResult<AutopilotRule> {
    let project_slug = require_non_empty("project_slug", &input.project_slug)?.to_ascii_lowercase();
    let created_by = require_non_empty("created_by", &input.created_by)?.to_string();

    let existing_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM autopilot_rules WHERE project_slug = ?1",
            params![project_slug],
            |row| row.get(0),
        )
        .map_err(|err| map_sqlite_err("count autopilot_rules", &err))?;
    if usize::try_from(existing_count).unwrap_or(0) >= MAX_AUTOPILOT_RULES_PER_PROJECT {
        return Err(BridgeError::InvalidInput(format!(
            "project '{project_slug}' may have at most {MAX_AUTOPILOT_RULES_PER_PROJECT} autopilot rules"
        )));
    }

    let spec = validate_autopilot_spec(
        &input.name,
        &input.description,
        input.trigger,
        input.schedule_interval_mins,
        input.action,
        input.target_agent.as_deref(),
        input.channel.as_deref(),
        &input.prompt_template,
        input.cooldown_secs,
    )?;

    let id = Uuid::new_v4().to_string();
    let now = now_rfc3339();
    conn.execute(
        "INSERT INTO autopilot_rules (
            id, project_slug, name, description, enabled, trigger_kind,
            schedule_interval_mins, action_kind, target_agent, channel,
            prompt_template, cooldown_secs, created_by, fire_count, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, 0, ?14, ?15)",
        params![
            id,
            project_slug,
            spec.name,
            spec.description,
            i64::from(input.enabled),
            spec.trigger.as_str(),
            spec.schedule_interval_mins.map(i64::from),
            spec.action.as_str(),
            spec.target_agent,
            spec.channel,
            spec.prompt_template,
            u64_to_i64("cooldown_secs", spec.cooldown_secs)?,
            created_by,
            now,
            now,
        ],
    )
    .map_err(|err| map_sqlite_err("insert autopilot_rules", &err))?;

    get_autopilot_rule(conn, &id)?
        .ok_or_else(|| BridgeError::Storage("autopilot rule vanished after insert".to_string()))
}

pub(crate) fn update_autopilot_rule(
    conn: &Connection,
    rule_id: &str,
    patch: &UpdateAutopilotRule,
) -> BridgeResult<AutopilotRule> {
    let current = get_autopilot_rule(conn, rule_id)?
        .ok_or_else(|| BridgeError::NotFound(format!("autopilot rule '{rule_id}'")))?;

    let next_name = patch.name.as_deref().unwrap_or(&current.name);
    let next_desc = patch.description.as_deref().unwrap_or(&current.description);
    let next_enabled = patch.enabled.unwrap_or(current.enabled);
    let next_trigger = patch.trigger.unwrap_or(current.trigger);
    let next_schedule = match patch.schedule_interval_mins {
        Some(v) => v,
        None => current.schedule_interval_mins,
    };
    let next_action = patch.action.unwrap_or(current.action);
    let next_target = match patch.target_agent.as_ref() {
        Some(v) => v.as_deref(),
        None => current.target_agent.as_deref(),
    };
    let next_channel = patch.channel.as_deref().unwrap_or(&current.channel);
    let next_prompt = patch
        .prompt_template
        .as_deref()
        .unwrap_or(&current.prompt_template);
    let next_cooldown = patch.cooldown_secs.unwrap_or(current.cooldown_secs);

    let spec = validate_autopilot_spec(
        next_name,
        next_desc,
        next_trigger,
        next_schedule,
        next_action,
        next_target,
        Some(next_channel),
        next_prompt,
        Some(next_cooldown),
    )?;

    let now = now_rfc3339();
    conn.execute(
        "UPDATE autopilot_rules
         SET name = ?2, description = ?3, enabled = ?4, trigger_kind = ?5,
             schedule_interval_mins = ?6, action_kind = ?7, target_agent = ?8,
             channel = ?9, prompt_template = ?10, cooldown_secs = ?11, updated_at = ?12
         WHERE id = ?1",
        params![
            current.id,
            spec.name,
            spec.description,
            i64::from(next_enabled),
            spec.trigger.as_str(),
            spec.schedule_interval_mins.map(i64::from),
            spec.action.as_str(),
            spec.target_agent,
            spec.channel,
            spec.prompt_template,
            u64_to_i64("cooldown_secs", spec.cooldown_secs)?,
            now,
        ],
    )
    .map_err(|err| map_sqlite_err("update autopilot_rules", &err))?;

    get_autopilot_rule(conn, &current.id)?
        .ok_or_else(|| BridgeError::Storage("autopilot rule vanished after update".to_string()))
}

pub(crate) fn delete_autopilot_rule(conn: &Connection, rule_id: &str) -> BridgeResult<String> {
    let existing = get_autopilot_rule(conn, rule_id)?
        .ok_or_else(|| BridgeError::NotFound(format!("autopilot rule '{rule_id}'")))?;
    conn.execute(
        "DELETE FROM autopilot_rules WHERE id = ?1",
        params![existing.id],
    )
    .map_err(|err| map_sqlite_err("delete autopilot_rules", &err))?;
    Ok(existing.project_slug)
}

pub(crate) fn record_autopilot_run(
    conn: &Connection,
    input: &RecordAutopilotRun,
) -> BridgeResult<(AutopilotRun, AutopilotRule)> {
    let rule = get_autopilot_rule(conn, &input.rule_id)?
        .ok_or_else(|| BridgeError::NotFound(format!("autopilot rule '{}'", input.rule_id)))?;
    let id = Uuid::new_v4().to_string();
    let now = now_rfc3339();
    let trigger_ref = input.trigger_ref.trim().to_string();
    let scope_key = input.scope_key.trim().to_string();
    let summary = input.summary.trim().to_string();

    conn.execute(
        "INSERT INTO autopilot_runs (id, rule_id, project_slug, trigger_ref, scope_key, outcome, summary, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            id,
            rule.id,
            rule.project_slug,
            trigger_ref,
            scope_key,
            input.outcome.as_str(),
            summary,
            now,
        ],
    )
    .map_err(|err| map_sqlite_err("insert autopilot_runs", &err))?;

    if input.outcome == AutopilotRunOutcome::Fired {
        conn.execute(
            "INSERT OR IGNORE INTO autopilot_fired_refs (rule_id, trigger_ref, fired_at)
             VALUES (?1, ?2, ?3)",
            params![rule.id, trigger_ref, now],
        )
        .map_err(|err| map_sqlite_err("insert autopilot_fired_refs", &err))?;
        conn.execute(
            "UPDATE autopilot_rules
             SET last_fired_at = ?2, last_fire_summary = ?3, fire_count = fire_count + 1, updated_at = ?2
             WHERE id = ?1",
            params![rule.id, now, summary],
        )
        .map_err(|err| map_sqlite_err("update autopilot_rules on fire", &err))?;
    } else {
        conn.execute(
            "UPDATE autopilot_rules
             SET last_fire_summary = ?2, updated_at = ?3
             WHERE id = ?1",
            params![rule.id, summary, now],
        )
        .map_err(|err| map_sqlite_err("update autopilot_rules summary", &err))?;
    }

    // Keep audit history bounded per rule.
    conn.execute(
        "DELETE FROM autopilot_runs
         WHERE rule_id = ?1
           AND id NOT IN (
               SELECT id FROM autopilot_runs
               WHERE rule_id = ?1
               ORDER BY created_at DESC, rowid DESC
               LIMIT ?2
           )",
        params![
            rule.id,
            usize_to_i64("max_autopilot_runs", MAX_AUTOPILOT_RUNS_PER_RULE)?
        ],
    )
    .map_err(|err| map_sqlite_err("prune autopilot_runs", &err))?;

    let saved_run = conn
        .query_row(
            &format!("SELECT {RUN_COLUMNS} FROM autopilot_runs WHERE id = ?1"),
            params![id],
            |row| Ok(row_to_run(row)),
        )
        .map_err(|err| map_sqlite_err("read inserted autopilot_run", &err))??;
    let updated_rule = get_autopilot_rule(conn, &rule.id)?
        .ok_or_else(|| BridgeError::Storage("autopilot rule vanished after run".to_string()))?;

    Ok((saved_run, updated_rule))
}

pub(crate) fn list_autopilot_runs(
    conn: &Connection,
    rule_id: &str,
    limit: usize,
) -> BridgeResult<Vec<AutopilotRun>> {
    let clamped = limit.clamp(1, MAX_AUTOPILOT_RUNS_PER_RULE);
    let mut stmt = conn
        .prepare(&format!(
            "SELECT {RUN_COLUMNS} FROM autopilot_runs
             WHERE rule_id = ?1
             ORDER BY created_at DESC, rowid DESC
             LIMIT ?2"
        ))
        .map_err(|err| map_sqlite_err("prepare list_autopilot_runs", &err))?;
    let rows = stmt
        .query_map(
            params![rule_id.trim(), usize_to_i64("limit", clamped)?],
            |row| Ok(row_to_run(row)),
        )
        .map_err(|err| map_sqlite_err("query list_autopilot_runs", &err))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|err| map_sqlite_err("read autopilot_run row", &err))??);
    }
    Ok(out)
}

pub(crate) fn has_fired_autopilot_trigger_ref(
    conn: &Connection,
    rule_id: &str,
    trigger_ref: &str,
) -> BridgeResult<bool> {
    let exists: i64 = conn
        .query_row(
            "SELECT EXISTS(
                SELECT 1 FROM autopilot_fired_refs
                WHERE rule_id = ?1 AND trigger_ref = ?2
             )",
            params![rule_id.trim(), trigger_ref.trim()],
            |row| row.get(0),
        )
        .map_err(|err| map_sqlite_err("check autopilot trigger_ref dedupe", &err))?;
    Ok(exists != 0)
}

pub(crate) fn has_recorded_autopilot_outcome(
    conn: &Connection,
    rule_id: &str,
    trigger_ref: &str,
    outcome: AutopilotRunOutcome,
) -> BridgeResult<bool> {
    let exists: i64 = conn
        .query_row(
            "SELECT EXISTS(
                SELECT 1 FROM autopilot_runs
                WHERE rule_id = ?1 AND trigger_ref = ?2 AND outcome = ?3
             )",
            params![rule_id.trim(), trigger_ref.trim(), outcome.as_str()],
            |row| row.get(0),
        )
        .map_err(|err| map_sqlite_err("check autopilot recorded outcome", &err))?;
    Ok(exists != 0)
}

pub(crate) fn last_autopilot_fired_at_for_scope(
    conn: &Connection,
    rule_id: &str,
    scope_key: &str,
) -> BridgeResult<Option<String>> {
    conn.query_row(
        "SELECT created_at FROM autopilot_runs
         WHERE rule_id = ?1 AND scope_key = ?2 AND outcome = 'fired'
         ORDER BY created_at DESC, rowid DESC
         LIMIT 1",
        params![rule_id.trim(), scope_key.trim()],
        |row| row.get::<_, String>(0),
    )
    .optional()
    .map_err(|err| map_sqlite_err("query last autopilot fired_at for scope", &err))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::schema::init_schema;

    fn test_conn() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        init_schema(&conn).unwrap();
        conn
    }

    #[test]
    fn crud_dedupe_and_fire_counts() {
        let conn = test_conn();
        let created = create_autopilot_rule(
            &conn,
            &CreateAutopilotRule {
                project_slug: "bridge".to_string(),
                name: "Auto-verify PRs".to_string(),
                description: "Run hub suites on new heads".to_string(),
                enabled: true,
                trigger: AutopilotTrigger::PrHeadUpdated,
                schedule_interval_mins: None,
                action: AutopilotAction::RunVerify,
                target_agent: None,
                channel: Some("reviews".to_string()),
                prompt_template: String::new(),
                cooldown_secs: Some(60),
                created_by: "zane".to_string(),
            },
        )
        .unwrap();
        assert_eq!(created.fire_count, 0);
        assert!(created.last_fired_at.is_none());

        let listed = list_autopilot_rules(&conn, Some("bridge")).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, created.id);

        assert!(!has_fired_autopilot_trigger_ref(&conn, &created.id, "pr:1:abc").unwrap());

        let (run, updated) = record_autopilot_run(
            &conn,
            &RecordAutopilotRun {
                rule_id: created.id.clone(),
                project_slug: "bridge".to_string(),
                trigger_ref: "pr:1:abc".to_string(),
                scope_key: "item:1".to_string(),
                outcome: AutopilotRunOutcome::Fired,
                summary: "Started 2 suites".to_string(),
            },
        )
        .unwrap();
        assert_eq!(run.outcome, AutopilotRunOutcome::Fired);
        assert_eq!(updated.fire_count, 1);
        assert!(updated.last_fired_at.is_some());
        assert!(has_fired_autopilot_trigger_ref(&conn, &created.id, "pr:1:abc").unwrap());
        assert!(
            last_autopilot_fired_at_for_scope(&conn, &created.id, "item:1")
                .unwrap()
                .is_some()
        );
        assert!(
            last_autopilot_fired_at_for_scope(&conn, &created.id, "item:other")
                .unwrap()
                .is_none()
        );

        // Even after >200 subsequent skip rows prune autopilot_runs, fired dedupe stays intact!
        for i in 0..=MAX_AUTOPILOT_RUNS_PER_RULE {
            record_autopilot_run(
                &conn,
                &RecordAutopilotRun {
                    rule_id: created.id.clone(),
                    project_slug: "bridge".to_string(),
                    trigger_ref: format!("pr:skip:{i}"),
                    scope_key: "item:skip".to_string(),
                    outcome: AutopilotRunOutcome::SkippedPaused,
                    summary: "Dispatcher paused".to_string(),
                },
            )
            .unwrap();
        }
        assert!(has_fired_autopilot_trigger_ref(&conn, &created.id, "pr:1:abc").unwrap());
        assert!(
            has_recorded_autopilot_outcome(
                &conn,
                &created.id,
                "pr:skip:10",
                AutopilotRunOutcome::SkippedPaused
            )
            .unwrap()
        );

        let runs = list_autopilot_runs(&conn, &created.id, 250).unwrap();
        assert_eq!(runs.len(), MAX_AUTOPILOT_RUNS_PER_RULE);

        let toggled = update_autopilot_rule(
            &conn,
            &created.id,
            &UpdateAutopilotRule {
                enabled: Some(false),
                ..UpdateAutopilotRule::default()
            },
        )
        .unwrap();
        assert!(!toggled.enabled);

        let deleted_project = delete_autopilot_rule(&conn, &created.id).unwrap();
        assert_eq!(deleted_project, "bridge");
        assert!(get_autopilot_rule(&conn, &created.id).unwrap().is_none());
    }

    #[test]
    fn persists_checks_triggers_and_auto_merge_action() {
        let conn = test_conn();
        let auto_merge = create_autopilot_rule(
            &conn,
            &CreateAutopilotRule {
                project_slug: "bridge".to_string(),
                name: "Auto-merge on green checks".to_string(),
                description: String::new(),
                enabled: true,
                trigger: AutopilotTrigger::ChecksPassed,
                schedule_interval_mins: None,
                action: AutopilotAction::AutoMerge,
                target_agent: None,
                channel: None,
                prompt_template: String::new(),
                cooldown_secs: Some(60),
                created_by: "admin".to_string(),
            },
        )
        .unwrap();
        assert_eq!(auto_merge.trigger, AutopilotTrigger::ChecksPassed);
        assert_eq!(auto_merge.action, AutopilotAction::AutoMerge);
        assert_eq!(
            get_autopilot_rule(&conn, &auto_merge.id).unwrap(),
            Some(auto_merge)
        );

        let wake_failed = create_autopilot_rule(
            &conn,
            &CreateAutopilotRule {
                project_slug: "bridge".to_string(),
                name: "Wake author on CI failure".to_string(),
                description: String::new(),
                enabled: true,
                trigger: AutopilotTrigger::ChecksFailed,
                schedule_interval_mins: None,
                action: AutopilotAction::PostWakeup,
                target_agent: Some("author".to_string()),
                channel: Some("reviews".to_string()),
                prompt_template: "Checks failed on PR #{pr}".to_string(),
                cooldown_secs: Some(60),
                created_by: "admin".to_string(),
            },
        )
        .unwrap();
        assert_eq!(wake_failed.trigger, AutopilotTrigger::ChecksFailed);
        assert_eq!(wake_failed.action, AutopilotAction::PostWakeup);

        assert!(
            create_autopilot_rule(
                &conn,
                &CreateAutopilotRule {
                    project_slug: "bridge".to_string(),
                    name: "Invalid merge on failed checks".to_string(),
                    description: String::new(),
                    enabled: true,
                    trigger: AutopilotTrigger::ChecksFailed,
                    schedule_interval_mins: None,
                    action: AutopilotAction::AutoMerge,
                    target_agent: None,
                    channel: None,
                    prompt_template: String::new(),
                    cooldown_secs: Some(60),
                    created_by: "admin".to_string(),
                },
            )
            .is_err()
        );

        assert!(
            create_autopilot_rule(
                &conn,
                &CreateAutopilotRule {
                    project_slug: "bridge".to_string(),
                    name: "Invalid merge on schedule".to_string(),
                    description: String::new(),
                    enabled: true,
                    trigger: AutopilotTrigger::Schedule,
                    schedule_interval_mins: Some(15),
                    action: AutopilotAction::AutoMerge,
                    target_agent: None,
                    channel: None,
                    prompt_template: String::new(),
                    cooldown_secs: Some(60),
                    created_by: "admin".to_string(),
                },
            )
            .is_err()
        );
    }
}
