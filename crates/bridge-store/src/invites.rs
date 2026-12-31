//! Invitations to join a project. Only the hash of an invite code is stored.

use bridge_core::{
    AgentRole, BridgeError, BridgeResult, CreateInvite, CreateToken, CreatedInvite,
    DEFAULT_INVITE_TTL_SECS, MAX_INVITE_TTL_SECS, MAX_MEMBER_HANDLE_LEN, MAX_MEMBER_NAME_LEN,
    MIN_INVITE_TTL_SECS, MemberRole, ProjectInvite, RedeemInvite, RedeemedInvite, format_timestamp,
    generate_invite_code, hash_token, now_rfc3339, now_utc, rfc3339_after_secs_from,
};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use uuid::Uuid;

use crate::helpers::{map_sqlite_err, parse_stored_enum, require_non_empty};

const INVITE_SELECT: &str = "SELECT id, project_slug, role, code_prefix, created_by, created_at, \
     expires_at, revoked_at, redeemed_at, redeemed_member_id FROM project_invites";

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
        redeemed_at: row.get(8)?,
        redeemed_member_id: row.get(9)?,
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
        redeemed_at: None,
        redeemed_member_id: None,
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

/// Looks up a code by its hash. Timestamps are fixed width, so text order is time order. A code
/// that has been used counts as inactive.
pub(crate) fn find_active_invite(
    conn: &Connection,
    code: &str,
) -> BridgeResult<Option<ProjectInvite>> {
    conn.query_row(
        &format!(
            "{INVITE_SELECT} WHERE code_hash = ?1 AND revoked_at IS NULL
             AND redeemed_at IS NULL AND expires_at > ?2"
        ),
        params![hash_token(code), now_rfc3339()],
        row_to_invite,
    )
    .optional()
    .map_err(|err| map_sqlite_err("find invite", &err))?
    .map(with_role)
    .transpose()
}

/// Joins the invite's project as a new member. See `BridgeStore::redeem_invite`.
pub(crate) fn redeem_invite(
    conn: &mut Connection,
    input: &RedeemInvite,
) -> BridgeResult<RedeemedInvite> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin redeem_invite tx", &err))?;
    // Checked first, so someone without a usable code learns nothing about which handles exist.
    let invite = find_active_invite(&tx, input.code.trim())?.ok_or_else(|| {
        BridgeError::NotFound("invite (it may be used, expired or revoked)".to_string())
    })?;

    // Mentions are matched in lowercase.
    let handle = require_non_empty("handle", &input.handle)?.to_ascii_lowercase();
    if handle.len() > MAX_MEMBER_HANDLE_LEN {
        return Err(BridgeError::InvalidInput(format!(
            "a handle can be at most {MAX_MEMBER_HANDLE_LEN} characters"
        )));
    }
    let display_name = input
        .display_name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or(&handle)
        .to_string();
    if display_name.chars().count() > MAX_MEMBER_NAME_LEN
        || display_name.chars().any(char::is_control)
    {
        return Err(BridgeError::InvalidInput(format!(
            "a display name is one line of at most {MAX_MEMBER_NAME_LEN} characters"
        )));
    }

    let member = crate::members::create_member(&tx, &display_name)?;
    let membership =
        crate::members::write_membership(&tx, &member.id, &invite.project_slug, invite.role)?;
    // The project role decides what they may do. The token only needs to be able to write what
    // every member can, such as their own read marks.
    let token = crate::tokens::write_member_token(
        &tx,
        &member.id,
        &CreateToken {
            name: format!("{display_name} (sign-in)"),
            agent_id: handle,
            role: AgentRole::Agent,
            model: None,
        },
    )?;
    tx.execute(
        "UPDATE project_invites SET redeemed_at = ?1, redeemed_member_id = ?2 WHERE id = ?3",
        params![now_rfc3339(), member.id, invite.id],
    )
    .map_err(|err| map_sqlite_err("mark invite redeemed", &err))?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit redeem_invite tx", &err))?;

    Ok(RedeemedInvite {
        member,
        membership,
        token,
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use bridge_core::UpsertProject;
    use jiff::SignedDuration;

    use super::*;

    #[test]
    fn expired_invite_is_not_active() {
        let mut conn = Connection::open_in_memory().unwrap();
        crate::schema::init_schema(&conn).unwrap();
        let project: UpsertProject =
            serde_json::from_value(serde_json::json!({ "slug": "alpha", "name": "alpha" }))
                .unwrap();
        crate::projects::upsert_project(&mut conn, project).unwrap();

        let created = create_invite(
            &mut conn,
            &CreateInvite {
                project_slug: "alpha".to_string(),
                role: MemberRole::Contributor,
                created_by: "owner".to_string(),
                expires_in_secs: None,
            },
        )
        .unwrap();
        assert_eq!(
            find_active_invite(&conn, &created.code).unwrap(),
            Some(created.invite.clone())
        );

        let expired_at = format_timestamp(
            now_utc()
                .checked_sub(SignedDuration::from_secs(60))
                .unwrap(),
        );
        conn.execute(
            "UPDATE project_invites SET expires_at = ?1 WHERE id = ?2",
            params![expired_at, created.invite.id],
        )
        .unwrap();

        assert_eq!(find_active_invite(&conn, &created.code).unwrap(), None);
        let listed = list_invites(&conn, "alpha").unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].expires_at, expired_at);
        assert_eq!(listed[0].revoked_at, None);
        assert_eq!(listed[0].redeemed_at, None);
    }
}
