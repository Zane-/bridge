//! SQLite persistence for repeatable multi-agent Goal Meetings, checklist step sign-off
//! submissions, structured Goal Experiments, and daily budget auto-resume.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use bridge_core::{
    AdvanceGoalMeeting, AgentRole, ApprovalKind, ApprovalOptionInput, ApprovalOptionSpec,
    ApprovalRequest, ApprovalState, BridgeError, BridgeResult, CreateApproval, CreateGoalMeeting,
    DEFAULT_GOAL_EXPERIMENTS_LIMIT, DEFAULT_GOAL_MEETINGS_LIMIT, GOAL_STEP_SIGNOFF_ACTION_KIND,
    GOAL_STEP_SIGNOFF_APPROVE_OPTION, GOAL_STEP_SIGNOFF_DEFER_OPTION,
    GOAL_STEP_SIGNOFF_ITERATE_OPTION, Goal, GoalCrewMember, GoalEvidence, GoalExperiment,
    GoalExperimentStatus, GoalKind, GoalMeeting, GoalMeetingConfig, GoalMeetingPostMode,
    GoalMeetingRecap, GoalMeetingScheduleKind, GoalMeetingStatus, GoalMeetingTriggerKind,
    GoalStatus, GoalStepDecisionOutcome, GoalStepSubmission, GoalStepSubmissionStatus,
    MAX_GOAL_ATTACHMENT_IDS, MAX_GOAL_CHECKLIST_PROOF_CHARS, MAX_GOAL_EXPERIMENT_HYPOTHESIS_CHARS,
    MAX_GOAL_EXPERIMENT_NOTES_CHARS, MAX_GOAL_EXPERIMENT_TITLE_CHARS, MAX_GOAL_EXPERIMENTS_LIMIT,
    MAX_GOAL_MEETING_CONFIGS_PER_GOAL, MAX_GOAL_MEETINGS_LIMIT, MAX_GOAL_STEP_ITEM_IDS,
    MAX_GOAL_STEP_PROOF_CHARS, MAX_GOAL_STEP_SUMMARY_CHARS, MessageSource, SYSTEM_AUTHOR_ID,
    SubmitGoalStep, UpsertGoalExperiment, UpsertGoalMeetingConfig, goal_step_signoff_target,
    goal_target_met, normalize_goal_crew, now_rfc3339, thread_channel, validate_finite_number,
    validate_goal_meeting_config, validate_meeting_agenda, validate_meeting_bounds,
    validate_meeting_title, validate_target_date,
};
use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params, params_from_iter};
use uuid::Uuid;

use crate::approvals::{
    cancel_pending_goal_decision_cards_in_tx, create_approval_in_tx, fetch_approval_by_id,
};
use crate::goals::{
    EVIDENCE_COLUMNS, GOAL_COLUMNS, attach_links_by_ids, attach_live_turn_usage, clean_opt_bounded,
    ensure_same_project_target, fetch_goal_raw, list_goal_links, row_to_evidence, row_to_goal,
    validate_max_len,
};
use crate::helpers::{
    bool_to_i64, decode_json, encode_json, i64_to_bool, i64_to_u64, map_sqlite_err,
    parse_stored_enum, require_non_empty, u64_to_i64, usize_to_i64,
};
use crate::messages::PostedMessageOutcome;
use crate::threads::fetch_thread_by_id;

const CONFIG_COLUMNS: &str = "id, goal_id, title, enabled, schedule_kind, interval_mins, \
     participants_json, scribe_agent_id, agenda_prompt, discussion_rounds, max_turns, \
     allow_actions, post_mode, last_run_at, created_at, updated_at";

const MEETING_COLUMNS: &str = "id, goal_id, config_id, project_slug, title, trigger_kind, \
     trigger_ref, status, post_mode, transcript_thread_id, recap_message_seq, participants_json, \
     scribe_agent_id, agenda_prompt, allow_actions, discussion_rounds, max_turns, current_round, \
     speaker_index, turns_taken, active_run_id, recap_json, started_at, completed_at, error";

const SUBMISSION_COLUMNS: &str = "id, goal_id, checklist_item_id, project_slug, submitted_by, \
     summary, proof, attachment_ids_json, item_ids_json, approval_id, status, reviewer_notes, \
     created_at, decided_at";

const EXPERIMENT_COLUMNS: &str = "id, goal_id, project_slug, title, hypothesis, status, branch, \
     item_id, pr_number, baseline_value, result_value, delta, attachment_ids_json, outcome_notes, \
     memory_id, proposed_by, created_at, updated_at";

const STEP_SIGNOFF_TTL_SECS: u64 = 7 * 86_400;

fn read_u8(row: &Row<'_>, idx: usize, col: &str) -> BridgeResult<u8> {
    let raw: i64 = row
        .get(idx)
        .map_err(|err| map_sqlite_err(&format!("read {col}"), &err))?;
    u8::try_from(raw).map_err(|_| BridgeError::Storage(format!("{col} out of range: {raw}")))
}

fn read_u32(row: &Row<'_>, idx: usize, col: &str) -> BridgeResult<u32> {
    let raw: i64 = row
        .get(idx)
        .map_err(|err| map_sqlite_err(&format!("read {col}"), &err))?;
    u32::try_from(raw).map_err(|_| BridgeError::Storage(format!("{col} out of range: {raw}")))
}

fn read_opt_u32(row: &Row<'_>, idx: usize, col: &str) -> BridgeResult<Option<u32>> {
    let raw: Option<i64> = row
        .get(idx)
        .map_err(|err| map_sqlite_err(&format!("read {col}"), &err))?;
    raw.map(|v| {
        u32::try_from(v).map_err(|_| BridgeError::Storage(format!("{col} out of range: {v}")))
    })
    .transpose()
}

fn row_to_meeting_config(row: &Row<'_>) -> BridgeResult<GoalMeetingConfig> {
    let enabled_raw: i64 = row
        .get(3)
        .map_err(|err| map_sqlite_err("read goal_meeting_configs.enabled", &err))?;
    let schedule_raw: String = row
        .get(4)
        .map_err(|err| map_sqlite_err("read goal_meeting_configs.schedule_kind", &err))?;
    let participants_raw: String = row
        .get(6)
        .map_err(|err| map_sqlite_err("read goal_meeting_configs.participants_json", &err))?;
    let allow_raw: i64 = row
        .get(11)
        .map_err(|err| map_sqlite_err("read goal_meeting_configs.allow_actions", &err))?;
    let post_mode_raw: String = row
        .get(12)
        .map_err(|err| map_sqlite_err("read goal_meeting_configs.post_mode", &err))?;
    Ok(GoalMeetingConfig {
        id: row
            .get(0)
            .map_err(|err| map_sqlite_err("read goal_meeting_configs.id", &err))?,
        goal_id: row
            .get(1)
            .map_err(|err| map_sqlite_err("read goal_meeting_configs.goal_id", &err))?,
        title: row
            .get(2)
            .map_err(|err| map_sqlite_err("read goal_meeting_configs.title", &err))?,
        enabled: i64_to_bool(enabled_raw),
        schedule_kind: parse_stored_enum::<GoalMeetingScheduleKind>(
            "goal_meeting_configs.schedule_kind",
            &schedule_raw,
        )?,
        interval_mins: read_opt_u32(row, 5, "goal_meeting_configs.interval_mins")?,
        participants: decode_json("goal_meeting_configs.participants_json", &participants_raw)?,
        scribe_agent_id: row
            .get(7)
            .map_err(|err| map_sqlite_err("read goal_meeting_configs.scribe_agent_id", &err))?,
        agenda_prompt: row
            .get(8)
            .map_err(|err| map_sqlite_err("read goal_meeting_configs.agenda_prompt", &err))?,
        discussion_rounds: read_u8(row, 9, "goal_meeting_configs.discussion_rounds")?,
        max_turns: read_u32(row, 10, "goal_meeting_configs.max_turns")?,
        allow_actions: i64_to_bool(allow_raw),
        post_mode: parse_stored_enum::<GoalMeetingPostMode>(
            "goal_meeting_configs.post_mode",
            &post_mode_raw,
        )?,
        last_run_at: row
            .get(13)
            .map_err(|err| map_sqlite_err("read goal_meeting_configs.last_run_at", &err))?,
        created_at: row
            .get(14)
            .map_err(|err| map_sqlite_err("read goal_meeting_configs.created_at", &err))?,
        updated_at: row
            .get(15)
            .map_err(|err| map_sqlite_err("read goal_meeting_configs.updated_at", &err))?,
    })
}

