//! Who may hand work to whose agents.
//!
//! Anyone on a project can talk to an agent. Work (an edit session) needs a grant from the agent's
//! owner, per person and per project. The hub owner grants it for the hub's agents, and each
//! member for their own. Neither can grant it for the other's.
//!
//! Work done for anyone but the hub owner never auto-merges. The hub records it where it happens:
//! at claim time on the run, and at its own git and review tools.
//!
//! A turn the hub owner didn't start stays in its run's project, because the agent's token
//! reaches them all.

use std::collections::BTreeSet;

use bridge_core::{
    ActingSession, BridgeError, BridgeResult, DelegationGrant, DispatchRun, HUB_OWNER_GRANTEE,
    MemberWorkGrant, Origin, PermissionProfile, now_rfc3339,
};
use rusqlite::{Connection, Params, Row, TransactionBehavior, params};

use crate::helpers::map_sqlite_err;
use crate::members::require_active_member;
use crate::origin::{member_of, of_session};

const GRANT_SELECT: &str = "SELECT member_id, project_slug, created_at FROM delegation_grants";

fn row_to_grant(row: &Row<'_>) -> rusqlite::Result<DelegationGrant> {
    Ok(DelegationGrant {
        member_id: row.get(0)?,
        project_slug: row.get(1)?,
        created_at: row.get(2)?,
    })
}

fn exists(conn: &Connection, sql: &str, args: impl Params) -> BridgeResult<bool> {
    conn.query_row(&format!("SELECT EXISTS({sql})"), args, |row| row.get(0))
        .map_err(|err| map_sqlite_err("check delegation", &err))
}

/// Whether the member's role on the project lets them do work there.
pub(crate) fn can_contribute(
    conn: &Connection,
    member_id: &str,
    project_slug: &str,
) -> BridgeResult<bool> {
    exists(
        conn,
        "SELECT 1 FROM project_memberships
         WHERE member_id = ?1 AND project_slug = ?2 AND role IN ('contributor', 'admin')",
        params![member_id, project_slug],
    )
}

/// Whether the member holds a grant for the project and still has a role that can do work.
fn granted(conn: &Connection, member_id: &str, project_slug: &str) -> BridgeResult<bool> {
    Ok(exists(
        conn,
        "SELECT 1 FROM delegation_grants WHERE member_id = ?1 AND project_slug = ?2",
        params![member_id, project_slug],
    )? && can_contribute(conn, member_id, project_slug)?)
}

/// Whether `owner` lets `grantee` hand work to their agents on the project, and both still have a
/// role that can do work there.
fn lent(conn: &Connection, owner: &str, grantee: &str, project_slug: &str) -> BridgeResult<bool> {
    Ok(exists(
        conn,
        "SELECT 1 FROM member_work_grants
         WHERE owner_id = ?1 AND grantee_id = ?2 AND project_slug = ?3",
        params![owner, grantee, project_slug],
    )? && can_contribute(conn, owner, project_slug)?
        && (grantee == HUB_OWNER_GRANTEE || can_contribute(conn, grantee, project_slug)?))
}

/// Whether the hub has ever had a member. Without one there is nobody to restrict.
pub(crate) fn has_members(conn: &Connection) -> BridgeResult<bool> {
    exists(
        conn,
        "SELECT 1 FROM api_tokens WHERE member_id IS NOT NULL",
        [],
    )
}

/// Whether the session is acting for anyone but the hub owner, or for nobody on record.
pub(crate) fn for_others(conn: &Connection, session: &ActingSession) -> BridgeResult<bool> {
    if !has_members(conn)? {
        return Ok(false);
    }
    let origin = of_session(conn, session)?;
    Ok(origin.is_none_or(|origin| !origin.is_owner_only()))
}

