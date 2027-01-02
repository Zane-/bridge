//! Code review persistence and cross-model review queue queries.

use bridge_core::{
    BridgeError, BridgeResult, ItemStatus, PrState, ReviewFinding, ReviewQueueFilter, ReviewRecord,
    ReviewVerdict, SubmitReview, WorkItem, known_model_family, now_rfc3339,
};
use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params, params_from_iter};
use uuid::Uuid;

use crate::findings::attach_updates;
use crate::helpers::{
    decode_json, encode_json, map_sqlite_err, parse_stored_enum, require_non_empty,
};
use crate::items::{ITEM_COLUMNS, fetch_item_by_id, row_to_item};

const REVIEW_SELECT: &str = "
    SELECT id, item_id, reviewer_id, reviewer_model, head_sha, verdict,
           summary, findings_json, github_comment_url, created_at, from_github_sync
    FROM reviews
";

fn row_to_review(row: &Row<'_>) -> BridgeResult<ReviewRecord> {
    let verdict_raw: String = row
        .get(5)
        .map_err(|err| map_sqlite_err("read reviews.verdict", &err))?;
    let findings_raw: String = row
        .get(7)
        .map_err(|err| map_sqlite_err("read reviews.findings_json", &err))?;
    let findings: Vec<ReviewFinding> = decode_json("reviews.findings", &findings_raw)?;

    Ok(ReviewRecord {
        id: row
            .get(0)
            .map_err(|err| map_sqlite_err("read reviews.id", &err))?,
        item_id: row
            .get(1)
            .map_err(|err| map_sqlite_err("read reviews.item_id", &err))?,
        reviewer_id: row
            .get(2)
            .map_err(|err| map_sqlite_err("read reviews.reviewer_id", &err))?,
        reviewer_model: row
            .get(3)
            .map_err(|err| map_sqlite_err("read reviews.reviewer_model", &err))?,
        head_sha: row
            .get(4)
            .map_err(|err| map_sqlite_err("read reviews.head_sha", &err))?,
        verdict: parse_stored_enum::<ReviewVerdict>("reviews.verdict", &verdict_raw)?,
        summary: row
            .get(6)
            .map_err(|err| map_sqlite_err("read reviews.summary", &err))?,
        findings,
        finding_updates: Vec::new(),
        github_comment_url: row
            .get(8)
            .map_err(|err| map_sqlite_err("read reviews.github_comment_url", &err))?,
        // Reviews stored before this column existed can't prove they were authored in Bridge.
        from_github_sync: row
            .get::<_, Option<bool>>(10)
            .map_err(|err| map_sqlite_err("read reviews.from_github_sync", &err))?
            .unwrap_or(true),
        created_at: row
            .get(9)
            .map_err(|err| map_sqlite_err("read reviews.created_at", &err))?,
    })
}

/// Records a review against a work item and transitions the item status atomically.
pub(crate) fn submit_review(
    conn: &mut Connection,
    input: SubmitReview,
) -> BridgeResult<(ReviewRecord, WorkItem)> {
    let item_id = require_non_empty("item_id", &input.item_id)?.to_string();
    let reviewer_id = require_non_empty("reviewer_id", &input.reviewer_id)?.to_string();
    let head_sha = require_non_empty("head_sha", &input.head_sha)?.to_string();
    let findings_json = encode_json("review.findings", &input.findings)?;

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin submit_review tx", &err))?;

    let mut item = fetch_item_by_id(&tx, &item_id)?
        .ok_or_else(|| BridgeError::NotFound(format!("work item '{item_id}'")))?;

    let id = Uuid::new_v4().to_string();
    let created_at = now_rfc3339();

    tx.execute(
        "INSERT INTO reviews (
            id, item_id, reviewer_id, reviewer_model, head_sha, verdict,
            summary, findings_json, github_comment_url, created_at, from_github_sync
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            id,
            item_id,
            reviewer_id,
            input.reviewer_model,
            head_sha,
            input.verdict.as_str(),
            input.summary,
            findings_json,
            input.github_comment_url,
            created_at,
            input.from_github_sync,
        ],
    )
    .map_err(|err| map_sqlite_err("insert review", &err))?;

    // A review that arrives late is still recorded, but must not reopen finished work or an
    // already-merged/closed PR kept open for remaining acceptance criteria.
    if !matches!(item.status, ItemStatus::Merged | ItemStatus::Closed)
        && !item.pr_state.is_some_and(PrState::is_terminal)
    {
        match input.verdict {
            ReviewVerdict::Approved => item.status = ItemStatus::Approved,
            ReviewVerdict::ChangesRequested => item.status = ItemStatus::ChangesRequested,
            ReviewVerdict::Commented => {}
        }
    }
    item.updated_at.clone_from(&created_at);

    tx.execute(
        "UPDATE work_items SET status = ?1, updated_at = ?2 WHERE id = ?3",
        params![item.status.as_str(), item.updated_at, item.id],
    )
    .map_err(|err| map_sqlite_err("update item status after review", &err))?;

    tx.commit()
        .map_err(|err| map_sqlite_err("commit submit_review tx", &err))?;

    let review = ReviewRecord {
        id,
        item_id,
        reviewer_id,
        reviewer_model: input.reviewer_model,
        head_sha,
        verdict: input.verdict,
        summary: input.summary,
        findings: input.findings,
        finding_updates: Vec::new(),
        github_comment_url: input.github_comment_url,
        from_github_sync: input.from_github_sync,
        created_at,
    };

    Ok((review, item))
}