fn row_to_meeting(row: &Row<'_>) -> BridgeResult<GoalMeeting> {
    let get_str = |idx: usize, col: &str| -> BridgeResult<String> {
        row.get(idx)
            .map_err(|err| map_sqlite_err(&format!("read goal_meetings.{col}"), &err))
    };
    let get_opt_str = |idx: usize, col: &str| -> BridgeResult<Option<String>> {
        row.get(idx)
            .map_err(|err| map_sqlite_err(&format!("read goal_meetings.{col}"), &err))
    };
    let participants: Vec<GoalCrewMember> = decode_json(
        "goal_meetings.participants_json",
        &get_str(11, "participants_json")?,
    )?;
    let allow_raw: i64 = row
        .get(14)
        .map_err(|err| map_sqlite_err("read goal_meetings.allow_actions", &err))?;
    let recap = get_opt_str(21, "recap_json")?
        .map(|raw| decode_json::<GoalMeetingRecap>("goal_meetings.recap_json", &raw))
        .transpose()?;
    Ok(GoalMeeting {
        id: get_str(0, "id")?,
        goal_id: get_str(1, "goal_id")?,
        config_id: get_opt_str(2, "config_id")?,
        project_slug: get_str(3, "project_slug")?,
        title: get_str(4, "title")?,
        trigger_kind: parse_stored_enum::<GoalMeetingTriggerKind>(
            "goal_meetings.trigger_kind",
            &get_str(5, "trigger_kind")?,
        )?,
        trigger_ref: get_str(6, "trigger_ref")?,
        status: parse_stored_enum::<GoalMeetingStatus>(
            "goal_meetings.status",
            &get_str(7, "status")?,
        )?,
        post_mode: parse_stored_enum::<GoalMeetingPostMode>(
            "goal_meetings.post_mode",
            &get_str(8, "post_mode")?,
        )?,
        transcript_thread_id: get_opt_str(9, "transcript_thread_id")?,
        recap_message_seq: row
            .get(10)
            .map_err(|err| map_sqlite_err("read goal_meetings.recap_message_seq", &err))?,
        participants,
        scribe_agent_id: get_opt_str(12, "scribe_agent_id")?,
        agenda_prompt: get_str(13, "agenda_prompt")?,
        allow_actions: i64_to_bool(allow_raw),
        discussion_rounds: read_u8(row, 15, "goal_meetings.discussion_rounds")?,
        max_turns: read_u32(row, 16, "goal_meetings.max_turns")?,
        current_round: read_u8(row, 17, "goal_meetings.current_round")?,
        speaker_index: read_u32(row, 18, "goal_meetings.speaker_index")?,
        turns_taken: read_u32(row, 19, "goal_meetings.turns_taken")?,
        active_run_id: get_opt_str(20, "active_run_id")?,
        recap,
        started_at: get_str(22, "started_at")?,
        completed_at: get_opt_str(23, "completed_at")?,
        error: get_opt_str(24, "error")?,
    })
}

fn row_to_step_submission(row: &Row<'_>) -> BridgeResult<GoalStepSubmission> {
    let get_str = |idx: usize, col: &str| -> BridgeResult<String> {
        row.get(idx)
            .map_err(|err| map_sqlite_err(&format!("read goal_step_submissions.{col}"), &err))
    };
    let get_opt_str = |idx: usize, col: &str| -> BridgeResult<Option<String>> {
        row.get(idx)
            .map_err(|err| map_sqlite_err(&format!("read goal_step_submissions.{col}"), &err))
    };
    Ok(GoalStepSubmission {
        id: get_str(0, "id")?,
        goal_id: get_str(1, "goal_id")?,
        checklist_item_id: get_str(2, "checklist_item_id")?,
        project_slug: get_str(3, "project_slug")?,
        submitted_by: get_str(4, "submitted_by")?,
        summary: get_str(5, "summary")?,
        proof: get_opt_str(6, "proof")?,
        attachment_ids: decode_json(
            "goal_step_submissions.attachment_ids_json",
            &get_str(7, "attachment_ids_json")?,
        )?,
        item_ids: decode_json(
            "goal_step_submissions.item_ids_json",
            &get_str(8, "item_ids_json")?,
        )?,
        approval_id: get_opt_str(9, "approval_id")?,
        status: parse_stored_enum::<GoalStepSubmissionStatus>(
            "goal_step_submissions.status",
            &get_str(10, "status")?,
        )?,
        reviewer_notes: get_opt_str(11, "reviewer_notes")?,
        created_at: get_str(12, "created_at")?,
        decided_at: get_opt_str(13, "decided_at")?,
    })
}

fn row_to_experiment(row: &Row<'_>) -> BridgeResult<GoalExperiment> {
    let get_str = |idx: usize, col: &str| -> BridgeResult<String> {
        row.get(idx)
            .map_err(|err| map_sqlite_err(&format!("read goal_experiments.{col}"), &err))
    };
    let get_opt_str = |idx: usize, col: &str| -> BridgeResult<Option<String>> {
        row.get(idx)
            .map_err(|err| map_sqlite_err(&format!("read goal_experiments.{col}"), &err))
    };
    let pr_raw: Option<i64> = row
        .get(8)
        .map_err(|err| map_sqlite_err("read goal_experiments.pr_number", &err))?;
    let pr_number = pr_raw
        .map(|v| i64_to_u64("goal_experiments.pr_number", v))
        .transpose()?;
    Ok(GoalExperiment {
        id: get_str(0, "id")?,
        goal_id: get_str(1, "goal_id")?,
        project_slug: get_str(2, "project_slug")?,
        title: get_str(3, "title")?,
        hypothesis: get_str(4, "hypothesis")?,
        status: parse_stored_enum::<GoalExperimentStatus>(
            "goal_experiments.status",
            &get_str(5, "status")?,
        )?,
        branch: get_opt_str(6, "branch")?,
        item_id: get_opt_str(7, "item_id")?,
        pr_number,
        baseline_value: row
            .get(9)
            .map_err(|err| map_sqlite_err("read goal_experiments.baseline_value", &err))?,
        result_value: row
            .get(10)
            .map_err(|err| map_sqlite_err("read goal_experiments.result_value", &err))?,
        delta: row
            .get(11)
            .map_err(|err| map_sqlite_err("read goal_experiments.delta", &err))?,
        attachment_ids: decode_json(
            "goal_experiments.attachment_ids_json",
            &get_str(12, "attachment_ids_json")?,
        )?,
        outcome_notes: get_opt_str(13, "outcome_notes")?,
        memory_id: get_opt_str(14, "memory_id")?,
        proposed_by: get_str(15, "proposed_by")?,
        created_at: get_str(16, "created_at")?,
        updated_at: get_str(17, "updated_at")?,
    })
}

fn normalize_id_list(field: &str, raw: &[String], max_items: usize) -> BridgeResult<Vec<String>> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(raw.len().min(max_items));
    for entry in raw {
        let trimmed = entry.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.chars().count() > 128 {
            return Err(BridgeError::InvalidInput(format!(
                "{field} entry exceeds 128 characters"
            )));
        }
        if seen.insert(trimmed.to_string()) {
            if out.len() >= max_items {
                return Err(BridgeError::InvalidInput(format!(
                    "{field} cannot exceed {max_items} entries"
                )));
            }
            out.push(trimmed.to_string());
        }
    }
    Ok(out)
}

fn clamp_chars(raw: &str, max_chars: usize) -> String {
    raw.trim().chars().take(max_chars).collect()
}

// --- Meeting configs ---

pub(crate) fn list_goal_meeting_configs(
    conn: &Connection,
    goal_id: &str,
) -> BridgeResult<Vec<GoalMeetingConfig>> {
    let gid = require_non_empty("goal_id", goal_id)?;
    let mut stmt = conn
        .prepare(&format!(
            "SELECT {CONFIG_COLUMNS} FROM goal_meeting_configs
             WHERE goal_id = ?1
             ORDER BY created_at ASC, id ASC"
        ))
        .map_err(|err| map_sqlite_err("prepare list_goal_meeting_configs", &err))?;
    let rows = stmt
        .query_map(params![gid], |row| Ok(row_to_meeting_config(row)))
        .map_err(|err| map_sqlite_err("query list_goal_meeting_configs", &err))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|err| map_sqlite_err("read goal_meeting_config row", &err))??);
    }
    Ok(out)
}

