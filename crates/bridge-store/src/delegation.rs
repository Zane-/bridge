//! Who may hand work to the hub owner's agents.
//!
//! Anyone on a project can talk to an agent. Work (an edit session) needs a grant from the agent's
//! owner, per person and per project. Only the hub owner can grant so far, so a member's agents
//! take work from that member alone.

use bridge_core::{BridgeError, BridgeResult, DelegationGrant, Origin, now_rfc3339};
use rusqlite::{Connection, Params, Row, TransactionBehavior, params};

use crate::helpers::map_sqlite_err;
use crate::members::require_active_member;
use crate::origin::member_of;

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
fn can_contribute(conn: &Connection, member_id: &str, project_slug: &str) -> BridgeResult<bool> {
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

/// Whether work with this origin may run as an edit session for `agent_id` on the project.
///
/// A hub that has never had a member has nobody to restrict. Otherwise an unrecorded origin is
/// talk, and everyone behind the work must own the agent or hold a grant from its owner.
pub(crate) fn may_work(
    conn: &Connection,
    agent_id: &str,
    project_slug: &str,
    origin: Option<&Origin>,
) -> BridgeResult<bool> {
    let has_members = exists(
        conn,
        "SELECT 1 FROM api_tokens WHERE member_id IS NOT NULL",
        [],
    )?;
    if !has_members {
        return Ok(true);
    }
    let Some(origin) = origin else {
        return Ok(false);
    };
    let agent_owner = member_of(conn, agent_id)?;
    if agent_owner.is_some() && origin.involves_owner() {
        return Ok(false);
    }
    for member in &origin.member_ids {
        let allowed = match &agent_owner {
            Some(owner) => owner == member,
            None => granted(conn, member, project_slug)?,
        };
        if !allowed {
            return Ok(false);
        }
    }
    Ok(true)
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
