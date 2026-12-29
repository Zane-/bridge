//! Collaborators and their per-project roles.

use bridge_core::{BridgeError, BridgeResult, Member, MemberRole, ProjectMembership, now_rfc3339};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use uuid::Uuid;

use crate::helpers::{map_sqlite_err, parse_stored_enum, require_non_empty};

const MEMBER_SELECT: &str =
    "SELECT id, display_name, created_at, revoked_at, daily_turn_limit FROM members";

const MEMBERSHIP_SELECT: &str =
    "SELECT member_id, project_slug, role, created_at, updated_at FROM project_memberships";

fn row_to_member(row: &Row<'_>) -> rusqlite::Result<Member> {
    Ok(Member {
        id: row.get(0)?,
        display_name: row.get(1)?,
        created_at: row.get(2)?,
        revoked_at: row.get(3)?,
        daily_turn_limit: row.get(4)?,
    })
}

fn row_to_membership(row: &Row<'_>) -> rusqlite::Result<(ProjectMembership, String)> {
    let role_raw: String = row.get(2)?;
    let membership = ProjectMembership {
        member_id: row.get(0)?,
        project_slug: row.get(1)?,
        // Replaced by `with_role` once the stored text parses.
        role: MemberRole::Viewer,
        created_at: row.get(3)?,
        updated_at: row.get(4)?,
    };
    Ok((membership, role_raw))
}

fn with_role(
    (membership, role_raw): (ProjectMembership, String),
) -> BridgeResult<ProjectMembership> {
    Ok(ProjectMembership {
        role: parse_stored_enum("project_memberships.role", &role_raw)?,
        ..membership
    })
}

fn fetch_member(conn: &Connection, member_id: &str) -> BridgeResult<Member> {
    conn.query_row(
        &format!("{MEMBER_SELECT} WHERE id = ?1"),
        params![member_id],
        row_to_member,
    )
    .optional()
    .map_err(|err| map_sqlite_err("query member", &err))?
    .ok_or_else(|| BridgeError::NotFound(format!("member '{member_id}'")))
}

/// Returns the member, or a conflict if they have been revoked.
pub(crate) fn require_active_member(conn: &Connection, member_id: &str) -> BridgeResult<Member> {
    let member = fetch_member(conn, member_id)?;
    if member.revoked_at.is_some() {
        return Err(BridgeError::Conflict(format!(
            "member '{member_id}' has been revoked"
        )));
    }
    Ok(member)
}

/// Returns a not-found error unless the project exists.
pub(crate) fn require_project(conn: &Connection, slug: &str) -> BridgeResult<()> {
    let exists: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM projects WHERE slug = ?1)",
            params![slug],
            |row| row.get(0),
        )
        .map_err(|err| map_sqlite_err("check project", &err))?;
    if exists {
        Ok(())
    } else {
        Err(BridgeError::NotFound(format!("project '{slug}'")))
    }
}

pub(crate) fn create_member(conn: &Connection, display_name: &str) -> BridgeResult<Member> {
    let member = Member {
        id: Uuid::new_v4().to_string(),
        display_name: require_non_empty("display_name", display_name)?.to_string(),
        created_at: now_rfc3339(),
        revoked_at: None,
        daily_turn_limit: None,
    };
    conn.execute(
        "INSERT INTO members (id, display_name, created_at, revoked_at) VALUES (?1, ?2, ?3, NULL)",
        params![member.id, member.display_name, member.created_at],
    )
    .map_err(|err| map_sqlite_err("insert member", &err))?;
    Ok(member)
}

pub(crate) fn list_members(conn: &Connection) -> BridgeResult<Vec<Member>> {
    let mut stmt = conn
        .prepare(&format!(
            "{MEMBER_SELECT} ORDER BY created_at ASC, rowid ASC"
        ))
        .map_err(|err| map_sqlite_err("prepare list_members", &err))?;
    stmt.query_map([], row_to_member)
        .and_then(Iterator::collect)
        .map_err(|err| map_sqlite_err("list members", &err))
}

/// See `BridgeStore::set_member_daily_turn_limit`.
pub(crate) fn set_daily_turn_limit(
    conn: &mut Connection,
    member_id: &str,
    limit: Option<u32>,
) -> BridgeResult<Member> {
    // Talking is always allowed, so a limit can't be used to mute someone.
    if limit == Some(0) {
        return Err(BridgeError::InvalidInput(
            "a daily turn limit must be at least 1".to_string(),
        ));
    }
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin set_daily_turn_limit tx", &err))?;
    let member = require_active_member(&tx, member_id)?;
    tx.execute(
        "UPDATE members SET daily_turn_limit = ?1 WHERE id = ?2",
        params![limit, member.id],
    )
    .map_err(|err| map_sqlite_err("set daily turn limit", &err))?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit set_daily_turn_limit tx", &err))?;
    Ok(Member {
        daily_turn_limit: limit,
        ..member
    })
}

