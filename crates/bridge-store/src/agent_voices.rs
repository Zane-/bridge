//! The voice kept for each agent.

use bridge_core::{
    AgentVoice, BridgeResult, StoredVoice, VoiceCatalog, VoiceSource, assign_voices, now_rfc3339,
    validate_voice_id,
};
use rusqlite::{Connection, TransactionBehavior, params};

use crate::helpers::{map_sqlite_err, require_non_empty};

fn stored(conn: &Connection) -> BridgeResult<Vec<StoredVoice>> {
    let mut stmt = conn
        .prepare("SELECT agent_id, voice_id, chosen FROM agent_voices ORDER BY agent_id")
        .map_err(|err| map_sqlite_err("prepare agent voices", &err))?;
    stmt.query_map([], |row| {
        Ok(StoredVoice {
            agent_id: row.get(0)?,
            voice_id: row.get(1)?,
            chosen: row.get(2)?,
        })
    })
    .and_then(Iterator::collect)
    .map_err(|err| map_sqlite_err("read agent voices", &err))
}

/// The voice of each of `agents`, keeping the ones the hub has just given out.
pub(crate) fn resolve(
    conn: &mut Connection,
    catalog: &VoiceCatalog,
    agents: &[String],
) -> BridgeResult<Vec<AgentVoice>> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin agent voices", &err))?;
    let voices = assign_voices(catalog, &stored(&tx)?, agents);
    for voice in &voices {
        let (VoiceSource::Assigned, Some(voice_id)) = (voice.source, voice.voice_id.as_deref())
        else {
            continue;
        };
        // The owner's choice stays, even while the worker does not offer it.
        tx.execute(
            "INSERT INTO agent_voices (agent_id, voice_id, chosen, updated_at) \
             VALUES (?1, ?2, 0, ?3) \
             ON CONFLICT (agent_id) DO UPDATE SET voice_id = ?2, updated_at = ?3 \
             WHERE chosen = 0 AND voice_id <> ?2",
            params![voice.agent_id, voice_id, now_rfc3339()],
        )
        .map_err(|err| map_sqlite_err("keep agent voice", &err))?;
    }
    tx.commit()
        .map_err(|err| map_sqlite_err("commit agent voices", &err))?;
    Ok(voices)
}

/// Keeps the owner's choice, or forgets it.
pub(crate) fn choose(
    conn: &mut Connection,
    agent_id: &str,
    voice_id: Option<&str>,
) -> BridgeResult<()> {
    let agent_id = require_non_empty("agent_id", agent_id)?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin voice choice", &err))?;
    if let Some(voice_id) = voice_id {
        validate_voice_id(voice_id)?;
        // Agents the hub gave this voice get another, so the choice stays distinct.
        tx.execute(
            "DELETE FROM agent_voices WHERE chosen = 0 AND voice_id = ?1",
            params![voice_id],
        )
        .map_err(|err| map_sqlite_err("free agent voice", &err))?;
        tx.execute(
            "INSERT INTO agent_voices (agent_id, voice_id, chosen, updated_at) \
             VALUES (?1, ?2, 1, ?3) \
             ON CONFLICT (agent_id) DO UPDATE SET voice_id = ?2, chosen = 1, updated_at = ?3",
            params![agent_id, voice_id, now_rfc3339()],
        )
        .map_err(|err| map_sqlite_err("choose agent voice", &err))?;
    } else {
        tx.execute(
            "DELETE FROM agent_voices WHERE agent_id = ?1",
            params![agent_id],
        )
        .map_err(|err| map_sqlite_err("forget agent voice", &err))?;
    }
    tx.commit()
        .map_err(|err| map_sqlite_err("commit voice choice", &err))
}
