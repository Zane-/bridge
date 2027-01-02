//! Works out whom each message and dispatched run started from.
//!
//! Everything here reads hub records: who owns the author's handle, and which run a dispatched
//! session is serving. Requests carry no origin of their own.

use bridge_core::{
    AUTOCLOSE_EXTERNAL_REF_PREFIX, AUTOPILOT_EXTERNAL_REF_PREFIX,
    AUTOPILOT_HEALTH_EXTERNAL_REF_PREFIX, AUTOPILOT_WORK_EXTERNAL_REF_PREFIX, ActingSession,
    BridgeResult, GOAL_CHECKIN_EXTERNAL_REF_PREFIX, GOAL_MEETING_COMMIT_EXTERNAL_REF_PREFIX,
    GOAL_MEETING_DISCUSS_EXTERNAL_REF_PREFIX, GOAL_PLAN_EXTERNAL_REF_PREFIX,
    GOAL_STEP_CHECK_EXTERNAL_REF_PREFIX, GOAL_STEP_FEEDBACK_EXTERNAL_REF_PREFIX,
    GOAL_UNBLOCK_HUDDLE_EXTERNAL_REF_PREFIX, MessageSource, ORCH_STEER_EXTERNAL_REF_PREFIX, Origin,
    SUBAGENT_READ_EXTERNAL_REF_PREFIX, SUBAGENT_WORK_EXTERNAL_REF_PREFIX, SYSTEM_AUTHOR_ID,
    WAKEUP_EXTERNAL_REF_PREFIX, WORK_QUEUE_EXTERNAL_REF_PREFIX,
};
use rusqlite::{Connection, OptionalExtension, params};

use crate::helpers::{decode_json, encode_json, map_sqlite_err};

/// The member holding a handle; `None` means it is the hub owner's. Revoked tokens count, because
/// a member's handle stays theirs.
pub(crate) fn member_of(conn: &Connection, handle: &str) -> BridgeResult<Option<String>> {
    conn.query_row(
        "SELECT member_id FROM api_tokens
         WHERE LOWER(agent_id) = LOWER(?1) AND member_id IS NOT NULL
         LIMIT 1",
        params![handle],
        |row| row.get(0),
    )
    .optional()
    .map_err(|err| map_sqlite_err("look up handle owner", &err))
}

/// What a session serving `origin` says as `handle`: a member's agent adds its member, even when
/// nobody else is on record. The owner's agents add nobody, so a member's request stays theirs
/// when it is passed back.
fn carried_by(
    conn: &Connection,
    handle: &str,
    origin: Option<Origin>,
) -> BridgeResult<Option<Origin>> {
    let Some(member) = member_of(conn, handle)? else {
        return Ok(origin);
    };
    Ok(Some(match origin {
        Some(origin) => origin.through_member(member),
        None => Origin {
            unrecorded: true,
            ..Origin::member(member)
        },
    }))
}

/// The `origin_json` column value; `NULL` stands for an unrecorded origin.
pub(crate) fn encode(origin: Option<&Origin>) -> BridgeResult<Option<String>> {
    origin
        .map(|origin| encode_json("origin_json", origin))
        .transpose()
}

pub(crate) fn decode(raw: Option<String>) -> BridgeResult<Option<Origin>> {
    raw.map(|json| decode_json("origin_json", &json))
        .transpose()
}

/// The recorded origin of message `seq`, or `None` when the message or its record is missing.
pub(crate) fn of_message(conn: &Connection, seq: i64) -> BridgeResult<Option<Origin>> {
    let raw: Option<Option<String>> = conn
        .query_row(
            "SELECT origin_json FROM messages WHERE seq = ?1",
            params![seq],
            |row| row.get(0),
        )
        .optional()
        .map_err(|err| map_sqlite_err("read message origin", &err))?;
    decode(raw.flatten())
}