/// The projects whose approval cards the member may decide: those they are Admin on, along with
/// every project sharing their repository or checkout, so that a role on one project never reaches
/// another's code. Projects that name no repository share the hub's default.
pub(crate) fn approval_projects(conn: &Connection, member_id: &str) -> BridgeResult<Vec<String>> {
    let mut stmt = conn
        .prepare(
            "WITH admin_of AS (
                 SELECT project_slug FROM project_memberships
                 WHERE member_id = ?1 AND role = 'admin'
             )
             SELECT project_slug FROM admin_of AS mine
             WHERE NOT EXISTS (
                 SELECT 1 FROM project_places AS here
                 JOIN project_places AS there ON there.place = here.place
                 WHERE here.project_slug = LOWER(mine.project_slug)
                   AND there.project_slug NOT IN (SELECT LOWER(project_slug) FROM admin_of)
             )
             ORDER BY 1",
        )
        .map_err(|err| map_sqlite_err("prepare approval_projects", &err))?;
    stmt.query_map(params![member_id], |row| row.get(0))
        .and_then(Iterator::collect)
        .map_err(|err| map_sqlite_err("list approval projects", &err))
}

/// Each active member's sign-in token. Redeeming an invite mints the member's first token, so
/// later ones, which are for their agents, don't count. Token rows are never deleted, so `rowid`
/// gives the order they were minted in even if the clock stepped back.
const SIGN_IN_TOKENS: &str = "FROM project_invites i
    JOIN members m ON m.id = i.redeemed_member_id AND m.revoked_at IS NULL
    JOIN api_tokens t ON t.id = (
        SELECT first.id FROM api_tokens first WHERE first.member_id = m.id
        ORDER BY first.rowid LIMIT 1
    )";

/// See `BridgeStore::list_member_sign_in_handles`.
pub(crate) fn sign_in_handles(conn: &Connection) -> BridgeResult<Vec<String>> {
    let mut stmt = conn
        .prepare(&format!(
            "SELECT LOWER(t.agent_id) {SIGN_IN_TOKENS} ORDER BY 1"
        ))
        .map_err(|err| map_sqlite_err("prepare sign_in_handles", &err))?;
    stmt.query_map([], |row| row.get(0))
        .and_then(Iterator::collect)
        .map_err(|err| map_sqlite_err("list sign-in handles", &err))
}

/// Lowercase handles that anyone has signed in with as a member, removed members included. For
/// describing past activity only: it says nothing about who has access now.
pub(crate) fn sign_in_handles_ever(conn: &Connection) -> BridgeResult<Vec<String>> {
    let mut stmt = conn
        .prepare(
            "SELECT LOWER(t.agent_id) FROM project_invites i
             JOIN api_tokens t ON t.id = (
                 SELECT first.id FROM api_tokens first WHERE first.member_id = i.redeemed_member_id
                 ORDER BY first.rowid LIMIT 1
             )",
        )
        .map_err(|err| map_sqlite_err("prepare sign_in_handles_ever", &err))?;
    stmt.query_map([], |row| row.get(0))
        .and_then(Iterator::collect)
        .map_err(|err| map_sqlite_err("list past sign-in handles", &err))
}

/// The sign-in handles of the people `owner_id` lets hand work to their agents, on any project.
/// A grant that a Viewer demotion has suspended doesn't count.
pub(crate) fn work_grantee_handles(conn: &Connection, owner_id: &str) -> BridgeResult<Vec<String>> {
    let mut stmt = conn
        .prepare(&format!(
            "SELECT LOWER(t.agent_id) {SIGN_IN_TOKENS}
             WHERE m.id IN (
                 SELECT g.grantee_id FROM member_work_grants g
                 JOIN project_memberships lender ON lender.member_id = g.owner_id
                     AND lender.project_slug = g.project_slug
                     AND lender.role IN ('contributor', 'admin')
                 JOIN project_memberships borrower ON borrower.member_id = g.grantee_id
                     AND borrower.project_slug = g.project_slug
                     AND borrower.role IN ('contributor', 'admin')
                 WHERE g.owner_id = ?1
             )
             ORDER BY 1"
        ))
        .map_err(|err| map_sqlite_err("prepare work_grantee_handles", &err))?;
    stmt.query_map(params![owner_id], |row| row.get(0))
        .and_then(Iterator::collect)
        .map_err(|err| map_sqlite_err("list work grantee handles", &err))
}

/// The ID of the token the member got by redeeming their invite: the one they sign in with, as
/// opposed to those they made for their agents.
pub(crate) fn sign_in_token_id(conn: &Connection, member_id: &str) -> BridgeResult<Option<String>> {
    conn.query_row(
        &format!("SELECT t.id {SIGN_IN_TOKENS} WHERE m.id = ?1 LIMIT 1"),
        params![member_id],
        |row| row.get(0),
    )
    .optional()
    .map_err(|err| map_sqlite_err("look up sign-in token", &err))
}

pub(crate) fn set_membership(
    conn: &mut Connection,
    member_id: &str,
    project_slug: &str,
    role: MemberRole,
) -> BridgeResult<ProjectMembership> {
    let member_id = require_non_empty("member_id", member_id)?;
    let slug = require_non_empty("project_slug", project_slug)?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin set_membership tx", &err))?;

    let stored = write_membership(&tx, member_id, slug, role)?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit set_membership tx", &err))?;
    Ok(stored)
}