pub(crate) fn get_goal_meeting_config(
    conn: &Connection,
    config_id: &str,
) -> BridgeResult<Option<GoalMeetingConfig>> {
    let cid = require_non_empty("config_id", config_id)?;
    conn.query_row(
        &format!("SELECT {CONFIG_COLUMNS} FROM goal_meeting_configs WHERE id = ?1"),
        params![cid],
        |row| Ok(row_to_meeting_config(row)),
    )
    .optional()
    .map_err(|err| map_sqlite_err("query goal_meeting_config by id", &err))?
    .transpose()
}

pub(crate) fn upsert_goal_meeting_config(
    conn: &mut Connection,
    input: &UpsertGoalMeetingConfig,
) -> BridgeResult<(String, GoalMeetingConfig)> {
    let spec = validate_goal_meeting_config(input)?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin upsert_goal_meeting_config tx", &err))?;
    let goal = fetch_goal_raw(&tx, &spec.goal_id)?
        .ok_or_else(|| BridgeError::NotFound(format!("goal '{}'", spec.goal_id)))?;
    let now = now_rfc3339();
    let participants_json =
        encode_json("goal_meeting_configs.participants_json", &spec.participants)?;

    let saved_id = if let Some(existing_id) = spec.id {
        let changed = tx
            .execute(
                "UPDATE goal_meeting_configs
                 SET title = ?1, enabled = ?2, schedule_kind = ?3, interval_mins = ?4,
                     participants_json = ?5, scribe_agent_id = ?6, agenda_prompt = ?7,
                     discussion_rounds = ?8, max_turns = ?9, allow_actions = ?10,
                     post_mode = ?11, updated_at = ?12
                 WHERE id = ?13 AND goal_id = ?14",
                params![
                    spec.title,
                    bool_to_i64(spec.enabled),
                    spec.schedule_kind.as_str(),
                    spec.interval_mins.map(i64::from),
                    participants_json,
                    spec.scribe_agent_id,
                    spec.agenda_prompt,
                    i64::from(spec.discussion_rounds),
                    i64::from(spec.max_turns),
                    bool_to_i64(spec.allow_actions),
                    spec.post_mode.as_str(),
                    now,
                    existing_id,
                    goal.id,
                ],
            )
            .map_err(|err| map_sqlite_err("update goal_meeting_config", &err))?;
        if changed == 0 {
            return Err(BridgeError::NotFound(format!(
                "goal meeting config '{existing_id}'"
            )));
        }
        existing_id
    } else {
        let count: i64 = tx
            .query_row(
                "SELECT COUNT(*) FROM goal_meeting_configs WHERE goal_id = ?1",
                params![goal.id],
                |row| row.get(0),
            )
            .map_err(|err| map_sqlite_err("count goal_meeting_configs", &err))?;
        if count
            >= usize_to_i64(
                "MAX_GOAL_MEETING_CONFIGS_PER_GOAL",
                MAX_GOAL_MEETING_CONFIGS_PER_GOAL,
            )?
        {
            return Err(BridgeError::InvalidInput(format!(
                "goal '{}' already has {MAX_GOAL_MEETING_CONFIGS_PER_GOAL} meeting configs",
                goal.id
            )));
        }
        let id = Uuid::new_v4().to_string();
        tx.execute(
            "INSERT INTO goal_meeting_configs (
                 id, goal_id, title, enabled, schedule_kind, interval_mins, participants_json,
                 scribe_agent_id, agenda_prompt, discussion_rounds, max_turns, allow_actions,
                 post_mode, last_run_at, created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, NULL, ?14, ?14)",
            params![
                id,
                goal.id,
                spec.title,
                bool_to_i64(spec.enabled),
                spec.schedule_kind.as_str(),
                spec.interval_mins.map(i64::from),
                participants_json,
                spec.scribe_agent_id,
                spec.agenda_prompt,
                i64::from(spec.discussion_rounds),
                i64::from(spec.max_turns),
                bool_to_i64(spec.allow_actions),
                spec.post_mode.as_str(),
                now,
            ],
        )
        .map_err(|err| map_sqlite_err("insert goal_meeting_config", &err))?;
        id
    };

    let config = get_goal_meeting_config(&tx, &saved_id)?
        .ok_or_else(|| BridgeError::Storage("goal_meeting_config vanished after upsert".into()))?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit upsert_goal_meeting_config tx", &err))?;
    Ok((goal.project_slug, config))
}

pub(crate) fn delete_goal_meeting_config(
    conn: &mut Connection,
    goal_id: &str,
    config_id: &str,
) -> BridgeResult<(String, bool)> {
    let gid = require_non_empty("goal_id", goal_id)?.to_string();
    let cid = require_non_empty("config_id", config_id)?.to_string();
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin delete_goal_meeting_config tx", &err))?;
    let goal =
        fetch_goal_raw(&tx, &gid)?.ok_or_else(|| BridgeError::NotFound(format!("goal '{gid}'")))?;
    let removed = tx
        .execute(
            "DELETE FROM goal_meeting_configs WHERE id = ?1 AND goal_id = ?2",
            params![cid, goal.id],
        )
        .map_err(|err| map_sqlite_err("delete goal_meeting_config", &err))?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit delete_goal_meeting_config tx", &err))?;
    Ok((goal.project_slug, removed > 0))
}

pub(crate) fn list_enabled_goal_meeting_configs(
    conn: &Connection,
) -> BridgeResult<Vec<(Goal, GoalMeetingConfig)>> {
    let active_goals = crate::goal_checkins::list_active_goals_for_checkin(conn)?;
    let mut out = Vec::new();
    for goal in active_goals {
        let configs = list_goal_meeting_configs(conn, &goal.id)?;
        for cfg in configs.into_iter().filter(|c| c.enabled) {
            out.push((goal.clone(), cfg));
        }
    }
    Ok(out)
}

// --- Meeting runs ---

pub(crate) fn get_goal_meeting(
    conn: &Connection,
    meeting_id: &str,
) -> BridgeResult<Option<GoalMeeting>> {
    let mid = require_non_empty("meeting_id", meeting_id)?;
    conn.query_row(
        &format!("SELECT {MEETING_COLUMNS} FROM goal_meetings WHERE id = ?1"),
        params![mid],
        |row| Ok(row_to_meeting(row)),
    )
    .optional()
    .map_err(|err| map_sqlite_err("query goal_meeting by id", &err))?
    .transpose()
}

pub(crate) fn list_goal_meetings(
    conn: &Connection,
    goal_id: &str,
    limit: usize,
) -> BridgeResult<Vec<GoalMeeting>> {
    let gid = require_non_empty("goal_id", goal_id)?;
    let clamped = if limit == 0 {
        DEFAULT_GOAL_MEETINGS_LIMIT
    } else {
        limit.min(MAX_GOAL_MEETINGS_LIMIT)
    };
    let mut stmt = conn
        .prepare(&format!(
            "SELECT {MEETING_COLUMNS} FROM goal_meetings
             WHERE goal_id = ?1
             ORDER BY started_at DESC, id DESC
             LIMIT ?2"
        ))
        .map_err(|err| map_sqlite_err("prepare list_goal_meetings", &err))?;
    let rows = stmt
        .query_map(params![gid, usize_to_i64("limit", clamped)?], |row| {
            Ok(row_to_meeting(row))
        })
        .map_err(|err| map_sqlite_err("query list_goal_meetings", &err))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|err| map_sqlite_err("read goal_meeting row", &err))??);
    }
    Ok(out)
}

pub(crate) fn list_active_goal_meetings(conn: &Connection) -> BridgeResult<Vec<GoalMeeting>> {
    let mut stmt = conn
        .prepare(&format!(
            "SELECT {MEETING_COLUMNS} FROM goal_meetings
             WHERE status IN ('discussing', 'committing')
             ORDER BY started_at ASC, id ASC"
        ))
        .map_err(|err| map_sqlite_err("prepare list_active_goal_meetings", &err))?;
    let rows = stmt
        .query_map([], |row| Ok(row_to_meeting(row)))
        .map_err(|err| map_sqlite_err("query list_active_goal_meetings", &err))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|err| map_sqlite_err("read active goal_meeting row", &err))??);
    }
    Ok(out)
}

pub(crate) fn last_goal_meeting_completed_at(
    conn: &Connection,
    goal_id: &str,
) -> BridgeResult<Option<String>> {
    let gid = require_non_empty("goal_id", goal_id)?;
    conn.query_row(
        "SELECT MAX(completed_at) FROM goal_meetings
         WHERE goal_id = ?1
           AND status = 'completed'
           AND completed_at IS NOT NULL",
        params![gid],
        |row| row.get::<_, Option<String>>(0),
    )
    .map_err(|err| map_sqlite_err("query last_goal_meeting_completed_at", &err))
}