/// The origin of the run `agent_id`'s session says it is serving.
fn of_run(conn: &Connection, run_id: &str, agent_id: &str) -> BridgeResult<Option<Origin>> {
    let raw: Option<Option<String>> = conn
        .query_row(
            "SELECT origin_json FROM dispatch_runs
             WHERE id = ?1 AND LOWER(agent_id) = LOWER(?2)",
            params![run_id, agent_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(|err| map_sqlite_err("read run origin", &err))?;
    decode(raw.flatten())
}

/// The least origin among the runs `agent_id` is executing, for sessions that can't name theirs.
fn of_active_runs(conn: &Connection, agent_id: &str) -> BridgeResult<Option<Origin>> {
    let mut stmt = conn
        .prepare(
            "SELECT origin_json FROM dispatch_runs
             WHERE LOWER(agent_id) = LOWER(?1) AND state IN ('claimed', 'running')",
        )
        .map_err(|err| map_sqlite_err("prepare active run origins", &err))?;
    let rows = stmt
        .query_map(params![agent_id], |row| row.get::<_, Option<String>>(0))
        .map_err(|err| map_sqlite_err("query active run origins", &err))?;

    let mut least = None;
    for (index, row) in rows.enumerate() {
        let origin = decode(row.map_err(|err| map_sqlite_err("read active run origin", &err))?)?;
        least = if index == 0 {
            origin
        } else {
            Origin::least(least, origin)
        };
    }
    Ok(least)
}

/// Hub-authored messages triggered by an already-authorized hub-owner orchestrator. These prefixes
/// are reserved strictly for `MessageSource::System` + `SYSTEM_AUTHOR_ID`, so they always stamp
/// [`Origin::owner`] even when the hub has members or the project is in `shared_projects`.
const ORCHESTRATOR_OWNER_REFS: [&str; 3] = [
    SUBAGENT_WORK_EXTERNAL_REF_PREFIX,
    SUBAGENT_READ_EXTERNAL_REF_PREFIX,
    ORCH_STEER_EXTERNAL_REF_PREFIX,
];

/// Hub messages about one project's own work. Health alerts and daily reports aren't listed,
/// because they can quote other projects.
const OWN_WORK_REFS: [&str; 13] = [
    WAKEUP_EXTERNAL_REF_PREFIX,
    WORK_QUEUE_EXTERNAL_REF_PREFIX,
    AUTOCLOSE_EXTERNAL_REF_PREFIX,
    AUTOPILOT_EXTERNAL_REF_PREFIX,
    AUTOPILOT_WORK_EXTERNAL_REF_PREFIX,
    AUTOPILOT_HEALTH_EXTERNAL_REF_PREFIX,
    GOAL_CHECKIN_EXTERNAL_REF_PREFIX,
    GOAL_PLAN_EXTERNAL_REF_PREFIX,
    GOAL_MEETING_DISCUSS_EXTERNAL_REF_PREFIX,
    GOAL_MEETING_COMMIT_EXTERNAL_REF_PREFIX,
    GOAL_STEP_FEEDBACK_EXTERNAL_REF_PREFIX,
    GOAL_STEP_CHECK_EXTERNAL_REF_PREFIX,
    GOAL_UNBLOCK_HUDDLE_EXTERNAL_REF_PREFIX,
];

/// The member whose review a changes-requested wakeup answers, from the reference autopilot gave
/// the message.
fn reviewed_by_member(conn: &Connection, external_ref: &str) -> BridgeResult<Option<String>> {
    let Some((_, review_id)) = external_ref
        .strip_prefix(AUTOPILOT_WORK_EXTERNAL_REF_PREFIX)
        .and_then(|rest| rest.split_once(":creq:"))
    else {
        return Ok(None);
    };
    let reviewer: Option<String> = conn
        .query_row(
            "SELECT reviewer_id FROM reviews WHERE id = ?1",
            params![review_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(|err| map_sqlite_err("read reviewer behind a wakeup", &err))?;
    match reviewer {
        Some(reviewer) => member_of(conn, &reviewer),
        None => Ok(None),
    }
}

/// Whom `session` is acting for.
pub(crate) fn of_session(
    conn: &Connection,
    session: &ActingSession,
) -> BridgeResult<Option<Origin>> {
    if session.in_call {
        return of_call(conn, &session.agent_id);
    }
    let source = if session.dispatched {
        MessageSource::Dispatched
    } else {
        MessageSource::Mcp
    };
    for_new_message(conn, &session.agent_id, source, session.run_id.as_deref())
}

/// Whom `agent_id` acts for in a voice call. Only the hub owner turns actions on, and a call a
/// member has been in never has them, so it is the owner.
pub(crate) fn of_call(conn: &Connection, agent_id: &str) -> BridgeResult<Option<Origin>> {
    carried_by(conn, agent_id, Some(Origin::owner()))
}

/// The origin of a hub message that `actor`'s own action caused. It keeps the access of `base`
/// unless a member is behind the action, whose turn it then is, with nobody vouching for the rest.
pub(crate) fn caused_by(base: Option<Origin>, actor: Option<Origin>) -> Option<Origin> {
    match actor {
        Some(actor) if !actor.member_ids.is_empty() => Origin::least(None, Some(actor)),
        _ => base,
    }
}

/// The origin of a message the hub generated itself, such as a wakeup: the hub owner's, when it is
/// about a project's own work and no member has ever been on that project or one sharing its
/// repository or checkout, so nobody else can have had a hand in it. Otherwise unrecorded, naming
/// the member whose review it answers.
pub(crate) fn for_hub_message(
    conn: &Connection,
    project_slug: &str,
    author_id: &str,
    external_ref: Option<&str>,
) -> BridgeResult<Option<Origin>> {
    if author_id == SYSTEM_AUTHOR_ID
        && external_ref.is_some_and(|r| {
            let trimmed = r.trim();
            ORCHESTRATOR_OWNER_REFS
                .iter()
                .any(|prefix| trimmed.starts_with(prefix))
        })
    {
        return Ok(Some(Origin::owner()));
    }
    let own_work = author_id == SYSTEM_AUTHOR_ID
        && external_ref.is_some_and(|r| OWN_WORK_REFS.iter().any(|prefix| r.starts_with(prefix)));
    if !own_work {
        return Ok(None);
    }
    if let Some(member) = external_ref
        .map(|r| reviewed_by_member(conn, r))
        .transpose()?
        .flatten()
    {
        return Ok(caused_by(None, Some(Origin::member(member))));
    }
    let shared: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM shared_projects WHERE project_slug = LOWER(?1))",
            params![project_slug],
            |row| row.get(0),
        )
        .map_err(|err| map_sqlite_err("check shared project", &err))?;
    Ok((!shared).then(Origin::owner))
}

/// The origin to record on a new message.
///
/// A dispatched session speaks for whoever started the turn it is serving, and never for more
/// than the person who owns its handle. A direct post is from that person. Hub-generated and
/// externally mirrored messages have no person behind them that the hub can verify, though a
/// member who posts one under their own handle is still on record.
pub(crate) fn for_new_message(
    conn: &Connection,
    author_id: &str,
    source: MessageSource,
    session_run_id: Option<&str>,
) -> BridgeResult<Option<Origin>> {
    let session = match (source, session_run_id) {
        (MessageSource::System, _) => return Ok(None),
        // A request can claim these sources, so they mustn't hide who sent it.
        (MessageSource::Discord | MessageSource::GitHub, _) => None,
        (_, Some(run_id)) => of_run(conn, run_id, author_id)?,
        (MessageSource::Dispatched, None) => of_active_runs(conn, author_id)?,
        (MessageSource::Web | MessageSource::Mcp, None) => {
            let person = member_of(conn, author_id)?.map_or_else(Origin::owner, Origin::member);
            return Ok(Some(person));
        }
    };
    carried_by(conn, author_id, session)
}

/// The origin to record on a claimed run: the least of every message that triggered it, carried
/// by the agent's own person. A message outside `project_slug` counts as unrecorded, so a claim
/// never reads another project's records.
pub(crate) fn for_claim(
    conn: &Connection,
    agent_id: &str,
    project_slug: &str,
    trigger_seq: i64,
    coalesced_seqs: &[i64],
) -> BridgeResult<Option<Origin>> {
    let in_project = |seq: i64| -> BridgeResult<Option<Origin>> {
        let raw: Option<Option<String>> = conn
            .query_row(
                "SELECT origin_json FROM messages WHERE seq = ?1 AND project_slug = ?2",
                params![seq, project_slug],
                |row| row.get(0),
            )
            .optional()
            .map_err(|err| map_sqlite_err("read trigger origin", &err))?;
        decode(raw.flatten())
    };
    let mut least = in_project(trigger_seq)?;
    for &seq in coalesced_seqs {
        least = Origin::least(least, in_project(seq)?);
    }
    carried_by(conn, agent_id, least)
}
