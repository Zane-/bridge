//! API bearer token persistence, constant-time authentication, and revocation.

use bridge_core::{
    AgentRole, BridgeError, BridgeResult, CreateToken, CreatedToken, DEV_NO_AUTH_AGENT_ID,
    GITHUB_AUTHOR_ID, MAX_MEMBER_HANDLES, MAX_MEMBER_TOKENS, SYSTEM_AUTHOR_ID, TokenRecord,
    generate_token, hash_token, normalize_token_model, now_rfc3339,
    resolve_mentions_against_agents, verify_token_hash,
};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params, params_from_iter};
use uuid::Uuid;

use crate::helpers::{map_sqlite_err, parse_stored_enum, require_non_empty};

const TOKEN_SELECT: &str = "
    SELECT id, name, agent_id, role, token_prefix, created_at, revoked_at, model, member_id
    FROM api_tokens
";

/// Handles that address the hub, everyone, or a built-in identity, so no member may hold them.
const RESERVED_HANDLES: [&str; 4] = [
    SYSTEM_AUTHOR_ID,
    GITHUB_AUTHOR_ID,
    DEV_NO_AUTH_AGENT_ID,
    "all",
];

/// Every column that records who did something, or whom something belongs to, by handle.
///
/// A handle found in any of them is taken: its next holder would inherit that history.
const HANDLE_COLUMNS: [(&str, &str); 75] = [
    ("agent_voices", "agent_id"),
    ("agents", "agent_id"),
    ("api_tokens", "agent_id"),
    ("approvals", "decided_by"),
    ("approvals", "requester_id"),
    ("approvals", "used_by"),
    ("attachments", "uploader_id"),
    ("autopilot_rules", "created_by"),
    ("call_agent_sessions", "agent_id"),
    ("call_hands", "agent_id"),
    ("call_lines", "agent_id"),
    ("call_participants", "agent_id"),
    ("call_proposals", "decided_by"),
    ("call_proposals", "feedback_by"),
    ("call_proposals", "proposed_by"),
    ("call_speeches", "agent_id"),
    ("call_summaries", "claimed_by"),
    ("call_models", "agent_id"),
    ("calls", "ended_by"),
    ("calls", "started_by"),
    ("daily_reports", "generated_by"),
    ("delegated_reviews", "reviewer_id"),
    ("autopilot_rules", "target_agent"),
    ("dispatch_agent_settings", "agent_id"),
    ("dispatch_agent_settings", "updated_by"),
    ("dispatch_control", "updated_by"),
    ("dispatch_project_settings", "lead_agent"),
    ("dispatch_project_settings", "updated_by"),
    ("dispatch_runs", "agent_id"),
    ("dispatch_runs", "cancel_requested_by"),
    ("dispatch_runs", "trigger_author_id"),
    ("external_skill_registries", "created_by"),
    ("flow_drafts", "created_by"),
    ("flow_fix_proposals", "created_by"),
    ("flow_fixtures", "created_by"),
    ("flow_runs", "started_by"),
    ("flows", "created_by"),
    ("forum_threads", "author_id"),
    ("goal_evidence", "recorded_by"),
    ("goal_experiments", "proposed_by"),
    ("goal_links", "created_by"),
    ("goal_meeting_configs", "scribe_agent_id"),
    ("goal_meetings", "scribe_agent_id"),
    ("goal_step_submissions", "submitted_by"),
    ("goals", "created_by"),
    ("memory_recall_log", "agent_id"),
    ("message_reads", "reader_id"),
    ("messages", "author_id"),
    ("messages_not_started", "agent_id"),
    ("milestones", "created_by"),
    ("notification_prefs", "agent_id"),
    ("project_channels", "created_by"),
    ("project_invites", "created_by"),
    ("project_memories", "author_id"),
    ("project_skill_overrides", "updated_by"),
    ("project_skills", "created_by"),
    ("push_devices", "agent_id"),
    ("release_reads", "agent_id"),
    ("repo_memory_overrides", "updated_by"),
    ("resource_locks", "holder_id"),
    ("review_finding_updates", "updated_by"),
    ("reviews", "reviewer_id"),
    ("runner_cursors", "agent_id"),
    ("session_routes", "agent_id"),
    ("thread_follows", "agent_id"),
    ("verification_runs", "requested_by"),
    ("work_items", "assignee_id"),
    ("work_items", "author_id"),
    ("work_queue_agents", "agent_id"),
    ("work_queue_agents", "opted_in_by"),
    ("work_queue_handouts", "agent_id"),
    ("work_queue_project_agents", "agent_id"),
    ("work_queue_project_agents", "opted_in_by"),
    ("work_queue_project_shifts", "started_by"),
    ("work_queue_shift", "started_by"),
];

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
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin create_member_token tx", &err))?;
    let created = write_member_token(&tx, member_id, input)?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit create_member_token tx", &err))?;
    Ok(created)
}

