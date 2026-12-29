//! Progress of review findings: open, fixed or dismissed.

use std::collections::HashMap;

use bridge_core::{
    BridgeError, BridgeResult, FindingState, FindingUpdate, MAX_FINDING_NOTE_CHARS, ReviewRecord,
    UpdateFinding, WorkItem, now_rfc3339,
};
use rusqlite::{Connection, TransactionBehavior, params, params_from_iter};

use crate::helpers::{map_sqlite_err, parse_stored_enum, require_non_empty};
use crate::items::fetch_item_by_id;
use crate::reviews::fetch_review;

/// Fills in [`ReviewRecord::finding_updates`]. `item_id` limits the read when every review
/// belongs to that item.
pub(crate) fn attach_updates(
    conn: &Connection,
    reviews: &mut [ReviewRecord],
    item_id: Option<&str>,
) -> BridgeResult<()> {
    // The item filter is left out rather than made optional in SQL, which would skip the index.
    let filter = if item_id.is_some() {
        "WHERE r.item_id = ?1"
    } else {
        ""
    };
    let sql = format!(
        "SELECT u.review_id, u.finding_index, u.state, u.note, u.updated_by, u.updated_at
         FROM review_finding_updates u
         JOIN reviews r ON r.id = u.review_id
         {filter}
         ORDER BY u.review_id, u.finding_index"
    );
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|err| map_sqlite_err("prepare finding updates", &err))?;
    let rows = stmt
        .query_map(params_from_iter(item_id), |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, u32>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
            ))
        })
        .map_err(|err| map_sqlite_err("query finding updates", &err))?;

    let mut by_review: HashMap<String, Vec<FindingUpdate>> = HashMap::new();
    for row in rows {
        let (review_id, index, state, note, updated_by, updated_at) =
            row.map_err(|err| map_sqlite_err("read finding update", &err))?;
        by_review.entry(review_id).or_default().push(FindingUpdate {
            index: index as usize,
            state: parse_stored_enum::<FindingState>("review_finding_updates.state", &state)?,
            note,
            updated_by,
            updated_at,
        });
    }
    for review in reviews {
        review.finding_updates = by_review.remove(&review.id).unwrap_or_default();
    }
    Ok(())
}

/// Sets the state of one finding. Returns the review, and the item when anything changed.
///
/// Neither the review's verdict nor the item's status moves: only a new review can do that.
pub(crate) fn update_finding(
    conn: &mut Connection,
    input: &UpdateFinding,
) -> BridgeResult<(ReviewRecord, Option<WorkItem>)> {
    let item_id = require_non_empty("item_id", &input.item_id)?;
    let review_id = require_non_empty("review_id", &input.review_id)?;
    let updated_by = require_non_empty("updated_by", &input.updated_by)?;
    let note = input
        .note
        .as_deref()
        .map(str::trim)
        .filter(|note| !note.is_empty());
    if input.state == FindingState::Dismissed && note.is_none() {
        return Err(BridgeError::InvalidInput(
            "dismissing a finding needs a note saying why".to_string(),
        ));
    }
    if note.is_some_and(|note| note.chars().count() > MAX_FINDING_NOTE_CHARS) {
        return Err(BridgeError::InvalidInput(format!(
            "note is longer than {MAX_FINDING_NOTE_CHARS} characters"
        )));
    }

    let stored_index = u32::try_from(input.index)
        .map_err(|_| BridgeError::InvalidInput("finding index is too large".to_string()))?;

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin update_finding tx", &err))?;
    let mut review = fetch_review(&tx, review_id)?
        .filter(|review| review.item_id == item_id)
        .ok_or_else(|| {
            BridgeError::NotFound(format!("review '{review_id}' on item '{item_id}'"))
        })?;
    if input.index >= review.findings.len() {
        return Err(BridgeError::NotFound(format!(
            "finding {} of review '{review_id}', which has {}",
            input.index,
            review.findings.len()
        )));
    }
    attach_updates(&tx, std::slice::from_mut(&mut review), Some(item_id))?;

    // Repeating a state without a new note keeps the record of who set it first.
    let current = review
        .finding_updates
        .iter()
        .find(|update| update.index == input.index);
    let unchanged = review.finding_state(input.index) == input.state
        && (note.is_none() || note == current.and_then(|update| update.note.as_deref()));
    if unchanged {
        return Ok((review, None));
    }

    tx.execute(
        "INSERT INTO review_finding_updates (
            review_id, finding_index, state, note, updated_by, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT (review_id, finding_index) DO UPDATE SET
            state = excluded.state,
            note = excluded.note,
            updated_by = excluded.updated_by,
            updated_at = excluded.updated_at",
        params![
            review_id,
            stored_index,
            input.state.as_str(),
            note,
            updated_by,
            now_rfc3339(),
        ],
    )
    .map_err(|err| map_sqlite_err("write finding update", &err))?;
    attach_updates(&tx, std::slice::from_mut(&mut review), Some(item_id))?;
    let item = fetch_item_by_id(&tx, item_id)?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit update_finding tx", &err))?;
    Ok((review, item))
}