struct ValidatedCreateGoalMeeting {
    goal_id: String,
    title: String,
    trigger_ref: String,
    agenda_prompt: String,
    participants_json: String,
    scribe_agent_id: Option<String>,
    config_id: Option<String>,
    transcript_thread_id: Option<String>,
}

fn validate_create_goal_meeting(
    input: &CreateGoalMeeting,
) -> BridgeResult<ValidatedCreateGoalMeeting> {
    let goal_id = require_non_empty("goal_id", &input.goal_id)?.to_string();
    let title = validate_meeting_title(&input.title)?;
    let trigger_ref = require_non_empty("trigger_ref", &input.trigger_ref)?.to_string();
    let agenda_prompt = validate_meeting_agenda(&input.agenda_prompt)?;
    validate_meeting_bounds(input.discussion_rounds, input.max_turns)?;
    let participants = normalize_goal_crew(input.participants.clone())?;
    let participants_json = encode_json("goal_meetings.participants_json", &participants)?;
    Ok(ValidatedCreateGoalMeeting {
        goal_id,
        title,
        trigger_ref,
        agenda_prompt,
        participants_json,
        scribe_agent_id: clean_opt_bounded("scribe_agent_id", input.scribe_agent_id.clone(), 128)?,
        config_id: clean_opt_bounded("config_id", input.config_id.clone(), 128)?,
        transcript_thread_id: clean_opt_bounded(
            "transcript_thread_id",
            input.transcript_thread_id.clone(),
            128,
        )?,
    })
}

fn should_skip_meeting_insert(
    tx: &Connection,
    goal_id: &str,
    trigger_ref: &str,
    skip_if_active: bool,
) -> BridgeResult<bool> {
    if skip_if_active {
        let has_active: i64 = tx
            .query_row(
                "SELECT EXISTS(
                     SELECT 1 FROM goal_meetings
                     WHERE goal_id = ?1 AND status IN ('discussing', 'committing')
                 )",
                params![goal_id],
                |row| row.get(0),
            )
            .map_err(|err| map_sqlite_err("check active goal meeting", &err))?;
        if has_active != 0 {
            return Ok(true);
        }
    }
    let dup: i64 = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM goal_meetings WHERE goal_id = ?1 AND trigger_ref = ?2)",
            params![goal_id, trigger_ref],
            |row| row.get(0),
        )
        .map_err(|err| map_sqlite_err("check duplicate goal_meeting trigger_ref", &err))?;
    Ok(dup != 0)
}

pub(crate) fn create_goal_meeting(
    conn: &mut Connection,
    input: &CreateGoalMeeting,
) -> BridgeResult<Option<GoalMeeting>> {
    let spec = validate_create_goal_meeting(input)?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin create_goal_meeting tx", &err))?;
    let goal = fetch_goal_raw(&tx, &spec.goal_id)?
        .ok_or_else(|| BridgeError::NotFound(format!("goal '{}'", spec.goal_id)))?;
    if let Some(ref cid) = spec.config_id {
        let owns: i64 = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM goal_meeting_configs WHERE id = ?1 AND goal_id = ?2)",
                params![cid, goal.id],
                |row| row.get(0),
            )
            .map_err(|err| map_sqlite_err("verify goal meeting config ownership", &err))?;
        if owns == 0 {
            return Err(BridgeError::NotFound(format!(
                "goal meeting config '{cid}'"
            )));
        }
    }
    if let Some(ref tid) = spec.transcript_thread_id {
        ensure_same_project_target(
            &tx,
            "forum_threads",
            "id",
            "thread",
            tid,
            &goal.project_slug,
        )?;
    }
    if should_skip_meeting_insert(&tx, &goal.id, &spec.trigger_ref, input.skip_if_active)? {
        return Ok(None);
    }

    let id = Uuid::new_v4().to_string();
    let now = now_rfc3339();
    tx.execute(
        "INSERT INTO goal_meetings (
             id, goal_id, config_id, project_slug, title, trigger_kind, trigger_ref, status,
             post_mode, transcript_thread_id, recap_message_seq, participants_json,
             scribe_agent_id, agenda_prompt, allow_actions, discussion_rounds, max_turns,
             current_round, speaker_index, turns_taken, active_run_id, recap_json,
             started_at, completed_at, error
         ) VALUES (
             ?1, ?2, ?3, ?4, ?5, ?6, ?7, 'discussing', ?8, ?9, NULL, ?10, ?11, ?12, ?13, ?14,
             ?15, 1, 0, 0, NULL, NULL, ?16, NULL, NULL
         )",
        params![
            id,
            goal.id,
            spec.config_id,
            goal.project_slug,
            spec.title,
            input.trigger_kind.as_str(),
            spec.trigger_ref,
            input.post_mode.as_str(),
            spec.transcript_thread_id,
            spec.participants_json,
            spec.scribe_agent_id,
            spec.agenda_prompt,
            bool_to_i64(input.allow_actions),
            i64::from(input.discussion_rounds),
            i64::from(input.max_turns),
            now,
        ],
    )
    .map_err(|err| map_sqlite_err("insert goal_meeting", &err))?;

    if let Some(ref cid) = spec.config_id {
        tx.execute(
            "UPDATE goal_meeting_configs SET last_run_at = ?1, updated_at = ?1 WHERE id = ?2",
            params![now, cid],
        )
        .map_err(|err| map_sqlite_err("stamp goal_meeting_config.last_run_at", &err))?;
    }

    let created = get_goal_meeting(&tx, &id)?
        .ok_or_else(|| BridgeError::Storage("goal_meeting vanished after insert".into()))?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit create_goal_meeting tx", &err))?;
    Ok(Some(created))
}

pub(crate) fn advance_goal_meeting(
    conn: &mut Connection,
    meeting_id: &str,
    patch: &AdvanceGoalMeeting,
) -> BridgeResult<GoalMeeting> {
    let mid = require_non_empty("meeting_id", meeting_id)?.to_string();
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin advance_goal_meeting tx", &err))?;
    let existing = get_goal_meeting(&tx, &mid)?
        .ok_or_else(|| BridgeError::NotFound(format!("goal meeting '{mid}'")))?;

    let transcript_thread_id = if let Some(ref tid) = patch.transcript_thread_id {
        let clean = clean_opt_bounded("transcript_thread_id", Some(tid.clone()), 128)?;
        if let Some(ref target_tid) = clean {
            ensure_same_project_target(
                &tx,
                "forum_threads",
                "id",
                "thread",
                target_tid,
                &existing.project_slug,
            )?;
        }
        clean
    } else {
        existing.transcript_thread_id.clone()
    };

    let next_status = patch.status.unwrap_or(existing.status);
    let active_run_id = if patch.clear_active_run_id || !next_status.is_active() {
        patch
            .active_run_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && next_status.is_active())
            .map(ToString::to_string)
    } else if let Some(ref run_id) = patch.active_run_id {
        clean_opt_bounded("active_run_id", Some(run_id.clone()), 128)?
    } else {
        existing.active_run_id.clone()
    };
    let recap_json = match patch.recap {
        Some(ref recap) => Some(encode_json("goal_meetings.recap_json", recap)?),
        None => existing
            .recap
            .as_ref()
            .map(|r| encode_json("goal_meetings.recap_json", r))
            .transpose()?,
    };
    let error = match patch.error {
        Some(ref err_msg) => clean_opt_bounded("error", Some(err_msg.clone()), 2_000)?,
        None => existing.error.clone(),
    };
    let completed_at = if next_status.is_active() {
        existing.completed_at
    } else {
        existing.completed_at.or_else(|| Some(now_rfc3339()))
    };

    tx.execute(
        "UPDATE goal_meetings
         SET status = ?1, transcript_thread_id = ?2, recap_message_seq = ?3,
             current_round = ?4, speaker_index = ?5, turns_taken = ?6,
             active_run_id = ?7, recap_json = ?8, completed_at = ?9, error = ?10
         WHERE id = ?11",
        params![
            next_status.as_str(),
            transcript_thread_id,
            patch.recap_message_seq.or(existing.recap_message_seq),
            i64::from(patch.current_round.unwrap_or(existing.current_round)),
            i64::from(patch.speaker_index.unwrap_or(existing.speaker_index)),
            i64::from(patch.turns_taken.unwrap_or(existing.turns_taken)),
            active_run_id,
            recap_json,
            completed_at,
            error,
            mid,
        ],
    )
    .map_err(|err| map_sqlite_err("advance goal_meeting", &err))?;

    let updated = get_goal_meeting(&tx, &mid)?
        .ok_or_else(|| BridgeError::Storage("goal_meeting vanished after advance".into()))?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit advance_goal_meeting tx", &err))?;
    Ok(updated)
}

