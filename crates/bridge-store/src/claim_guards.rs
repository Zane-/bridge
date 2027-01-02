//! Reasons to hold a turn back when it is claimed: a goal's daily turn budget, a member's daily
//! turn limit, and another turn already editing the same pull request or work item.

use std::collections::BTreeSet;

use bridge_core::{
    AgentRole, BridgeError, BridgeResult, MessageSource, PermissionProfile, extract_pr_numbers,
    is_expired, now_utc, start_of_utc_day,
};
use rusqlite::{Connection, OptionalExtension, params};

use crate::goal_checkins::count_daily_goal_turns;
use crate::helpers::map_sqlite_err;

pub(crate) fn goal_scope_keys(conn: &Connection, goal_id: &str) -> BridgeResult<Vec<String>> {
    conn.prepare(
        "WITH linked AS (
             SELECT g.project_slug, l.target_kind AS kind, trim(l.target_id) AS id
             FROM goal_links l JOIN goals g ON g.id = l.goal_id
             WHERE l.goal_id = ?1 AND trim(l.target_id) != ''
         ),
         direct_and_milestone_items AS (
             SELECT w.id, w.pr_number, w.project_slug FROM linked
             JOIN work_items w ON LOWER(w.project_slug) = LOWER(linked.project_slug)
                 AND (
                     (linked.kind = 'item' AND (w.id = linked.id OR w.parent_id = linked.id))
                     OR (linked.kind = 'milestone' AND w.milestone_id = linked.id)
                 )
         ),
         items AS (
             SELECT id, pr_number FROM direct_and_milestone_items
             UNION
             SELECT child.id, child.pr_number FROM direct_and_milestone_items parent
             JOIN work_items child ON LOWER(child.project_slug) = LOWER(parent.project_slug)
                 AND child.parent_id = parent.id
         )
         SELECT 'thread:' || trim(thread_id) FROM goals
         WHERE id = ?1 AND trim(COALESCE(thread_id, '')) != ''
         UNION SELECT 'thread:' || trim(transcript_thread_id) FROM goal_meetings
         WHERE goal_id = ?1 AND trim(COALESCE(transcript_thread_id, '')) != ''
         UNION SELECT kind || ':' || id FROM linked WHERE kind IN ('thread', 'item')
         UNION SELECT 'item:' || id FROM items
         UNION SELECT 'pr:' || pr_number FROM items WHERE pr_number IS NOT NULL
         UNION SELECT 'pr:' || r.pr_number FROM items JOIN pr_task_refs r ON r.item_id = items.id
         ORDER BY 1",
    )
    .and_then(|mut stmt| {
        stmt.query_map(params![goal_id.trim()], |row| row.get(0))
            .and_then(Iterator::collect)
    })
    .map_err(|err| map_sqlite_err("list goal scope keys", &err))
}

/// Whether a goal behind `scope_key` has no turn left today. `waiting_scopes` are turns already
/// asked for that have not started; each takes one.
///
/// A goal that has been activated keeps its budget while paused or stalled, so stopping it can't
/// lift the limit.
pub(crate) fn goal_budget_spent(
    conn: &Connection,
    project_slug: &str,
    scope_key: &str,
    waiting_scopes: &[String],
) -> BridgeResult<bool> {
    let goals: Vec<(String, i64)> = conn
        .prepare(
            "SELECT id, daily_turn_budget FROM goals
             WHERE project_slug = ?1 AND status IN ('active', 'paused', 'stalled')",
        )
        .and_then(|mut stmt| {
            stmt.query_map(params![project_slug], |row| Ok((row.get(0)?, row.get(1)?)))
                .and_then(Iterator::collect)
        })
        .map_err(|err| map_sqlite_err("list budgeted goals", &err))?;
    if goals.is_empty() {
        return Ok(false);
    }
    let since = start_of_utc_day(now_utc());
    for (goal_id, budget) in goals {
        let scopes = goal_scope_keys(conn, &goal_id)?;
        if !scopes.iter().any(|s| s == scope_key) {
            continue;
        }
        let waiting = waiting_scopes.iter().filter(|w| scopes.contains(w)).count();
        let used = count_daily_goal_turns(conn, project_slug, &scopes, &since)?
            .saturating_add(u64::try_from(waiting).unwrap_or(u64::MAX));
        if used >= u64::try_from(budget).unwrap_or(0) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether the member has started as many turns today as their limit allows. Turns on their own
/// agents run on their own accounts, so only turns on the hub owner's agents count.
fn at_daily_limit(conn: &Connection, member_id: &str, since: &str) -> BridgeResult<bool> {
    conn.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM members m
             WHERE m.id = ?1 AND m.daily_turn_limit <= (
                 SELECT COUNT(*) FROM dispatch_runs d
                 WHERE d.started_at >= ?2 AND d.state != 'retired'
                   AND EXISTS(SELECT 1 FROM json_each(d.origin_json, '$.member_ids')
                              WHERE value = ?1)
                   AND NOT EXISTS(SELECT 1 FROM api_tokens t
                                  WHERE LOWER(t.agent_id) = LOWER(d.agent_id)
                                    AND t.member_id IS NOT NULL)
             )
         )",
        params![member_id, since],
        |row| row.get(0),
    )
    .map_err(|err| map_sqlite_err("check member turn limit", &err))
}