/// The body of [`set_membership`], for callers that already hold a transaction.
pub(crate) fn write_membership(
    conn: &Connection,
    member_id: &str,
    slug: &str,
    role: MemberRole,
) -> BridgeResult<ProjectMembership> {
    require_active_member(conn, member_id)?;
    // Some lookups fold slug case, so a role on `Foo` would also read a project named `foo`.
    if slug.chars().any(char::is_uppercase) {
        return Err(BridgeError::InvalidInput(format!(
            "members can only join a project with a lowercase slug, not '{slug}'"
        )));
    }
    require_project(conn, slug)?;

    conn.execute(
        "INSERT INTO project_memberships (member_id, project_slug, role, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?4)
         ON CONFLICT (member_id, project_slug)
         DO UPDATE SET role = excluded.role, updated_at = excluded.updated_at",
        params![member_id, slug, role.as_str(), now_rfc3339()],
    )
    .map_err(|err| map_sqlite_err("upsert membership", &err))?;
    let stored = conn
        .query_row(
            &format!("{MEMBERSHIP_SELECT} WHERE member_id = ?1 AND project_slug = ?2"),
            params![member_id, slug],
            row_to_membership,
        )
        .map_err(|err| map_sqlite_err("read membership", &err))?;
    with_role(stored)
}

pub(crate) fn remove_membership(
    conn: &mut Connection,
    member_id: &str,
    project_slug: &str,
) -> BridgeResult<bool> {
    let (member_id, slug) = (member_id.trim(), project_slug.trim());
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin remove_membership tx", &err))?;
    // Rejoining must not bring an old work grant back.
    tx.execute(
        "DELETE FROM delegation_grants WHERE member_id = ?1 AND project_slug = ?2",
        params![member_id, slug],
    )
    .map_err(|err| map_sqlite_err("delete delegation grant", &err))?;
    tx.execute(
        "DELETE FROM member_work_grants
         WHERE project_slug = ?2 AND (owner_id = ?1 OR grantee_id = ?1)",
        params![member_id, slug],
    )
    .map_err(|err| map_sqlite_err("delete member work grants", &err))?;
    let removed = tx
        .execute(
            "DELETE FROM project_memberships WHERE member_id = ?1 AND project_slug = ?2",
            params![member_id, slug],
        )
        .map_err(|err| map_sqlite_err("delete membership", &err))?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit remove_membership tx", &err))?;
    Ok(removed > 0)
}

pub(crate) fn list_memberships(
    conn: &Connection,
    member_id: Option<&str>,
    project_slug: Option<&str>,
) -> BridgeResult<Vec<ProjectMembership>> {
    let mut stmt = conn
        .prepare(&format!(
            "{MEMBERSHIP_SELECT}
             WHERE (?1 IS NULL OR member_id = ?1) AND (?2 IS NULL OR project_slug = ?2)
             ORDER BY project_slug ASC, created_at ASC, member_id ASC"
        ))
        .map_err(|err| map_sqlite_err("prepare list_memberships", &err))?;
    let rows: Vec<(ProjectMembership, String)> = stmt
        .query_map(
            params![member_id.map(str::trim), project_slug.map(str::trim)],
            row_to_membership,
        )
        .and_then(Iterator::collect)
        .map_err(|err| map_sqlite_err("list memberships", &err))?;
    rows.into_iter().map(with_role).collect()
}

/// Revokes a member, their tokens and their project roles together. Repeating it is a no-op.
pub(crate) fn revoke_member(conn: &mut Connection, member_id: &str) -> BridgeResult<Member> {
    let member_id = require_non_empty("member_id", member_id)?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin revoke_member tx", &err))?;
    let existing = fetch_member(&tx, member_id)?;
    if existing.revoked_at.is_some() {
        return Ok(existing);
    }

    let revoked_at = now_rfc3339();
    tx.execute(
        "UPDATE members SET revoked_at = ?1 WHERE id = ?2",
        params![revoked_at, member_id],
    )
    .map_err(|err| map_sqlite_err("revoke member", &err))?;
    tx.execute(
        "UPDATE api_tokens SET revoked_at = ?1 WHERE member_id = ?2 AND revoked_at IS NULL",
        params![revoked_at, member_id],
    )
    .map_err(|err| map_sqlite_err("revoke member tokens", &err))?;
    tx.execute(
        "DELETE FROM delegation_grants WHERE member_id = ?1",
        params![member_id],
    )
    .map_err(|err| map_sqlite_err("delete member grants", &err))?;
    tx.execute(
        "DELETE FROM member_work_grants WHERE owner_id = ?1 OR grantee_id = ?1",
        params![member_id],
    )
    .map_err(|err| map_sqlite_err("delete member work grants", &err))?;
    tx.execute(
        "DELETE FROM project_memberships WHERE member_id = ?1",
        params![member_id],
    )
    .map_err(|err| map_sqlite_err("delete member roles", &err))?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit revoke_member tx", &err))?;

    Ok(Member {
        revoked_at: Some(revoked_at),
        ..existing
    })
}
