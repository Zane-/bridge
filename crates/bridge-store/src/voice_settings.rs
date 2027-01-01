//! The hub owner's settings for voice calls.

use std::collections::BTreeMap;

use bridge_core::{
    BridgeResult, CallActions, ModelSelection, VoiceSettings, VoiceSettingsPatch, now_rfc3339,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use crate::helpers::map_sqlite_err;

pub(crate) fn get(conn: &Connection) -> BridgeResult<VoiceSettings> {
    let row = conn
        .query_row(
            "SELECT agent_actions, instructions FROM voice_settings WHERE id = 1",
            [],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()
        .map_err(|err| map_sqlite_err("read voice settings", &err))?;
    let (agent_actions, instructions) = row.map_or_else(
        || (CallActions::default(), String::new()),
        |(actions, instructions)| (CallActions::from_stored(&actions), instructions),
    );
    let mut stmt = conn
        .prepare("SELECT agent_id, model, effort FROM call_models ORDER BY agent_id")
        .map_err(|err| map_sqlite_err("prepare call models", &err))?;
    let models: BTreeMap<String, ModelSelection> = stmt
        .query_map([], |row| {
            Ok((
                row.get(0)?,
                ModelSelection {
                    model: row.get(1)?,
                    effort: row.get(2)?,
                },
            ))
        })
        .and_then(Iterator::collect)
        .map_err(|err| map_sqlite_err("read call models", &err))?;
    Ok(VoiceSettings {
        agent_actions,
        instructions,
        models,
    })
}

pub(crate) fn update(
    conn: &mut Connection,
    patch: &VoiceSettingsPatch,
) -> BridgeResult<VoiceSettings> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin voice settings", &err))?;
    let now = now_rfc3339();
    tx.execute(
        "INSERT INTO voice_settings (id, agent_actions, instructions, updated_at) \
         VALUES (1, COALESCE(?1, 'per_call'), COALESCE(?2, ''), ?3) \
         ON CONFLICT (id) DO UPDATE SET agent_actions = COALESCE(?1, agent_actions), \
         instructions = COALESCE(?2, instructions), updated_at = ?3",
        params![
            patch.agent_actions.map(CallActions::as_str),
            patch.instructions,
            now
        ],
    )
    .map_err(|err| map_sqlite_err("set voice settings", &err))?;
    for (agent_id, selection) in &patch.models {
        match selection {
            Some(selection) => tx.execute(
                "INSERT INTO call_models (agent_id, model, effort, updated_at) \
                 VALUES (?1, ?2, ?3, ?4) \
                 ON CONFLICT (agent_id) DO UPDATE SET model = ?2, effort = ?3, updated_at = ?4",
                params![agent_id, selection.model, selection.effort, now],
            ),
            None => tx.execute(
                "DELETE FROM call_models WHERE agent_id = ?1",
                params![agent_id],
            ),
        }
        .map_err(|err| map_sqlite_err("set call model", &err))?;
    }
    let settings = get(&tx)?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit voice settings", &err))?;
    Ok(settings)
}