pub(crate) fn finalize_goal_meeting(
    conn: &mut Connection,
    meeting_id: &str,
    recap: &GoalMeetingRecap,
    recap_message_seq: Option<i64>,
) -> BridgeResult<(GoalMeeting, bool)> {
    let mid = require_non_empty("meeting_id", meeting_id)?.to_string();
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin finalize_goal_meeting tx", &err))?;
    let existing = get_goal_meeting(&tx, &mid)?
        .ok_or_else(|| BridgeError::NotFound(format!("goal meeting '{mid}'")))?;
    if matches!(
        existing.status,
        GoalMeetingStatus::Cancelled | GoalMeetingStatus::Failed
    ) {
        return Err(BridgeError::Conflict(format!(
            "cannot finalize goal meeting '{mid}' in status '{}'",
            existing.status
        )));
    }
    let transitioned_from_active = existing.status.is_active();
    let recap_json = encode_json("goal_meetings.recap_json", recap)?;
    let now = now_rfc3339();
    tx.execute(
        "UPDATE goal_meetings
         SET status = 'completed',
             recap_json = ?1,
             recap_message_seq = COALESCE(?2, recap_message_seq),
             active_run_id = NULL,
             completed_at = COALESCE(completed_at, ?3)
         WHERE id = ?4",
        params![recap_json, recap_message_seq, now, mid],
    )
    .map_err(|err| map_sqlite_err("finalize goal_meeting", &err))?;
    let updated = get_goal_meeting(&tx, &mid)?
        .ok_or_else(|| BridgeError::Storage("goal_meeting vanished after finalize".into()))?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit finalize_goal_meeting tx", &err))?;
    Ok((updated, transitioned_from_active))
}

pub(crate) fn cancel_goal_meeting(
    conn: &mut Connection,
    meeting_id: &str,
    error: Option<&str>,
) -> BridgeResult<GoalMeeting> {
    let mid = require_non_empty("meeting_id", meeting_id)?.to_string();
    let clean_err = clean_opt_bounded("error", error.map(ToString::to_string), 2_000)?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin cancel_goal_meeting tx", &err))?;
    let existing = get_goal_meeting(&tx, &mid)?
        .ok_or_else(|| BridgeError::NotFound(format!("goal meeting '{mid}'")))?;
    if existing.status == GoalMeetingStatus::Completed {
        return Err(BridgeError::Conflict(format!(
            "cannot cancel completed goal meeting '{mid}'"
        )));
    }
    if !existing.status.is_active() {
        tx.commit()
            .map_err(|err| map_sqlite_err("commit cancel_goal_meeting noop tx", &err))?;
        return Ok(existing);
    }
    let now = now_rfc3339();
    tx.execute(
        "UPDATE goal_meetings
         SET status = 'cancelled',
             active_run_id = NULL,
             completed_at = ?1,
             error = COALESCE(?2, error)
         WHERE id = ?3",
        params![now, clean_err, mid],
    )
    .map_err(|err| map_sqlite_err("cancel goal_meeting", &err))?;
    let updated = get_goal_meeting(&tx, &mid)?
        .ok_or_else(|| BridgeError::Storage("goal_meeting vanished after cancel".into()))?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit cancel_goal_meeting tx", &err))?;
    Ok(updated)
}

// --- Checklist step submissions ---

pub(crate) struct CreateGoalStepSubmissionOutcome {
    pub(crate) submission: GoalStepSubmission,
    pub(crate) created_approval: Option<ApprovalRequest>,
    pub(crate) posted_message: Option<PostedMessageOutcome>,
}

fn build_step_signoff_approval(
    goal: &Goal,
    step_text: &str,
    channel: String,
    input: &SubmitGoalStep,
    proof: Option<&str>,
    attachment_ids: &[String],
    item_ids: &[String],
) -> CreateApproval {
    let single_line_step: String = step_text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(160)
        .collect();
    let title = format!("Verify step: {}", single_line_step.trim());
    let mut details = format!(
        "**Goal:** {}\n**Checklist step:** {}\n**Submitted by:** @{}\n\n{}",
        goal.title,
        step_text,
        input.submitted_by.trim(),
        input.summary.trim()
    );
    if let Some(p) = proof {
        let _ = write!(details, "\n\n**Proof:** {p}");
    }
    if !item_ids.is_empty() {
        let _ = write!(details, "\n**Linked items:** {}", item_ids.join(", "));
    }
    if !attachment_ids.is_empty() {
        let _ = write!(details, "\n**Attachments:** {}", attachment_ids.join(", "));
    }
    CreateApproval {
        project_slug: goal.project_slug.clone(),
        channel,
        requester_id: SYSTEM_AUTHOR_ID.to_string(),
        requester_role: Some(AgentRole::Admin),
        kind: ApprovalKind::Decision,
        action_kind: GOAL_STEP_SIGNOFF_ACTION_KIND.to_string(),
        title,
        target: goal_step_signoff_target(&goal.id, &input.checklist_item_id),
        multi_select: false,
        min_selections: None,
        max_selections: None,
        allow_other: true,
        details,
        options: vec![
            ApprovalOptionInput::Structured(ApprovalOptionSpec {
                label: GOAL_STEP_SIGNOFF_APPROVE_OPTION.to_string(),
                approves: None,
                description: Some(
                    "Mark this checklist step done and record proof on the goal.".to_string(),
                ),
                recommended: true,
            }),
            ApprovalOptionInput::Structured(ApprovalOptionSpec {
                label: GOAL_STEP_SIGNOFF_ITERATE_OPTION.to_string(),
                approves: None,
                description: Some(
                    "Keep step open and ask the agent to iterate with your feedback.".to_string(),
                ),
                recommended: false,
            }),
            ApprovalOptionInput::Structured(ApprovalOptionSpec {
                label: GOAL_STEP_SIGNOFF_DEFER_OPTION.to_string(),
                approves: None,
                description: Some("Leave this step open for later review.".to_string()),
                recommended: false,
            }),
        ],
        ttl_secs: Some(STEP_SIGNOFF_TTL_SECS),
        post_message: true,
        source: MessageSource::System,
        session_run_id: None,
    }
}

fn find_active_pending_step_submission(
    tx: &Connection,
    goal_id: &str,
    checklist_item_id: &str,
    now: &str,
) -> BridgeResult<Option<GoalStepSubmission>> {
    let existing: Option<GoalStepSubmission> = tx
        .query_row(
            &format!(
                "SELECT {SUBMISSION_COLUMNS} FROM goal_step_submissions
                 WHERE goal_id = ?1 AND checklist_item_id = ?2 AND status = 'pending_review'
                 ORDER BY created_at DESC
                 LIMIT 1"
            ),
            params![goal_id, checklist_item_id],
            |row| Ok(row_to_step_submission(row)),
        )
        .optional()
        .map_err(|err| map_sqlite_err("check existing pending step submission", &err))?
        .transpose()?;
    let Some(sub) = existing else {
        return Ok(None);
    };
    let still_pending = if let Some(ref aid) = sub.approval_id {
        fetch_approval_by_id(tx, aid)?.is_some_and(|a| a.state == ApprovalState::Pending)
    } else {
        false
    };
    if still_pending {
        return Ok(Some(sub));
    }
    // Retire stale submission whose approval card already expired or was cancelled.
    tx.execute(
        "UPDATE goal_step_submissions
         SET status = 'deferred', decided_at = COALESCE(decided_at, ?1)
         WHERE id = ?2 AND status = 'pending_review'",
        params![now, sub.id],
    )
    .map_err(|err| map_sqlite_err("retire stale step submission", &err))?;
    Ok(None)
}

struct ValidatedSubmitGoalStep {
    goal_id: String,
    checklist_item_id: String,
    submitted_by: String,
    summary: String,
    proof: Option<String>,
    attachment_ids: Vec<String>,
    item_ids: Vec<String>,
}