/// Reads one review, without its [`ReviewRecord::finding_updates`].
pub(crate) fn fetch_review(
    conn: &Connection,
    review_id: &str,
) -> BridgeResult<Option<ReviewRecord>> {
    let sql = format!("{REVIEW_SELECT} WHERE id = ?1");
    conn.query_row(&sql, params![review_id], |row| Ok(row_to_review(row)))
        .optional()
        .map_err(|err| map_sqlite_err("fetch review", &err))?
        .transpose()
}

/// Lists all reviews for `item_id` in chronological order.
pub(crate) fn list_reviews(conn: &Connection, item_id: &str) -> BridgeResult<Vec<ReviewRecord>> {
    let sql = format!("{REVIEW_SELECT} WHERE item_id = ?1 ORDER BY created_at ASC, rowid ASC");
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|err| map_sqlite_err("prepare list_reviews", &err))?;
    let rows = stmt
        .query_map(params![item_id.trim()], |row| Ok(row_to_review(row)))
        .map_err(|err| map_sqlite_err("query list_reviews", &err))?;

    let mut reviews = Vec::new();
    for row in rows {
        let parsed = row.map_err(|err| map_sqlite_err("read review row", &err))?;
        reviews.push(parsed?);
    }
    attach_updates(conn, &mut reviews, Some(item_id.trim()))?;
    Ok(reviews)
}

/// Lists all reviews across every work item in chronological order in a single query.
pub(crate) fn list_all_reviews(conn: &Connection) -> BridgeResult<Vec<ReviewRecord>> {
    let sql = format!("{REVIEW_SELECT} ORDER BY created_at ASC, rowid ASC");
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|err| map_sqlite_err("prepare list_all_reviews", &err))?;
    let rows = stmt
        .query_map([], |row| Ok(row_to_review(row)))
        .map_err(|err| map_sqlite_err("query list_all_reviews", &err))?;

    let mut reviews = Vec::new();
    for row in rows {
        let parsed = row.map_err(|err| map_sqlite_err("read all reviews row", &err))?;
        reviews.push(parsed?);
    }
    attach_updates(conn, &mut reviews, None)?;
    Ok(reviews)
}