/// The projects a session is held to, or `None` when it may reach them all.
///
/// A turn the hub owner didn't start (or has no record of) stays in its run's project. A session
/// that can't name its run is held by every such run its agent is on, and reaches nothing when
/// they disagree or when no run is on record.
pub(crate) fn session_projects(
    conn: &Connection,
    session: &ActingSession,
) -> BridgeResult<Option<BTreeSet<String>>> {
    if !session.dispatched || !has_members(conn)? {
        return Ok(None);
    }
    let mut stmt = conn
        .prepare(
            "SELECT project_slug, origin_json FROM dispatch_runs
             WHERE LOWER(agent_id) = LOWER(?1)
               AND (id = ?2 OR (?2 IS NULL AND state IN ('claimed', 'running')))",
        )
        .map_err(|err| map_sqlite_err("prepare session_projects", &err))?;
    let runs: Vec<(String, Option<String>)> = stmt
        .query_map(params![session.agent_id, session.run_id], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .and_then(Iterator::collect)
        .map_err(|err| map_sqlite_err("list session runs", &err))?;
    if runs.is_empty() {
        return Ok(Some(BTreeSet::new()));
    }

    let mut held: Option<BTreeSet<String>> = None;
    for (project, origin) in runs {
        if crate::origin::decode(origin)?.is_some_and(|origin| origin.is_owner_only()) {
            continue;
        }
        let only = BTreeSet::from([project]);
        held = Some(match held {
            Some(held) => held.intersection(&only).cloned().collect(),
            None => only,
        });
    }
    Ok(held)
}

/// Remembers a branch that a session acting for others created, pushed or opened a PR from.
pub(crate) fn note_branch(
    conn: &Connection,
    project_slug: &str,
    branch: &str,
    session: &ActingSession,
) -> BridgeResult<()> {
    if for_others(conn, session)? {
        insert_branch(conn, project_slug, branch)?;
    }
    Ok(())
}

fn insert_branch(conn: &Connection, project_slug: &str, branch: &str) -> BridgeResult<()> {
    conn.execute(
        "INSERT OR IGNORE INTO delegated_branches (project_slug, branch) VALUES (?1, ?2)",
        params![project_slug, branch],
    )
    .map_err(|err| map_sqlite_err("record delegated branch", &err))?;
    Ok(())
}

/// Remembers what an edit run that a member started worked on, when a report changes its record:
/// its branches, and its scope if the record no longer says it may edit. `run` is the record before
/// the report, `profile` and `branch` what it now says.
pub(crate) fn note_run_change(
    conn: &Connection,
    run: &DispatchRun,
    profile: PermissionProfile,
    branch: Option<&str>,
) -> BridgeResult<()> {
    let edits = [run.permission_profile, profile].contains(&PermissionProfile::WorktreeEdit);
    let for_member = (run.origin.as_ref()).is_some_and(|origin| !origin.member_ids.is_empty());
    if edits && for_member {
        for branch in run.worktree_branch.as_deref().into_iter().chain(branch) {
            insert_branch(conn, &run.project_slug, branch)?;
        }
        if profile != PermissionProfile::WorktreeEdit {
            conn.execute(
                "INSERT OR IGNORE INTO delegated_scopes (project_slug, scope_key) VALUES (?1, ?2)",
                params![run.project_slug, run.scope_key],
            )
            .map_err(|err| map_sqlite_err("record delegated scope", &err))?;
        }
    }
    Ok(())
}

/// Remembers that a review at this head came from a session acting for others.
pub(crate) fn note_review(
    conn: &Connection,
    item_id: &str,
    head_sha: &str,
    reviewer_id: &str,
    session: &ActingSession,
) -> BridgeResult<()> {
    if for_others(conn, session)? {
        conn.execute(
            "INSERT OR IGNORE INTO delegated_reviews (item_id, head_sha, reviewer_id)
             VALUES (?1, LOWER(?2), ?3)",
            params![item_id, head_sha, reviewer_id],
        )
        .map_err(|err| map_sqlite_err("record delegated review", &err))?;
    }
    Ok(())
}

/// Lowercased handles whose approval of the item at this head doesn't count for auto-merge:
/// members' own, and any that reviewed it from a session acting for others.
pub(crate) fn disqualified_approvers(
    conn: &Connection,
    item_id: &str,
    head_sha: &str,
) -> BridgeResult<Vec<String>> {
    let mut stmt = conn
        .prepare(
            "SELECT LOWER(reviewer_id) FROM delegated_reviews
             WHERE item_id = ?1 AND head_sha = LOWER(?2)
             UNION
             SELECT LOWER(r.reviewer_id) FROM reviews r
             JOIN api_tokens t ON LOWER(t.agent_id) = LOWER(r.reviewer_id)
             WHERE r.item_id = ?1 AND t.member_id IS NOT NULL",
        )
        .map_err(|err| map_sqlite_err("prepare disqualified_approvers", &err))?;
    stmt.query_map(params![item_id, head_sha], |row| row.get(0))
        .and_then(Iterator::collect)
        .map_err(|err| map_sqlite_err("list disqualified approvers", &err))
}

/// Whether any of a PR's work was done for someone other than the hub owner.
///
/// That is: a member's handle authored it, a session acting for others handled its branch, or an
/// edit run a member started worked on that branch, the PR, one of its tasks or a task's parent,
/// now or before its record changed.
/// `head_branch` is
/// the PR's live branch, so renaming the branch on a work item hides nothing. Without it the PR
/// can't be checked, so it counts.
pub(crate) fn delegated_pr(
    conn: &Connection,
    project_slug: &str,
    pr_number: u64,
    head_branch: &str,
) -> BridgeResult<bool> {
    if !has_members(conn)? {
        return Ok(false);
    }
    if head_branch.is_empty() {
        return Ok(true);
    }
    let pr_number = i64::try_from(pr_number)
        .map_err(|_| BridgeError::InvalidInput("pr_number is out of range".to_string()))?;
    exists(
        conn,
        "WITH own AS (
             SELECT branch, author_id FROM work_items WHERE project_slug = ?1 AND pr_number = ?2
         ),
         branches AS (
             SELECT branch FROM own UNION SELECT ?3
         ),
         linked AS (
             SELECT id FROM work_items WHERE project_slug = ?1 AND pr_number = ?2
             UNION SELECT item_id FROM pr_task_refs WHERE project_slug = ?1 AND pr_number = ?2
         ),
         tasks AS (
             SELECT id FROM linked
             UNION SELECT parent_id FROM work_items
             WHERE id IN (SELECT id FROM linked) AND parent_id IS NOT NULL
         ),
         scopes AS (
             SELECT 'pr:' || ?2 AS scope_key UNION SELECT 'item:' || id FROM tasks
         )
         SELECT 1 FROM own
         JOIN api_tokens t ON LOWER(t.agent_id) = LOWER(own.author_id)
         WHERE t.member_id IS NOT NULL
         UNION ALL
         SELECT 1 FROM delegated_branches
         WHERE project_slug = ?1 AND branch IN (SELECT branch FROM branches)
         UNION ALL
         SELECT 1 FROM delegated_scopes
         WHERE project_slug = ?1 AND scope_key IN (SELECT scope_key FROM scopes)
         UNION ALL
         SELECT 1 FROM dispatch_runs
         WHERE project_slug = ?1 AND permission_profile = 'worktree_edit'
           AND json_array_length(origin_json, '$.member_ids') > 0
           AND (worktree_branch IN (SELECT branch FROM branches)
                OR scope_key IN (SELECT scope_key FROM scopes))",
        params![project_slug, pr_number, head_branch],
    )
}

