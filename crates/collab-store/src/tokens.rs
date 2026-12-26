//! API bearer token persistence, constant-time authentication, and revocation.

use collab_core::{
    AgentRole, CollabError, CollabResult, CreateToken, CreatedToken, TOKEN_PREFIX, TokenRecord,
    generate_token, now_rfc3339, verify_token_hash,
};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use uuid::Uuid;

use crate::helpers::{map_sqlite_err, parse_stored_enum, require_non_empty};

/// Prefix length matching `collab_core::generate_token` (`"clb_"` + 8 hex chars).
const TOKEN_DISPLAY_PREFIX_LEN: usize = TOKEN_PREFIX.len() + 8;

const TOKEN_SELECT: &str = "
    SELECT id, name, agent_id, role, token_prefix, created_at, revoked_at
    FROM api_tokens
";

fn row_to_token(row: &Row<'_>) -> CollabResult<TokenRecord> {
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
    })
}

/// Mints a new bearer token, storing only its SHA-256 hash and non-secret display prefix.
pub(crate) fn create_token(
    conn: &mut Connection,
    input: &CreateToken,
) -> CollabResult<CreatedToken> {
    let name = require_non_empty("name", &input.name)?.to_string();
    let agent_id = require_non_empty("agent_id", &input.agent_id)?.to_string();

    let (plaintext, token_prefix, token_hash) = generate_token();
    let id = Uuid::new_v4().to_string();
    let created_at = now_rfc3339();

    conn.execute(
        "INSERT INTO api_tokens (id, name, agent_id, role, token_prefix, token_hash, created_at, revoked_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL)",
        params![
            id,
            name,
            agent_id,
            input.role.as_str(),
            token_prefix,
            token_hash,
            created_at,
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
    };

    Ok(CreatedToken { record, plaintext })
}

/// Validates a plaintext bearer token against non-revoked tokens using constant-time hash comparison.
pub(crate) fn authenticate_token(
    conn: &Connection,
    plaintext: &str,
) -> CollabResult<Option<TokenRecord>> {
    let Some(prefix) = plaintext.get(..TOKEN_DISPLAY_PREFIX_LEN) else {
        return Ok(None);
    };
    if !prefix.starts_with(TOKEN_PREFIX) {
        return Ok(None);
    }

    let mut stmt = conn
        .prepare(
            "SELECT id, name, agent_id, role, token_prefix, created_at, revoked_at, token_hash
             FROM api_tokens
             WHERE revoked_at IS NULL AND token_prefix = ?1",
        )
        .map_err(|err| map_sqlite_err("prepare authenticate_token", &err))?;

    let rows = stmt
        .query_map(params![prefix], |row| {
            let record = row_to_token(row);
            let stored_hash: Result<String, _> = row.get(7);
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
pub(crate) fn list_tokens(conn: &Connection) -> CollabResult<Vec<TokenRecord>> {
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
pub(crate) fn revoke_token(conn: &mut Connection, token_id: &str) -> CollabResult<TokenRecord> {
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
        .ok_or_else(|| CollabError::NotFound(format!("token '{id}'")))?;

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