/// Returns work items awaiting review according to `filter`.
///
/// Eligible items are:
/// - any work item in `InReview` or `ChangesRequested`,
/// - open PRs (`kind = 'pr'`) in `InProgress` (including GitHub draft PRs), and
/// - open PRs, or other items tracking a PR, in `Approved` whose `head_sha` advanced past their
///   prior approval, or whose approval was not submitted in Bridge (synced from GitHub, or stored
///   before that was recorded).
///
/// Excludes items already approved in Bridge at their current `head_sha` and orders
/// `InReview`/`ChangesRequested` ahead of `InProgress` draft PRs.
pub(crate) fn review_queue(
    conn: &Connection,
    filter: &ReviewQueueFilter,
) -> BridgeResult<Vec<WorkItem>> {
    if filter.limit == Some(0) {
        return Ok(Vec::new());
    }

    let mut sql = format!(
        "SELECT {ITEM_COLUMNS}
         FROM work_items w
         WHERE COALESCE(w.pr_state, 'open') NOT IN ('merged', 'closed')
           AND (
               w.status IN ('in_review', 'changes_requested')
               OR (w.kind = 'pr' AND w.status = 'in_progress')
               OR (
                   (w.kind = 'pr' OR w.pr_number IS NOT NULL)
                   AND w.status = 'approved'
                   AND w.head_sha IS NOT NULL
                   AND EXISTS (
                       SELECT 1 FROM reviews r
                       WHERE r.item_id = w.id
                         AND r.verdict = 'approved'
                         AND (r.head_sha != w.head_sha OR r.from_github_sync IS NOT 0)
                   )
               )
           )
           AND NOT (
               w.head_sha IS NOT NULL AND EXISTS (
                   SELECT 1 FROM reviews r
                   WHERE r.item_id = w.id
                     AND r.verdict = 'approved'
                     AND r.from_github_sync = 0
                     AND r.head_sha = w.head_sha
               )
           )"
    );
    let mut values: Vec<Value> = Vec::new();

    if let Some(ref project_slug) = filter.project_slug {
        sql.push_str(" AND w.project_slug = ?");
        values.push(Value::Text(project_slug.clone()));
    }

    if let Some(reviewer_id) = filter
        .reviewer_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        sql.push_str(
            " AND LOWER(w.author_id) != LOWER(?)
              AND NOT (
                  w.head_sha IS NOT NULL AND EXISTS (
                      SELECT 1 FROM reviews r
                      WHERE r.item_id = w.id
                        AND LOWER(r.reviewer_id) = LOWER(?)
                        AND (r.verdict = 'changes_requested' OR r.from_github_sync = 0)
                        AND r.head_sha = w.head_sha
                  )
              )",
        );
        values.push(Value::Text(reviewer_id.to_string()));
        values.push(Value::Text(reviewer_id.to_string()));
    }

    sql.push_str(
        " ORDER BY CASE WHEN w.status = 'in_progress' THEN 1 ELSE 0 END ASC,
                   w.priority ASC, w.created_at ASC, w.rowid ASC",
    );

    let mut stmt = conn
        .prepare(&sql)
        .map_err(|err| map_sqlite_err("prepare review_queue", &err))?;
    let rows = stmt
        .query_map(params_from_iter(values), |row| Ok(row_to_item(row)))
        .map_err(|err| map_sqlite_err("query review_queue", &err))?;

    let cross_model = if filter.prefer_cross_model {
        filter
            .reviewer_model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    } else {
        None
    };

    let mut items = Vec::new();
    for row in rows {
        let item = row.map_err(|err| map_sqlite_err("read review_queue row", &err))??;
        if let Some(rev_model) = cross_model
            && item
                .author_model
                .as_deref()
                .is_some_and(|author_model| models_match(author_model, rev_model))
        {
            continue;
        }
        items.push(item);
        if let Some(limit) = filter.limit
            && items.len() >= limit
        {
            break;
        }
    }

    Ok(items)
}

/// Whether author and reviewer models belong to the same family, using the same vendor
/// classification as the auto-merge cross-model gate (`bridge_core::model_family`).
///
/// When neither model is a known vendor, falls back to a case-insensitive bidirectional
/// substring check so e.g. `llama` and `llama-4` still count as the same family.
fn models_match(author_model: &str, reviewer_model: &str) -> bool {
    let author = author_model.trim().to_ascii_lowercase();
    let reviewer = reviewer_model.trim().to_ascii_lowercase();
    if author.is_empty() || reviewer.is_empty() {
        return false;
    }
    match (known_model_family(&author), known_model_family(&reviewer)) {
        (Some(a), Some(r)) => a == r,
        (None, None) => author.contains(&reviewer) || reviewer.contains(&author),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::models_match;

    #[test]
    fn models_match_uses_vendor_families() {
        // Same vendor, different model names: same family (previously missed by substring).
        assert!(models_match("claude-opus-5-5", "claude-sonnet-5-5"));
        assert!(models_match("claude", "claude-opus-5-5"));
        assert!(models_match("antigravity", "gemini-neon-high"));
        // Cross-vendor.
        assert!(!models_match("claude-opus-5-5", "gemini-neon-high"));
        assert!(!models_match("gpt-5", "claude-opus-5-5"));
        // Unknown vendors fall back to substring matching.
        assert!(models_match("llama", "Llama-4"));
        assert!(!models_match("llama-4", "mistral-large"));
        assert!(!models_match("llama-4", "claude-opus-5-5"));
        assert!(!models_match("", "claude-opus-5-5"));
    }
}