/// Whether work with this origin may run as an edit session for `agent_id` on the project.
///
/// A hub that has never had a member has nobody to restrict. Otherwise an unrecorded origin is
/// talk, and everyone behind the work, the hub owner included, must own the agent or hold a grant
/// from its owner.
pub(crate) fn may_work(
    conn: &Connection,
    agent_id: &str,
    project_slug: &str,
    origin: Option<&Origin>,
) -> BridgeResult<bool> {
    if !has_members(conn)? {
        return Ok(true);
    }
    let Some(origin) = origin.filter(|origin| !origin.unrecorded) else {
        return Ok(false);
    };
    let Some(owner) = member_of(conn, agent_id)? else {
        for member in &origin.member_ids {
            if !granted(conn, member, project_slug)? {
                return Ok(false);
            }
        }
        return Ok(true);
    };
    if origin.involves_owner() && !lent(conn, &owner, HUB_OWNER_GRANTEE, project_slug)? {
        return Ok(false);
    }
    for member in &origin.member_ids {
        if *member != owner && !lent(conn, &owner, member, project_slug)? {
            return Ok(false);
        }
    }
    Ok(true)
}

const MEMBER_GRANT_SELECT: &str =
    "SELECT owner_id, grantee_id, project_slug, created_at FROM member_work_grants";

fn row_to_member_grant(row: &Row<'_>) -> rusqlite::Result<MemberWorkGrant> {
    Ok(MemberWorkGrant {
        owner_id: row.get(0)?,
        grantee_id: row.get(1)?,
        project_slug: row.get(2)?,
        created_at: row.get(3)?,
    })
}

