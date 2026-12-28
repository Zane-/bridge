//! Reasons to hold a turn back when it is claimed: a goal's daily turn budget, and another turn
//! already editing the same pull request or work item.

use std::collections::BTreeSet;

use bridge_core::{
    AgentRole, BridgeResult, MessageSource, PermissionProfile, extract_pr_numbers, now_utc,
    start_of_utc_day,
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
         items AS (
             SELECT w.id, w.pr_number FROM linked
             JOIN work_items w ON w.project_slug = linked.project_slug
                 AND (w.id = linked.id OR w.parent_id = linked.id)
             WHERE linked.kind = 'item'
         )
         SELECT 'thread:' || trim(thread_id) FROM goals
         WHERE id = ?1 AND trim(COALESCE(thread_id, '')) != ''
         UNION SELECT kind || ':' || id FROM linked WHERE kind IN ('thread', 'item')
         UNION SELECT 'item:' || id FROM items
         UNION SELECT 'pr:' || pr_number FROM items WHERE pr_number IS NOT NULL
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

/// Whether a person with the admin role wrote one of these messages themselves.
pub(crate) fn owner_asked(conn: &Connection, seqs: &[i64]) -> BridgeResult<bool> {
    for &seq in seqs {
        let found: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM messages
                 WHERE seq = ?1 AND author_role = ?2 AND source NOT IN (?3, ?4))",
                params![
                    seq,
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

/// What a turn works on: an item, and the pull requests that go with it.
struct Work {
    item: Option<String>,
    prs: BTreeSet<u64>,
}

impl Work {
    fn overlaps(&self, other: &Self) -> bool {
        (self.item.is_some() && self.item == other.item) || !self.prs.is_disjoint(&other.prs)
    }
}

/// Channel turns work on nothing in particular. A thread turn works on the pull request its
/// message names, if it names exactly one.
fn work_of(
    conn: &Connection,
    project_slug: &str,
    scope_key: &str,
    trigger_seq: i64,
) -> BridgeResult<Work> {
    let mut work = Work {
        item: None,
        prs: BTreeSet::new(),
    };
    match scope_key.split_once(':') {
        Some(("item", id)) => {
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
            work.item = Some(id.to_string());
        }
        Some(("pr", number)) => work.prs.extend(number.parse::<u64>().ok()),
        Some(("thread", _)) => {
            let body: Option<String> = conn
                .query_row(
                    "SELECT body FROM messages WHERE seq = ?1",
                    params![trigger_seq],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|err| map_sqlite_err("read trigger message", &err))?;
            if let Some(body) = body {
                let named = extract_pr_numbers(&body);
                if named.len() == 1 {
                    work.prs = named;
                }
            }
        }
        _ => {}
    }
    Ok(work)
}

/// Whether another editing turn is on the same pull request or item. The same agent in the same
/// scope is left to the route's own lock.
pub(crate) fn work_is_taken(
    conn: &Connection,
    agent_id: &str,
    project_slug: &str,
    scope_key: &str,
    trigger_seq: i64,
) -> BridgeResult<bool> {
    let wanted = work_of(conn, project_slug, scope_key, trigger_seq)?;
    if wanted.item.is_none() && wanted.prs.is_empty() {
        return Ok(false);
    }
    let running: Vec<(String, i64)> = conn
        .prepare(
            // Resetting a stuck route frees its work, though its run never finished.
            "SELECT d.scope_key, d.trigger_seq FROM dispatch_runs d
             JOIN session_routes r ON r.id = d.route_id AND r.state = 'working'
             WHERE d.project_slug = ?1 AND d.state IN ('claimed', 'running')
               AND d.permission_profile = ?2
               AND NOT (LOWER(d.agent_id) = LOWER(?3) AND d.scope_key = ?4)",
        )
        .and_then(|mut stmt| {
            stmt.query_map(
                params![
                    project_slug,
                    PermissionProfile::WorktreeEdit.as_str(),
                    agent_id,
                    scope_key
                ],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .and_then(Iterator::collect)
        })
        .map_err(|err| map_sqlite_err("list editing turns", &err))?;
    for (other_scope, other_seq) in running {
        if wanted.overlaps(&work_of(conn, project_slug, &other_scope, other_seq)?) {
            return Ok(true);
        }
    }
    Ok(false)
}
