//! API bearer token persistence, constant-time authentication, and revocation.

use bridge_core::{
    AgentRole, BridgeError, BridgeResult, CreateToken, CreatedToken, SYSTEM_AUTHOR_ID, TokenRecord,
    generate_token, hash_token, normalize_token_model, now_rfc3339, verify_token_hash,
};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params, params_from_iter};
use uuid::Uuid;

use crate::helpers::{map_sqlite_err, parse_stored_enum, require_non_empty};

const TOKEN_SELECT: &str = "
    SELECT id, name, agent_id, role, token_prefix, created_at, revoked_at, model, member_id
    FROM api_tokens
";

/// Handles that address the hub or everyone, so no member may hold them.
const RESERVED_HANDLES: [&str; 2] = [SYSTEM_AUTHOR_ID, "all"];

fn row_to_token(row: &Row<'_>) -> BridgeResult<TokenRecord> {
    let role_raw: String = row
        .get(3)
        .map_err(|err| map_sqlite_err("read api_tokens.role", &err))?;
    let role: AgentRole = parse_stored_enum("api_tokens.role", &role_raw)?;

    Ok(TokenRecord {
        id: row
            .get(0)
            .map_err(|err| map_sqlite_err("read api_tokens.id", &err))?,
        name: row
            .get(1)
            .map_err(|err| map_sqlite_err("read api_tokens.name", &err))?,
        agent_id: row
            .get(2)
            .map_err(|err| map_sqlite_err("read api_tokens.agent_id", &err))?,
        role,
        token_prefix: row
            .get(4)
            .map_err(|err| map_sqlite_err("read api_tokens.token_prefix", &err))?,
        created_at: row
            .get(5)
            .map_err(|err| map_sqlite_err("read api_tokens.created_at", &err))?,
        revoked_at: row
            .get(6)
            .map_err(|err| map_sqlite_err("read api_tokens.revoked_at", &err))?,
        model: row
            .get(7)
            .map_err(|err| map_sqlite_err("read api_tokens.model", &err))?,
        member_id: row
            .get(8)
            .map_err(|err| map_sqlite_err("read api_tokens.member_id", &err))?,
    })
}

/// Mints a new hub-owner bearer token, storing only its SHA-256 hash and non-secret display prefix.
pub(crate) fn create_token(
    conn: &mut Connection,
    input: &CreateToken,
) -> BridgeResult<CreatedToken> {
    let agent_id = require_non_empty("agent_id", &input.agent_id)?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin create_token tx", &err))?;
    if exists(
        &tx,
        "SELECT 1 FROM api_tokens WHERE LOWER(agent_id) = LOWER(?1) AND member_id IS NOT NULL",
        &[agent_id],
    )? {
        return Err(handle_taken(agent_id));
    }
    let created = insert_token(&tx, input, None)?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit create_token tx", &err))?;
    Ok(created)
}

/// Mints a token owned by an active member.
///
/// Messages, reviews and claims are attributed by handle, so a member may only take a handle that
/// is unused or already theirs.
pub(crate) fn create_member_token(
    conn: &mut Connection,
    member_id: &str,
    input: &CreateToken,
) -> BridgeResult<CreatedToken> {
    let member_id = require_non_empty("member_id", member_id)?;
    let agent_id = require_non_empty("agent_id", &input.agent_id)?;
    if input.role == AgentRole::Admin {
        return Err(BridgeError::InvalidInput(
            "a member token cannot have the hub admin role".to_string(),
        ));
    }
    if !agent_id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(BridgeError::InvalidInput(
            "a member handle may only use ASCII letters, digits, '-', '_' and '.'".to_string(),
        ));
    }
    if RESERVED_HANDLES
        .iter()
        .any(|reserved| agent_id.eq_ignore_ascii_case(reserved))
    {
        return Err(handle_taken(agent_id));
    }

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin create_member_token tx", &err))?;
    crate::members::require_active_member(&tx, member_id)?;

    let already_theirs = exists(
        &tx,
        "SELECT 1 FROM api_tokens WHERE LOWER(agent_id) = LOWER(?1) AND member_id = ?2",
        &[agent_id, member_id],
    )?;
    if !already_theirs
        && exists(
            &tx,
            "SELECT 1 FROM api_tokens WHERE LOWER(agent_id) = LOWER(?1)
             UNION ALL SELECT 1 FROM agents WHERE LOWER(agent_id) = LOWER(?1)
             UNION ALL SELECT 1 FROM messages WHERE LOWER(author_id) = LOWER(?1)",
            &[agent_id],
        )?
    {
        return Err(handle_taken(agent_id));
    }

    let created = insert_token(&tx, input, Some(member_id))?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit create_member_token tx", &err))?;
    Ok(created)
}

fn handle_taken(agent_id: &str) -> BridgeError {
    BridgeError::Conflict(format!("handle '{agent_id}' belongs to someone else"))
}