/// Lets `grantee_id` hand work to `owner_id`'s agents on one project. Repeating it is a no-op.
pub(crate) fn set_member_grant(
    conn: &mut Connection,
    owner_id: &str,
    grantee_id: &str,
    project_slug: &str,
) -> BridgeResult<MemberWorkGrant> {
    if owner_id == grantee_id {
        return Err(BridgeError::InvalidInput(
            "your own agents already take work from you".to_string(),
        ));
    }
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin set_member_grant tx", &err))?;
    require_active_member(&tx, owner_id)?;
    if !can_contribute(&tx, owner_id, project_slug)? {
        return Err(BridgeError::Conflict(format!(
            "you need the contributor or admin role on '{project_slug}' to give work permission"
        )));
    }
    // An unknown person reads the same as one without the role.
    if grantee_id != HUB_OWNER_GRANTEE && !can_contribute(&tx, grantee_id, project_slug)? {
        return Err(BridgeError::Conflict(format!(
            "only a contributor or admin on '{project_slug}' can be given work permission"
        )));
    }
    tx.execute(
        "INSERT OR IGNORE INTO member_work_grants (owner_id, grantee_id, project_slug, created_at)
         VALUES (?1, ?2, ?3, ?4)",
        params![owner_id, grantee_id, project_slug, now_rfc3339()],
    )
    .map_err(|err| map_sqlite_err("insert member work grant", &err))?;
    let grant = tx
        .query_row(
            &format!(
                "{MEMBER_GRANT_SELECT}
                 WHERE owner_id = ?1 AND grantee_id = ?2 AND project_slug = ?3"
            ),
            params![owner_id, grantee_id, project_slug],
            row_to_member_grant,
        )
        .map_err(|err| map_sqlite_err("read member work grant", &err))?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit set_member_grant tx", &err))?;
    Ok(grant)
}

/// Takes a member's grant back, returning `false` if there was none.
pub(crate) fn remove_member_grant(
    conn: &Connection,
    owner_id: &str,
    grantee_id: &str,
    project_slug: &str,
) -> BridgeResult<bool> {
    let removed = conn
        .execute(
            "DELETE FROM member_work_grants
             WHERE owner_id = ?1 AND grantee_id = ?2 AND project_slug = ?3",
            params![owner_id, grantee_id, project_slug],
        )
        .map_err(|err| map_sqlite_err("delete member work grant", &err))?;
    Ok(removed > 0)
}

pub(crate) fn list_member_grants(
    conn: &Connection,
    owner_id: &str,
) -> BridgeResult<Vec<MemberWorkGrant>> {
    let mut stmt = conn
        .prepare(&format!(
            "{MEMBER_GRANT_SELECT} WHERE owner_id = ?1 ORDER BY project_slug ASC, grantee_id ASC"
        ))
        .map_err(|err| map_sqlite_err("prepare list_member_grants", &err))?;
    stmt.query_map(params![owner_id], row_to_member_grant)
        .and_then(Iterator::collect)
        .map_err(|err| map_sqlite_err("list member work grants", &err))
}

/// Lets a member hand work to the hub owner's agents on one project. Repeating it is a no-op.
pub(crate) fn set_grant(
    conn: &mut Connection,
    member_id: &str,
    project_slug: &str,
) -> BridgeResult<DelegationGrant> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin set_grant tx", &err))?;
    require_active_member(&tx, member_id)?;
    if !can_contribute(&tx, member_id, project_slug)? {
        return Err(BridgeError::Conflict(format!(
            "member '{member_id}' needs the contributor or admin role on '{project_slug}' to be \
             given work permission"
        )));
    }
    tx.execute(
        "INSERT OR IGNORE INTO delegation_grants (member_id, project_slug, created_at)
         VALUES (?1, ?2, ?3)",
        params![member_id, project_slug, now_rfc3339()],
    )
    .map_err(|err| map_sqlite_err("insert delegation grant", &err))?;
    let grant = tx
        .query_row(
            &format!("{GRANT_SELECT} WHERE member_id = ?1 AND project_slug = ?2"),
            params![member_id, project_slug],
            row_to_grant,
        )
        .map_err(|err| map_sqlite_err("read delegation grant", &err))?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit set_grant tx", &err))?;
    Ok(grant)
}

/// Takes the grant back, returning `false` if there was none.
pub(crate) fn remove_grant(
    conn: &Connection,
    member_id: &str,
    project_slug: &str,
) -> BridgeResult<bool> {
    let removed = conn
        .execute(
            "DELETE FROM delegation_grants WHERE member_id = ?1 AND project_slug = ?2",
            params![member_id, project_slug],
        )
        .map_err(|err| map_sqlite_err("delete delegation grant", &err))?;
    Ok(removed > 0)
}

pub(crate) fn list_grants(
    conn: &Connection,
    project_slug: &str,
) -> BridgeResult<Vec<DelegationGrant>> {
    let mut stmt = conn
        .prepare(&format!(
            "{GRANT_SELECT} WHERE project_slug = ?1 ORDER BY created_at ASC, member_id ASC"
        ))
        .map_err(|err| map_sqlite_err("prepare list_grants", &err))?;
    stmt.query_map(params![project_slug], row_to_grant)
        .and_then(Iterator::collect)
        .map_err(|err| map_sqlite_err("list delegation grants", &err))
}
