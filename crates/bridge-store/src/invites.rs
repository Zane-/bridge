//! Invitations to join a project. Only the hash of an invite code is stored.

use bridge_core::{
    BridgeError, BridgeResult, CreateInvite, CreatedInvite, DEFAULT_INVITE_TTL_SECS,
    MAX_INVITE_TTL_SECS, MIN_INVITE_TTL_SECS, MemberRole, ProjectInvite, format_timestamp,
    generate_invite_code, hash_token, now_rfc3339, now_utc, rfc3339_after_secs_from,
};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use uuid::Uuid;

use crate::helpers::{map_sqlite_err, parse_stored_enum, require_non_empty};

const INVITE_SELECT: &str = "SELECT id, project_slug, role, code_prefix, created_by, created_at, \
     expires_at, revoked_at FROM project_invites";

fn row_to_invite(row: &Row<'_>) -> rusqlite::Result<(ProjectInvite, String)> {
    let role_raw: String = row.get(2)?;
    let invite = ProjectInvite {
        id: row.get(0)?,
        project_slug: row.get(1)?,
        // Replaced by `with_role` once the stored text parses.
        role: MemberRole::Viewer,
        code_prefix: row.get(3)?,
        created_by: row.get(4)?,
        created_at: row.get(5)?,
        expires_at: row.get(6)?,
        revoked_at: row.get(7)?,
    };
    Ok((invite, role_raw))
}

fn with_role((invite, role_raw): (ProjectInvite, String)) -> BridgeResult<ProjectInvite> {
    Ok(ProjectInvite {
        role: parse_stored_enum("project_invites.role", &role_raw)?,
        ..invite
    })
}

pub(crate) fn create_invite(
    conn: &mut Connection,
    input: &CreateInvite,
) -> BridgeResult<CreatedInvite> {
    let slug = require_non_empty("project_slug", &input.project_slug)?;
    let created_by = require_non_empty("created_by", &input.created_by)?;
    let ttl = input.expires_in_secs.unwrap_or(DEFAULT_INVITE_TTL_SECS);
    if !(MIN_INVITE_TTL_SECS..=MAX_INVITE_TTL_SECS).contains(&ttl) {
        return Err(BridgeError::InvalidInput(format!(
            "expires_in_secs must be between {MIN_INVITE_TTL_SECS} and {MAX_INVITE_TTL_SECS}"
        )));
    }

    let (code, code_prefix, code_hash) = generate_invite_code();
    let now = now_utc();
    let invite = ProjectInvite {
        id: Uuid::new_v4().to_string(),
        project_slug: slug.to_string(),
        role: input.role,
        code_prefix,
        created_by: created_by.to_string(),
        created_at: format_timestamp(now),
        expires_at: rfc3339_after_secs_from(now, ttl)?,
        revoked_at: None,
    };

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin create_invite tx", &err))?;
    crate::members::require_project(&tx, slug)?;
    tx.execute(
        "INSERT INTO project_invites (id, project_slug, role, code_prefix, code_hash, created_by,
                                      created_at, expires_at, revoked_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, NULL)",
        params![
            invite.id,
            invite.project_slug,
            invite.role.as_str(),
            invite.code_prefix,
            code_hash,
            invite.created_by,
            invite.created_at,
            invite.expires_at,
        ],
    )
    .map_err(|err| map_sqlite_err("insert invite", &err))?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit create_invite tx", &err))?;

    Ok(CreatedInvite { invite, code })
}

pub(crate) fn list_invites(
    conn: &Connection,
    project_slug: &str,
) -> BridgeResult<Vec<ProjectInvite>> {
    let mut stmt = conn
        .prepare(&format!(
            "{INVITE_SELECT} WHERE project_slug = ?1 ORDER BY created_at DESC, rowid DESC"
        ))
        .map_err(|err| map_sqlite_err("prepare list_invites", &err))?;
    let rows: Vec<(ProjectInvite, String)> = stmt
        .query_map(params![project_slug.trim()], row_to_invite)
        .and_then(Iterator::collect)
        .map_err(|err| map_sqlite_err("list invites", &err))?;
    rows.into_iter().map(with_role).collect()
}

pub(crate) fn revoke_invite(conn: &Connection, invite_id: &str) -> BridgeResult<ProjectInvite> {
    let id = require_non_empty("invite_id", invite_id)?;
    conn.execute(
        "UPDATE project_invites SET revoked_at = ?1 WHERE id = ?2 AND revoked_at IS NULL",
        params![now_rfc3339(), id],
    )
    .map_err(|err| map_sqlite_err("revoke invite", &err))?;
    let stored = conn
        .query_row(
            &format!("{INVITE_SELECT} WHERE id = ?1"),
            params![id],
            row_to_invite,
        )
        .optional()
        .map_err(|err| map_sqlite_err("read invite", &err))?
        .ok_or_else(|| BridgeError::NotFound(format!("invite '{id}'")))?;
    with_role(stored)
}

/// Looks up a code by its hash. Timestamps are fixed width, so text order is time order.
pub(crate) fn find_active_invite(
    conn: &Connection,
    code: &str,
) -> BridgeResult<Option<ProjectInvite>> {
    conn.query_row(
        &format!("{INVITE_SELECT} WHERE code_hash = ?1 AND revoked_at IS NULL AND expires_at > ?2"),
        params![hash_token(code), now_rfc3339()],
        row_to_invite,
    )
    .optional()
    .map_err(|err| map_sqlite_err("find invite", &err))?
    .map(with_role)
    .transpose()
}