fn exists(conn: &Connection, select: &str, args: &[&str]) -> BridgeResult<bool> {
    conn.query_row(
        &format!("SELECT EXISTS({select})"),
        params_from_iter(args),
        |row| row.get(0),
    )
    .map_err(|err| map_sqlite_err("check token handle", &err))
}

fn insert_token(
    conn: &Connection,
    input: &CreateToken,
    member_id: Option<&str>,
) -> BridgeResult<CreatedToken> {
    let name = require_non_empty("name", &input.name)?.to_string();
    let agent_id = require_non_empty("agent_id", &input.agent_id)?.to_string();
    let model = normalize_token_model(input.model.as_deref())?;

    let (plaintext, token_prefix, token_hash) = generate_token();
    let id = Uuid::new_v4().to_string();
    let created_at = now_rfc3339();

    conn.execute(
        "INSERT INTO api_tokens (id, name, agent_id, role, token_prefix, token_hash, created_at, revoked_at, model, member_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, ?8, ?9)",
        params![
            id,
            name,
            agent_id,
            input.role.as_str(),
            token_prefix,
            token_hash,
            created_at,
            model,
            member_id,
        ],
    )
    .map_err(|err| map_sqlite_err("insert api token", &err))?;

    let record = TokenRecord {
        id,
        name,
        agent_id,
        role: input.role,
        token_prefix,
        created_at,
        revoked_at: None,
        model,
        member_id: member_id.map(ToString::to_string),
    };

    Ok(CreatedToken { record, plaintext })
}

/// Validates a plaintext bearer token against non-revoked tokens using SHA-256 lookup
/// and constant-time hash verification (prefix-agnostic for zero-downtime DB migration).
pub(crate) fn authenticate_token(
    conn: &Connection,
    plaintext: &str,
) -> BridgeResult<Option<TokenRecord>> {
    if plaintext.is_empty() {
        return Ok(None);
    }

    let candidate_hash = hash_token(plaintext);
    let mut stmt = conn
        .prepare(
            "SELECT id, name, agent_id, role, token_prefix, created_at, revoked_at, model, member_id,
                    token_hash
             FROM api_tokens
             WHERE revoked_at IS NULL AND token_hash = ?1
               AND (member_id IS NULL
                    OR member_id IN (SELECT id FROM members WHERE revoked_at IS NULL))",
        )
        .map_err(|err| map_sqlite_err("prepare authenticate_token", &err))?;

    let rows = stmt
        .query_map(params![candidate_hash], |row| {
            let record = row_to_token(row);
            let stored_hash: Result<String, _> = row.get(9);
            Ok((record, stored_hash))
        })
        .map_err(|err| map_sqlite_err("query authenticate_token", &err))?;

    let mut matched = None;
    for row in rows {
        let (record_res, hash_res) =
            row.map_err(|err| map_sqlite_err("read token auth row", &err))?;
        let record = record_res?;
        let stored_hash =
            hash_res.map_err(|err| map_sqlite_err("read api_tokens.token_hash", &err))?;
        if verify_token_hash(plaintext, &stored_hash) {
            matched = Some(record);
        }
    }

    Ok(matched)
}

/// Lists all issued token metadata records in chronological creation order.
pub(crate) fn list_tokens(conn: &Connection) -> BridgeResult<Vec<TokenRecord>> {
    let sql = format!("{TOKEN_SELECT} ORDER BY created_at ASC, rowid ASC");
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|err| map_sqlite_err("prepare list_tokens", &err))?;
    let rows = stmt
        .query_map([], |row| Ok(row_to_token(row)))
        .map_err(|err| map_sqlite_err("query list_tokens", &err))?;

    let mut tokens = Vec::new();
    for row in rows {
        let parsed = row.map_err(|err| map_sqlite_err("read token row", &err))?;
        tokens.push(parsed?);
    }
    Ok(tokens)
}

/// Revokes a token by ID, returning the updated [`TokenRecord`].
pub(crate) fn revoke_token(conn: &mut Connection, token_id: &str) -> BridgeResult<TokenRecord> {
    let id = require_non_empty("token_id", token_id)?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin revoke_token tx", &err))?;

    let sql = format!("{TOKEN_SELECT} WHERE id = ?1");
    let existing = tx
        .query_row(&sql, params![id], |row| Ok(row_to_token(row)))
        .optional()
        .map_err(|err| map_sqlite_err("query token by id", &err))?
        .transpose()?
        .ok_or_else(|| BridgeError::NotFound(format!("token '{id}'")))?;

    if existing.revoked_at.is_some() {
        tx.commit()
            .map_err(|err| map_sqlite_err("commit revoke_token tx", &err))?;
        return Ok(existing);
    }

    let revoked_at = now_rfc3339();
    tx.execute(
        "UPDATE api_tokens SET revoked_at = ?1 WHERE id = ?2",
        params![revoked_at, id],
    )
    .map_err(|err| map_sqlite_err("update token revoked_at", &err))?;

    tx.commit()
        .map_err(|err| map_sqlite_err("commit revoke_token tx", &err))?;

    Ok(TokenRecord {
        revoked_at: Some(revoked_at),
        ..existing
    })
}