/// Whether every message the turn would deliver comes from someone at their daily limit on the hub
/// owner's agents. One message from anyone else runs the turn for the whole batch, so a person at
/// their limit can't hold up the others in a channel.
pub(crate) fn member_limit_spent(
    conn: &Connection,
    agent_id: &str,
    project_slug: &str,
    seqs: &[i64],
) -> BridgeResult<bool> {
    if crate::origin::member_of(conn, agent_id)?.is_some() {
        return Ok(false);
    }
    let since = start_of_utc_day(now_utc());
    let mut held_back = false;
    for &seq in seqs {
        let raw: Option<Option<String>> = conn
            .query_row(
                "SELECT origin_json FROM messages WHERE seq = ?1 AND project_slug = ?2",
                params![seq, project_slug],
                |row| row.get(0),
            )
            .optional()
            .map_err(|err| map_sqlite_err("read batched message origin", &err))?;
        let Some(raw) = raw else {
            continue;
        };
        // Nobody on record, as for most hub wakeups, is nobody's limit.
        let Some(origin) = crate::origin::decode(raw)? else {
            return Ok(false);
        };
        let mut spent = false;
        for member_id in &origin.member_ids {
            spent |= at_daily_limit(conn, member_id, &since)?;
        }
        if !spent {
            return Ok(false);
        }
        held_back = true;
    }
    Ok(held_back)
}

/// Whether a person with the admin role wrote one of these messages themselves.
pub(crate) fn owner_asked(
    conn: &Connection,
    project_slug: &str,
    seqs: &[i64],
) -> BridgeResult<bool> {
    for &seq in seqs {
        let found: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM messages
                 WHERE seq = ?1 AND project_slug = ?2 AND author_role = ?3
                     AND source NOT IN (?4, ?5))",
                params![
                    seq,
                    project_slug,
                    AgentRole::Admin.as_str(),
                    MessageSource::System.as_str(),
                    MessageSource::Dispatched.as_str(),
                ],
                |row| row.get(0),
            )
            .map_err(|err| map_sqlite_err("check who asked for a turn", &err))?;
        if found {
            return Ok(true);
        }
    }
    Ok(false)
}

/// What a turn works on: items (from an `item:` scope or unexpired claim leases held by this
/// agent and scope), and the pull requests that go with them.
struct Work {
    items: BTreeSet<String>,
    prs: BTreeSet<u64>,
}

impl Work {
    fn overlaps(&self, other: &Self) -> bool {
        !self.items.is_disjoint(&other.items) || !self.prs.is_disjoint(&other.prs)
    }
}