fn validate_submit_goal_step(input: &SubmitGoalStep) -> BridgeResult<ValidatedSubmitGoalStep> {
    Ok(ValidatedSubmitGoalStep {
        goal_id: require_non_empty("goal_id", &input.goal_id)?.to_string(),
        checklist_item_id: require_non_empty("checklist_item_id", &input.checklist_item_id)?
            .to_string(),
        submitted_by: require_non_empty("submitted_by", &input.submitted_by)?.to_string(),
        summary: validate_max_len(
            "summary",
            require_non_empty("summary", &input.summary)?,
            MAX_GOAL_STEP_SUMMARY_CHARS,
        )?,
        proof: clean_opt_bounded("proof", input.proof.clone(), MAX_GOAL_STEP_PROOF_CHARS)?,
        attachment_ids: normalize_id_list(
            "attachment_ids",
            &input.attachment_ids,
            MAX_GOAL_ATTACHMENT_IDS,
        )?,
        item_ids: normalize_id_list("item_ids", &input.item_ids, MAX_GOAL_STEP_ITEM_IDS)?,
    })
}

fn validate_step_submission_refs(
    tx: &Connection,
    project_slug: &str,
    attachment_ids: &[String],
    item_ids: &[String],
) -> BridgeResult<()> {
    for att_id in attachment_ids {
        ensure_same_project_target(tx, "attachments", "id", "attachment", att_id, project_slug)?;
    }
    for item_id in item_ids {
        ensure_same_project_target(tx, "work_items", "id", "item", item_id, project_slug)?;
    }
    Ok(())
}

fn insert_step_submission_in_tx(
    tx: &Connection,
    goal: &Goal,
    spec: &ValidatedSubmitGoalStep,
    approval_id: &str,
    now: &str,
) -> BridgeResult<GoalStepSubmission> {
    let id = Uuid::new_v4().to_string();
    let attachment_ids_json = encode_json(
        "goal_step_submissions.attachment_ids_json",
        &spec.attachment_ids,
    )?;
    let item_ids_json = encode_json("goal_step_submissions.item_ids_json", &spec.item_ids)?;
    tx.execute(
        "INSERT INTO goal_step_submissions (
             id, goal_id, checklist_item_id, project_slug, submitted_by, summary, proof,
             attachment_ids_json, item_ids_json, approval_id, status, reviewer_notes,
             created_at, decided_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 'pending_review', NULL, ?11, NULL)",
        params![
            id,
            goal.id,
            spec.checklist_item_id,
            goal.project_slug,
            spec.submitted_by,
            spec.summary,
            spec.proof,
            attachment_ids_json,
            item_ids_json,
            approval_id,
            now,
        ],
    )
    .map_err(|err| map_sqlite_err("insert goal_step_submission", &err))?;

    tx.query_row(
        &format!("SELECT {SUBMISSION_COLUMNS} FROM goal_step_submissions WHERE id = ?1"),
        params![id],
        |row| Ok(row_to_step_submission(row)),
    )
    .map_err(|err| map_sqlite_err("read inserted goal_step_submission", &err))?
}

pub(crate) fn create_goal_step_submission(
    conn: &mut Connection,
    input: &SubmitGoalStep,
) -> BridgeResult<CreateGoalStepSubmissionOutcome> {
    let spec = validate_submit_goal_step(input)?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin create_goal_step_submission tx", &err))?;
    let goal = fetch_goal_raw(&tx, &spec.goal_id)?
        .ok_or_else(|| BridgeError::NotFound(format!("goal '{}'", spec.goal_id)))?;
    if goal.kind != GoalKind::Checklist {
        return Err(BridgeError::InvalidInput(
            "step sign-off submissions are only valid for checklist goals".to_string(),
        ));
    }
    let step = goal
        .checklist
        .iter()
        .find(|item| item.id == spec.checklist_item_id)
        .ok_or_else(|| {
            BridgeError::NotFound(format!(
                "checklist item '{}' on goal '{}'",
                spec.checklist_item_id, spec.goal_id
            ))
        })?;
    if step.done {
        return Err(BridgeError::Conflict(format!(
            "checklist item '{}' is already marked done",
            spec.checklist_item_id
        )));
    }
    validate_step_submission_refs(
        &tx,
        &goal.project_slug,
        &spec.attachment_ids,
        &spec.item_ids,
    )?;

    let now = now_rfc3339();
    if let Some(existing) =
        find_active_pending_step_submission(&tx, &goal.id, &spec.checklist_item_id, &now)?
    {
        tx.commit()
            .map_err(|err| map_sqlite_err("commit deduped step submission tx", &err))?;
        return Ok(CreateGoalStepSubmissionOutcome {
            submission: existing,
            created_approval: None,
            posted_message: None,
        });
    }

    let channel = match goal.thread_id.as_deref() {
        Some(tid) if fetch_thread_by_id(&tx, tid)?.is_some_and(|t| !t.locked) => {
            thread_channel(tid)
        }
        _ => "general".to_string(),
    };
    let approval_req = build_step_signoff_approval(
        &goal,
        &step.text,
        channel,
        input,
        spec.proof.as_deref(),
        &spec.attachment_ids,
        &spec.item_ids,
    );
    let (created_approval, posted_message) = create_approval_in_tx(&tx, &approval_req)?;
    let submission = insert_step_submission_in_tx(&tx, &goal, &spec, &created_approval.id, &now)?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit create_goal_step_submission tx", &err))?;
    Ok(CreateGoalStepSubmissionOutcome {
        submission,
        created_approval: Some(created_approval),
        posted_message,
    })
}

pub(crate) fn list_goal_step_submissions(
    conn: &Connection,
    goal_id: &str,
    status: Option<GoalStepSubmissionStatus>,
) -> BridgeResult<Vec<GoalStepSubmission>> {
    let gid = require_non_empty("goal_id", goal_id)?;
    let mut sql =
        format!("SELECT {SUBMISSION_COLUMNS} FROM goal_step_submissions WHERE goal_id = ?1");
    let mut args = vec![Value::Text(gid.to_string())];
    if let Some(st) = status {
        sql.push_str(" AND status = ?2");
        args.push(Value::Text(st.as_str().to_string()));
    }
    sql.push_str(" ORDER BY created_at DESC, id DESC");
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|err| map_sqlite_err("prepare list_goal_step_submissions", &err))?;
    let rows = stmt
        .query_map(params_from_iter(args), |row| {
            Ok(row_to_step_submission(row))
        })
        .map_err(|err| map_sqlite_err("query list_goal_step_submissions", &err))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|err| map_sqlite_err("read goal_step_submission row", &err))??);
    }
    Ok(out)
}

pub(crate) fn list_unapplied_goal_step_signoff_decisions(
    conn: &Connection,
) -> BridgeResult<Vec<String>> {
    let mut stmt = conn
        .prepare(
            "SELECT a.id
             FROM goal_step_submissions s
             JOIN approvals a ON a.id = s.approval_id
             WHERE s.status = 'pending_review'
               AND a.kind = 'decision'
               AND a.state = 'decided'
               AND a.action_kind = ?1
               AND a.requester_id = ?2
             ORDER BY a.decided_at ASC, a.id ASC
             LIMIT 100",
        )
        .map_err(|err| {
            map_sqlite_err("prepare list_unapplied_goal_step_signoff_decisions", &err)
        })?;
    let rows = stmt
        .query_map(
            params![GOAL_STEP_SIGNOFF_ACTION_KIND, SYSTEM_AUTHOR_ID],
            |row| row.get::<_, String>(0),
        )
        .map_err(|err| map_sqlite_err("query list_unapplied_goal_step_signoff_decisions", &err))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|err| map_sqlite_err("read unapplied step signoff id", &err))?);
    }
    Ok(out)
}

fn extract_reviewer_notes(approval: &ApprovalRequest) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(text) = approval
        .decision_text
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        parts.push(text);
    }
    if let Some(note) = approval
        .decision_note
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        parts.push(note);
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n"))
    }
}