/// The body of [`create_member_token`], for callers that already hold a transaction.
pub(crate) fn write_member_token(
    conn: &Connection,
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
    // The same shape `extract_mentions` accepts, so every member handle can be mentioned.
    if !agent_id.starts_with(|c: char| c.is_ascii_alphanumeric())
        || !agent_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(BridgeError::InvalidInput(
            "a member handle must start with an ASCII letter or digit and may only use ASCII \
             letters, digits, '-' and '_'"
                .to_string(),
        ));
    }
    if RESERVED_HANDLES
        .iter()
        .any(|reserved| agent_id.eq_ignore_ascii_case(reserved))
    {
        return Err(handle_taken(agent_id));
    }

    crate::members::require_active_member(conn, member_id)?;

    // Counted in the caller's transaction, so concurrent requests cannot each pass the check.
    let active: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM api_tokens WHERE member_id = ?1 AND revoked_at IS NULL",
            params![member_id],
            |row| row.get(0),
        )
        .map_err(|err| map_sqlite_err("count member tokens", &err))?;
    if usize::try_from(active).map_or(true, |count| count >= MAX_MEMBER_TOKENS) {
        return Err(BridgeError::Conflict(format!(
            "a member can have at most {MAX_MEMBER_TOKENS} active tokens; revoke one first"
        )));
    }

    let already_theirs = exists(
        conn,
        "SELECT 1 FROM api_tokens WHERE LOWER(agent_id) = LOWER(?1) AND member_id = ?2",
        &[agent_id, member_id],
    )?;
    if !already_theirs {
        // Revoking a token does not free its handle, so without a limit one member could mint and
        // revoke their way through every name on the hub.
        let claimed: i64 = conn
            .query_row(
                "SELECT COUNT(DISTINCT LOWER(agent_id)) FROM api_tokens WHERE member_id = ?1",
                params![member_id],
                |row| row.get(0),
            )
            .map_err(|err| map_sqlite_err("count member handles", &err))?;
        if usize::try_from(claimed).map_or(true, |count| count >= MAX_MEMBER_HANDLES) {
            return Err(BridgeError::Conflict(format!(
                "a member can claim at most {MAX_MEMBER_HANDLES} handles; reuse one of yours"
            )));
        }
        if handle_in_use(conn, agent_id)? {
            return Err(handle_taken(agent_id));
        }
    }

    insert_token(conn, input, Some(member_id))
}

/// Returns `true` if the handle is recorded anywhere, or if mentioning it reaches an existing agent
/// through that agent's display name.
fn handle_in_use(conn: &Connection, handle: &str) -> BridgeResult<bool> {
    let recorded = HANDLE_COLUMNS
        .map(|(table, column)| format!("SELECT 1 FROM {table} WHERE LOWER({column}) = LOWER(?1)"))
        .join(" UNION ALL ");
    if exists(conn, &recorded, &[handle])? {
        return Ok(true);
    }
    let handle = handle.to_ascii_lowercase();
    let agents = crate::projects::list_agents(conn)?;
    Ok(resolve_mentions_against_agents(std::slice::from_ref(&handle), &agents) != [handle])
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

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use super::*;

    fn is_handle_column(name: &str) -> bool {
        name.ends_with("_by")
            || matches!(
                name,
                "agent_id"
                    | "assignee_id"
                    | "author_id"
                    | "holder_id"
                    | "lead_agent"
                    | "reader_id"
                    | "requester_id"
                    | "reviewer_id"
                    | "scribe_agent_id"
                    | "target_agent"
                    | "trigger_author_id"
                    | "uploader_id"
            )
    }

    /// Reads `(table, column, required)` for every ordinary table in the live schema.
    fn schema_columns(conn: &Connection) -> Vec<(String, String, bool)> {
        conn.prepare(
            "SELECT m.name, c.name, c.\"notnull\" OR c.pk
             FROM sqlite_master m JOIN pragma_table_info(m.name) c
             WHERE m.type = 'table' AND INSTR(m.name, '_fts') = 0",
        )
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
    }

    /// Reads the schema rather than `HANDLE_COLUMNS`, so a new table that records a handle fails
    /// here until it is listed.
    #[test]
    fn a_handle_recorded_in_any_table_is_taken() {
        let mut conn = Connection::open_in_memory().unwrap();
        crate::schema::init_schema(&conn).unwrap();
        conn.execute_batch("PRAGMA foreign_keys = OFF;").unwrap();
        let member = crate::members::create_member(&conn, "Sam").unwrap();

        let columns = schema_columns(&conn);
        let mut checked = 0;
        for (table, column, _) in columns.iter().filter(|(_, c, _)| is_handle_column(c)) {
            let handle = format!("handle-{checked}");
            let others: Vec<&str> = columns
                .iter()
                .filter(|(t, c, required)| t == table && c != column && *required)
                .map(|(_, c, _)| c.as_str())
                .collect();
            let names = [&[column.as_str()], others.as_slice()].concat().join(", ");
            let values = ", '1'".repeat(others.len());
            conn.execute(
                &format!("INSERT OR REPLACE INTO {table} ({names}) VALUES (?1{values})"),
                params![handle],
            )
            .unwrap();

            let input = CreateToken {
                name: "Sam".to_string(),
                agent_id: handle.to_uppercase(),
                role: AgentRole::Agent,
                model: None,
            };
            let result = create_member_token(&mut conn, &member.id, &input);
            assert!(
                matches!(result, Err(BridgeError::Conflict(_))),
                "{table}.{column}: {result:?}"
            );
            checked += 1;
        }
        assert_eq!(checked, HANDLE_COLUMNS.len());
    }
}