/// Channel turns work on nothing in particular when deciding whether a new turn can start;
/// already-running channel turns keep their claim-scoped items (`include_channel_claims = true`)
/// so an `item:<id>` turn does not overlap the claiming session. A thread turn also works on each
/// pull request that a message in its batch names alone; a message naming several is taken as talk
/// about them.
fn work_of(
    conn: &Connection,
    agent_id: &str,
    project_slug: &str,
    scope_key: &str,
    seqs: &[i64],
    include_channel_claims: bool,
) -> BridgeResult<Work> {
    let mut work = Work {
        items: BTreeSet::new(),
        prs: BTreeSet::new(),
    };
    if include_channel_claims || !scope_key.starts_with("channel:") {
        let now = now_utc();
        let claimed: Vec<(String, Option<String>)> = conn
            .prepare(
                "SELECT id, lease_expires_at FROM work_items
                 WHERE project_slug = ?1 AND LOWER(assignee_id) = LOWER(?2) AND claim_scope = ?3",
            )
            .and_then(|mut stmt| {
                stmt.query_map(params![project_slug, agent_id, scope_key], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })
                .and_then(Iterator::collect)
            })
            .map_err(|err| map_sqlite_err("list scope-claimed items", &err))?;
        for (id, expires_at) in claimed {
            let live = match expires_at.as_deref() {
                Some(exp) => !is_expired(exp, now)?,
                None => true,
            };
            if live {
                work.items.insert(id);
            }
        }
    }

    match scope_key.split_once(':') {
        Some(("item", id)) => {
            work.items.insert(id.to_string());
        }
        Some(("pr", number)) => work.prs.extend(number.parse::<u64>().ok()),
        Some(("thread", _)) => {
            for &seq in seqs {
                let body: Option<String> = conn
                    .query_row(
                        "SELECT body FROM messages WHERE seq = ?1 AND project_slug = ?2",
                        params![seq, project_slug],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(|err| map_sqlite_err("read batched message", &err))?;
                if let Some(body) = body {
                    let named = extract_pr_numbers(&body);
                    if named.len() == 1 {
                        work.prs.extend(named);
                    }
                }
            }
        }
        _ => {}
    }

    for id in &work.items {
        let numbers: Vec<i64> = conn
            .prepare(
                "SELECT pr_number FROM pr_task_refs WHERE project_slug = ?1 AND item_id = ?2
                 UNION SELECT pr_number FROM work_items
                 WHERE project_slug = ?1 AND id = ?2 AND pr_number IS NOT NULL",
            )
            .and_then(|mut stmt| {
                stmt.query_map(params![project_slug, id], |row| row.get(0))
                    .and_then(Iterator::collect)
            })
            .map_err(|err| map_sqlite_err("list item pull requests", &err))?;
        work.prs
            .extend(numbers.into_iter().filter_map(|n| u64::try_from(n).ok()));
    }
    Ok(work)
}

/// Whether another editing turn is on the same pull request or item. `seqs` are the messages the
/// new turn would deliver. The same agent in the same scope is left to the route's own lock.
pub(crate) fn work_is_taken(
    conn: &Connection,
    agent_id: &str,
    project_slug: &str,
    scope_key: &str,
    seqs: &[i64],
) -> BridgeResult<bool> {
    let wanted = work_of(conn, agent_id, project_slug, scope_key, seqs, false)?;
    if wanted.items.is_empty() && wanted.prs.is_empty() {
        return Ok(false);
    }
    let running: Vec<(String, String, i64, Option<String>)> = conn
        .prepare(
            // Only a route's latest run can be live. An earlier one that never finished was
            // abandoned when the route was reset, and must not come back with the next turn.
            "SELECT d.agent_id, d.scope_key, d.trigger_seq, d.coalesced_seqs_json FROM dispatch_runs d
             JOIN session_routes r ON r.id = d.route_id AND r.state = 'working'
             WHERE d.project_slug = ?1 AND d.state IN ('claimed', 'running')
               AND d.permission_profile = ?2
               AND NOT (LOWER(d.agent_id) = LOWER(?3) AND d.scope_key = ?4)
               AND d.rowid = (SELECT MAX(latest.rowid) FROM dispatch_runs latest
                              WHERE latest.route_id = d.route_id)",
        )
        .and_then(|mut stmt| {
            stmt.query_map(
                params![
                    project_slug,
                    PermissionProfile::WorktreeEdit.as_str(),
                    agent_id,
                    scope_key
                ],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .and_then(Iterator::collect)
        })
        .map_err(|err| map_sqlite_err("list editing turns", &err))?;
    for (other_agent, other_scope, other_trigger, other_batch) in running {
        let mut other_seqs: Vec<i64> = other_batch
            .as_deref()
            .map(serde_json::from_str)
            .transpose()
            .map_err(|err| BridgeError::Storage(format!("read a run's batched messages: {err}")))?
            .unwrap_or_default();
        other_seqs.push(other_trigger);
        if wanted.overlaps(&work_of(
            conn,
            &other_agent,
            project_slug,
            &other_scope,
            &other_seqs,
            true,
        )?) {
            return Ok(true);
        }
    }
    Ok(false)
}