fn approve_checklist_step_in_tx(
    tx: &Connection,
    goal: &mut Goal,
    submission: &GoalStepSubmission,
    decided_by: &str,
    now: &str,
) -> BridgeResult<Option<GoalEvidence>> {
    let mut step_text = None;
    let mut changed_to_done = false;
    for item in &mut goal.checklist {
        if item.id == submission.checklist_item_id {
            step_text = Some(item.text.clone());
            if !item.done {
                item.done = true;
                changed_to_done = true;
            }
            if let Some(ref p) = submission.proof {
                let bounded = clamp_chars(p, MAX_GOAL_CHECKLIST_PROOF_CHARS);
                if !bounded.is_empty() {
                    item.proof = Some(bounded);
                }
            }
            break;
        }
    }
    let checklist_json = encode_json("goals.checklist_json", &goal.checklist)?;
    tx.execute(
        "UPDATE goals SET checklist_json = ?1, updated_at = ?2 WHERE id = ?3",
        params![checklist_json, now, goal.id],
    )
    .map_err(|err| map_sqlite_err("tick checklist step on signoff", &err))?;

    if !changed_to_done {
        return Ok(None);
    }
    let done_count = goal.checklist.iter().filter(|i| i.done).count();
    let total = goal.checklist.len();
    let summary = format!(
        "Checklist step verified: {} ({done_count}/{total} complete)",
        step_text
            .as_deref()
            .unwrap_or(&submission.checklist_item_id)
    );
    let ev_id = Uuid::new_v4().to_string();
    #[allow(clippy::cast_precision_loss)]
    let done_val = done_count as f64;
    tx.execute(
        "INSERT INTO goal_evidence (
             id, goal_id, project_slug, source, value, verification_run_id,
             commit_sha, attachment_id, summary, recorded_by, created_at
         ) VALUES (?1, ?2, ?3, 'checklist', ?4, NULL, NULL, ?5, ?6, ?7, ?8)",
        params![
            ev_id,
            goal.id,
            goal.project_slug,
            done_val,
            submission.attachment_ids.first().map(String::as_str),
            summary,
            decided_by,
            now,
        ],
    )
    .map_err(|err| map_sqlite_err("insert checklist signoff audit evidence", &err))?;

    let evidence = tx
        .query_row(
            &format!("SELECT {EVIDENCE_COLUMNS} FROM goal_evidence WHERE id = ?1"),
            params![ev_id],
            |row| Ok(row_to_evidence(row)),
        )
        .map_err(|err| map_sqlite_err("read checklist signoff evidence", &err))??;
    Ok(Some(evidence))
}

pub(crate) fn apply_goal_step_signoff_decision(
    conn: &mut Connection,
    approval_id: &str,
) -> BridgeResult<Option<(GoalStepDecisionOutcome, Option<GoalEvidence>)>> {
    let aid = approval_id.trim();
    if aid.is_empty() {
        return Ok(None);
    }
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin apply_goal_step_signoff_decision tx", &err))?;
    let Some(approval) = fetch_approval_by_id(&tx, aid)? else {
        return Ok(None);
    };
    if approval.kind != ApprovalKind::Decision
        || approval.state != ApprovalState::Decided
        || approval.requester_id != SYSTEM_AUTHOR_ID
        || approval.action_kind != GOAL_STEP_SIGNOFF_ACTION_KIND
    {
        return Ok(None);
    }
    let Some(decided_by) = approval
        .decided_by
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(None);
    };
    let submission: Option<GoalStepSubmission> = tx
        .query_row(
            &format!(
                "SELECT {SUBMISSION_COLUMNS} FROM goal_step_submissions WHERE approval_id = ?1"
            ),
            params![approval.id],
            |row| Ok(row_to_step_submission(row)),
        )
        .optional()
        .map_err(|err| map_sqlite_err("lookup goal_step_submission by approval_id", &err))?
        .transpose()?;
    let Some(sub) = submission else {
        return Ok(None);
    };
    if sub.status != GoalStepSubmissionStatus::PendingReview {
        return Ok(None);
    }
    if approval.target.trim() != goal_step_signoff_target(&sub.goal_id, &sub.checklist_item_id) {
        return Ok(None);
    }
    let Some(mut goal) = fetch_goal_raw(&tx, &sub.goal_id)? else {
        return Ok(None);
    };

    let selected = approval
        .selected_options
        .first()
        .map(String::as_str)
        .or(approval.decision.as_deref())
        .unwrap_or("")
        .trim();
    let reviewer_notes = extract_reviewer_notes(&approval);
    let now = now_rfc3339();
    let (next_status, evidence) = match selected {
        GOAL_STEP_SIGNOFF_APPROVE_OPTION => {
            let ev = approve_checklist_step_in_tx(&tx, &mut goal, &sub, decided_by, &now)?;
            (GoalStepSubmissionStatus::Approved, ev)
        }
        GOAL_STEP_SIGNOFF_ITERATE_OPTION => (GoalStepSubmissionStatus::ChangesRequested, None),
        GOAL_STEP_SIGNOFF_DEFER_OPTION => (GoalStepSubmissionStatus::Deferred, None),
        _ if reviewer_notes.is_some() => (GoalStepSubmissionStatus::ChangesRequested, None),
        _ => (GoalStepSubmissionStatus::Deferred, None),
    };

    tx.execute(
        "UPDATE goal_step_submissions
         SET status = ?1, reviewer_notes = ?2, decided_at = ?3
         WHERE id = ?4",
        params![next_status.as_str(), reviewer_notes, now, sub.id],
    )
    .map_err(|err| map_sqlite_err("update goal_step_submission decision", &err))?;

    let updated_sub = tx
        .query_row(
            &format!("SELECT {SUBMISSION_COLUMNS} FROM goal_step_submissions WHERE id = ?1"),
            params![sub.id],
            |row| Ok(row_to_step_submission(row)),
        )
        .map_err(|err| map_sqlite_err("read updated goal_step_submission", &err))??;
    let mut updated_goal = fetch_goal_raw(&tx, &sub.goal_id)?
        .ok_or_else(|| BridgeError::Storage("goal vanished after step signoff".into()))?;
    updated_goal.links = list_goal_links(&tx, &updated_goal.id)?;
    attach_live_turn_usage(&tx, std::slice::from_mut(&mut updated_goal))?;
    let target_met = goal_target_met(&updated_goal);
    tx.commit()
        .map_err(|err| map_sqlite_err("commit apply_goal_step_signoff_decision tx", &err))?;
    Ok(Some((
        GoalStepDecisionOutcome {
            submission: updated_sub,
            goal: updated_goal,
            target_met,
        },
        evidence,
    )))
}

// --- Experiments ---

pub(crate) fn get_goal_experiment(
    conn: &Connection,
    experiment_id: &str,
) -> BridgeResult<Option<GoalExperiment>> {
    let eid = require_non_empty("experiment_id", experiment_id)?;
    conn.query_row(
        &format!("SELECT {EXPERIMENT_COLUMNS} FROM goal_experiments WHERE id = ?1"),
        params![eid],
        |row| Ok(row_to_experiment(row)),
    )
    .optional()
    .map_err(|err| map_sqlite_err("query goal_experiment by id", &err))?
    .transpose()
}

pub(crate) fn list_goal_experiments(
    conn: &Connection,
    goal_id: &str,
    status: Option<GoalExperimentStatus>,
    limit: usize,
) -> BridgeResult<Vec<GoalExperiment>> {
    let gid = require_non_empty("goal_id", goal_id)?;
    let clamped = if limit == 0 {
        DEFAULT_GOAL_EXPERIMENTS_LIMIT
    } else {
        limit.min(MAX_GOAL_EXPERIMENTS_LIMIT)
    };
    let mut sql = format!("SELECT {EXPERIMENT_COLUMNS} FROM goal_experiments WHERE goal_id = ?1");
    let mut args = vec![Value::Text(gid.to_string())];
    if let Some(st) = status {
        sql.push_str(" AND status = ?2");
        args.push(Value::Text(st.as_str().to_string()));
        sql.push_str(" ORDER BY updated_at DESC, id DESC LIMIT ?3");
    } else {
        sql.push_str(" ORDER BY updated_at DESC, id DESC LIMIT ?2");
    }
    args.push(Value::Integer(usize_to_i64("limit", clamped)?));
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|err| map_sqlite_err("prepare list_goal_experiments", &err))?;
    let rows = stmt
        .query_map(params_from_iter(args), |row| Ok(row_to_experiment(row)))
        .map_err(|err| map_sqlite_err("query list_goal_experiments", &err))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|err| map_sqlite_err("read goal_experiment row", &err))??);
    }
    Ok(out)
}

struct ValidatedGoalExperiment {
    existing_id: Option<String>,
    goal_id: String,
    title: String,
    hypothesis: String,
    status: GoalExperimentStatus,
    branch: Option<String>,
    item_id: Option<String>,
    pr_number: Option<i64>,
    baseline_value: Option<f64>,
    result_value: Option<f64>,
    delta: Option<f64>,
    attachment_ids: Vec<String>,
    attachment_ids_json: String,
    outcome_notes: Option<String>,
    memory_id: Option<String>,
    proposed_by: String,
}

fn validate_upsert_goal_experiment(
    input: &UpsertGoalExperiment,
) -> BridgeResult<ValidatedGoalExperiment> {
    let baseline_value = input
        .baseline_value
        .map(|v| validate_finite_number("baseline_value", v))
        .transpose()?;
    let result_value = input
        .result_value
        .map(|v| validate_finite_number("result_value", v))
        .transpose()?;
    let delta = baseline_value.zip(result_value).map(|(b, r)| r - b);
    let attachment_ids = normalize_id_list(
        "attachment_ids",
        &input.attachment_ids,
        MAX_GOAL_ATTACHMENT_IDS,
    )?;
    let attachment_ids_json = encode_json("goal_experiments.attachment_ids_json", &attachment_ids)?;
    Ok(ValidatedGoalExperiment {
        existing_id: clean_opt_bounded("id", input.id.clone(), 128)?,
        goal_id: require_non_empty("goal_id", &input.goal_id)?.to_string(),
        title: validate_max_len(
            "title",
            require_non_empty("title", &input.title)?,
            MAX_GOAL_EXPERIMENT_TITLE_CHARS,
        )?,
        hypothesis: validate_max_len(
            "hypothesis",
            input.hypothesis.trim(),
            MAX_GOAL_EXPERIMENT_HYPOTHESIS_CHARS,
        )?,
        status: input.status,
        branch: clean_opt_bounded("branch", input.branch.clone(), 256)?,
        item_id: clean_opt_bounded("item_id", input.item_id.clone(), 128)?,
        pr_number: input
            .pr_number
            .map(|n| u64_to_i64("pr_number", n))
            .transpose()?,
        baseline_value,
        result_value,
        delta,
        attachment_ids,
        attachment_ids_json,
        outcome_notes: clean_opt_bounded(
            "outcome_notes",
            input.outcome_notes.clone(),
            MAX_GOAL_EXPERIMENT_NOTES_CHARS,
        )?,
        memory_id: clean_opt_bounded("memory_id", input.memory_id.clone(), 128)?,
        proposed_by: require_non_empty("proposed_by", &input.proposed_by)?.to_string(),
    })
}

pub(crate) fn upsert_goal_experiment(
    conn: &mut Connection,
    input: &UpsertGoalExperiment,
) -> BridgeResult<GoalExperiment> {
    let spec = validate_upsert_goal_experiment(input)?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin upsert_goal_experiment tx", &err))?;
    let goal = fetch_goal_raw(&tx, &spec.goal_id)?
        .ok_or_else(|| BridgeError::NotFound(format!("goal '{}'", spec.goal_id)))?;
    if let Some(ref iid) = spec.item_id {
        ensure_same_project_target(&tx, "work_items", "id", "item", iid, &goal.project_slug)?;
    }
    for att_id in &spec.attachment_ids {
        ensure_same_project_target(
            &tx,
            "attachments",
            "id",
            "attachment",
            att_id,
            &goal.project_slug,
        )?;
    }

    let now = now_rfc3339();
    let saved_id = if let Some(eid) = spec.existing_id {
        let changed = tx
            .execute(
                "UPDATE goal_experiments
                 SET title = ?1, hypothesis = ?2, status = ?3, branch = ?4, item_id = ?5,
                     pr_number = ?6, baseline_value = ?7, result_value = ?8, delta = ?9,
                     attachment_ids_json = ?10, outcome_notes = ?11,
                     memory_id = COALESCE(?12, memory_id), updated_at = ?13
                 WHERE id = ?14 AND goal_id = ?15",
                params![
                    spec.title,
                    spec.hypothesis,
                    spec.status.as_str(),
                    spec.branch,
                    spec.item_id,
                    spec.pr_number,
                    spec.baseline_value,
                    spec.result_value,
                    spec.delta,
                    spec.attachment_ids_json,
                    spec.outcome_notes,
                    spec.memory_id,
                    now,
                    eid,
                    goal.id,
                ],
            )
            .map_err(|err| map_sqlite_err("update goal_experiment", &err))?;
        if changed == 0 {
            return Err(BridgeError::NotFound(format!("goal experiment '{eid}'")));
        }
        eid
    } else {
        let id = Uuid::new_v4().to_string();
        tx.execute(
            "INSERT INTO goal_experiments (
                 id, goal_id, project_slug, title, hypothesis, status, branch, item_id, pr_number,
                 baseline_value, result_value, delta, attachment_ids_json, outcome_notes,
                 memory_id, proposed_by, created_at, updated_at
             ) VALUES (
                 ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?17
             )",
            params![
                id,
                goal.id,
                goal.project_slug,
                spec.title,
                spec.hypothesis,
                spec.status.as_str(),
                spec.branch,
                spec.item_id,
                spec.pr_number,
                spec.baseline_value,
                spec.result_value,
                spec.delta,
                spec.attachment_ids_json,
                spec.outcome_notes,
                spec.memory_id,
                spec.proposed_by,
                now,
            ],
        )
        .map_err(|err| map_sqlite_err("insert goal_experiment", &err))?;
        id
    };

    let saved = get_goal_experiment(&tx, &saved_id)?
        .ok_or_else(|| BridgeError::Storage("goal_experiment vanished after upsert".into()))?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit upsert_goal_experiment tx", &err))?;
    Ok(saved)
}

// --- Daily budget auto-resume ---

pub(crate) fn list_budget_paused_goals_due_for_daily_resume(
    conn: &Connection,
    today_utc_date: &str,
) -> BridgeResult<Vec<Goal>> {
    let today = validate_target_date(today_utc_date)?;
    let mut stmt = conn
        .prepare(&format!(
            "SELECT {GOAL_COLUMNS} FROM goals
             WHERE status = 'paused'
               AND paused_reason = 'budget_exhausted'
               AND auto_resume_daily = 1
               AND paused_at IS NOT NULL
               AND length(paused_at) >= 10
               AND substr(paused_at, 1, 10) < ?1
             ORDER BY paused_at ASC, id ASC"
        ))
        .map_err(|err| {
            map_sqlite_err(
                "prepare list_budget_paused_goals_due_for_daily_resume",
                &err,
            )
        })?;
    let rows = stmt
        .query_map(params![today], |row| Ok(row_to_goal(row)))
        .map_err(|err| {
            map_sqlite_err("query list_budget_paused_goals_due_for_daily_resume", &err)
        })?;
    let mut goals = Vec::new();
    for row in rows {
        goals.push(row.map_err(|err| map_sqlite_err("read due budget-paused goal row", &err))??);
    }
    let mut goals = attach_links_by_ids(conn, goals)?;
    attach_live_turn_usage(conn, &mut goals)?;
    Ok(goals)
}

pub(crate) fn auto_resume_budget_paused_goal(
    conn: &mut Connection,
    goal_id: &str,
    today_utc_date: &str,
) -> BridgeResult<Option<(Goal, Vec<ApprovalRequest>)>> {
    let gid = require_non_empty("goal_id", goal_id)?.to_string();
    let today = validate_target_date(today_utc_date)?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin auto_resume_budget_paused_goal tx", &err))?;
    let now = now_rfc3339();
    let changed = tx
        .execute(
            "UPDATE goals
             SET status = ?1,
                 paused_reason = NULL,
                 paused_at = NULL,
                 checkin_reset_round = COALESCE(
                     (SELECT MAX(round_number) FROM goal_checkins
                      WHERE goal_id = ?2 AND status IN ('completed', 'stopped')),
                     0
                 ),
                 updated_at = ?3
             WHERE id = ?2
               AND status = 'paused'
               AND paused_reason = 'budget_exhausted'
               AND auto_resume_daily = 1
               AND paused_at IS NOT NULL
               AND length(paused_at) >= 10
               AND substr(paused_at, 1, 10) < ?4",
            params![GoalStatus::Active.as_str(), gid, now, today],
        )
        .map_err(|err| map_sqlite_err("auto-resume budget-paused goal", &err))?;
    if changed == 0 {
        tx.commit()
            .map_err(|err| map_sqlite_err("commit auto_resume noop tx", &err))?;
        return Ok(None);
    }
    let cancelled = cancel_pending_goal_decision_cards_in_tx(&tx, &gid, None, &now)?;
    let mut goal = fetch_goal_raw(&tx, &gid)?
        .ok_or_else(|| BridgeError::Storage("goal vanished after daily auto-resume".into()))?;
    goal.links = list_goal_links(&tx, &gid)?;
    attach_live_turn_usage(&tx, std::slice::from_mut(&mut goal))?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit auto_resume_budget_paused_goal tx", &err))?;
    Ok(Some((goal, cancelled)))
}
