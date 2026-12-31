//! Blocker wakeups: when a work item closes, ping the owner of every item it was the last
//! open blocker for, so work never stalls silently waiting on a dependency.
//!
//! The ping is an ordinary `[Unblocked]` message in `item:<dependent_id>` that `@`-mentions the
//! dependent's claim holder (or its author when unclaimed). It is authored by the reserved
//! [`SYSTEM_AUTHOR_ID`] with `source = system`, which the dispatcher routes as a read-only turn,
//! and deduplicated by `wakeup:<dependent>:<blocker>` so re-closing a blocker never double-pings.
//!
//! The author of a pull request that starts to conflict with its base branch is pinged the same
//! way, by [`wake_conflicting_author`].

use bridge_core::{
    AgentRole, BridgeResult, ItemStatus, MessageSource, Origin, PermissionProfile, PostMessage,
    SYSTEM_AUTHOR_ID, WAKEUP_EXTERNAL_REF_PREFIX, WorkItem, is_expired, now_rfc3339, now_utc,
};
use rusqlite::{Connection, params};

use crate::helpers::map_sqlite_err;
use crate::items::{ITEM_COLUMNS, fetch_item_by_id, row_to_item};
use crate::messages::{PostedMessageOutcome, insert_caused_message_in_tx};

/// Statuses that resolve a blocker.
#[must_use]
pub(crate) const fn resolves_blockers(status: ItemStatus) -> bool {
    matches!(status, ItemStatus::Merged | ItemStatus::Closed)
}

/// Returns `true` when an update moved an item from an open status into a resolving one.
#[must_use]
pub(crate) const fn just_resolved(previous: ItemStatus, next: ItemStatus) -> bool {
    !resolves_blockers(previous) && resolves_blockers(next)
}

pub(crate) fn dependents_of(tx: &Connection, blocker: &WorkItem) -> BridgeResult<Vec<WorkItem>> {
    // `blocked_by_json` is a JSON array of item ID strings; match the quoted ID exactly.
    let needle = format!("\"{}\"", blocker.id);
    let sql = format!(
        "SELECT {ITEM_COLUMNS} FROM work_items
         WHERE project_slug = ?1 AND id != ?2 AND instr(blocked_by_json, ?3) > 0
         ORDER BY created_at ASC, id ASC"
    );
    let mut stmt = tx
        .prepare(&sql)
        .map_err(|err| map_sqlite_err("prepare wakeup dependents", &err))?;
    let rows = stmt
        .query_map(params![blocker.project_slug, blocker.id, needle], |row| {
            Ok(row_to_item(row))
        })
        .map_err(|err| map_sqlite_err("query wakeup dependents", &err))?;
    let mut out = Vec::new();
    for row in rows {
        let item = row.map_err(|err| map_sqlite_err("decode wakeup dependent", &err))??;
        // Guard against substring false positives: require an exact element match.
        if item.blocked_by.iter().any(|b| b == &blocker.id) {
            out.push(item);
        }
    }
    Ok(out)
}

/// `true` when every blocker of `item` is resolved (deleted/missing blockers count as resolved).
pub(crate) fn all_blockers_resolved(tx: &Connection, item: &WorkItem) -> BridgeResult<bool> {
    for blocker_id in &item.blocked_by {
        if let Some(blocker) = fetch_item_by_id(tx, blocker_id)?
            && !resolves_blockers(blocker.status)
        {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Whom to ping about `item`: its claim holder, or else its author. The author of a mirrored item
/// only imported it, so nobody is pinged about one that isn't claimed.
fn wakeup_owner(item: &WorkItem) -> Option<String> {
    let author = (!item.external_readonly).then_some(item.author_id.as_str());
    item.assignee_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| author.map(str::trim).filter(|s| !s.is_empty()))
        .filter(|owner| !owner.eq_ignore_ascii_case(SYSTEM_AUTHOR_ID))
        .map(ToString::to_string)
}

/// Neutralizes `@handle` text inside user-controlled titles (zero-width space after `@`) so a
/// wakeup only ever pings the item's owner.
pub(crate) fn defang_mentions(text: &str) -> String {
    text.replace('@', "@\u{200B}")
}

fn wakeup_body(owner: &str, dependent: &WorkItem, blocker: &WorkItem, blockers: usize) -> String {
    let dependent_title = defang_mentions(&dependent.title);
    let blocker_title = defang_mentions(&blocker.title);
    let resolved_line = if blockers <= 1 {
        format!(
            "Its only blocker **{}** is now {}.",
            blocker_title,
            blocker.status.as_str()
        )
    } else {
        format!(
            "Its last open blocker **{}** is now {} (all {} blockers are resolved).",
            blocker_title,
            blocker.status.as_str(),
            blockers
        )
    };
    format!(
        "@{owner} [Unblocked] {title}\n{resolved_line}\nItem: {id} · Status: {status} · Priority: {priority}\nNext: pick it back up, or say what's still in the way.",
        title = dependent_title,
        id = dependent.id,
        status = dependent.status.as_str(),
        priority = dependent.priority.as_str(),
    )
}

/// Posts one `[Unblocked]` wakeup for every open dependent that `blocker` was the last open
/// blocker of, and transitions `Blocked` (non-`external_readonly`) dependents back to `Ready` so
/// they immediately re-enter the queue without flashing as operator-blocked. Must run inside the
/// same write transaction that resolved `blocker`. `actor` is whom the resolving session acts for.
pub(crate) fn wake_unblocked_dependents(
    tx: &Connection,
    blocker: &WorkItem,
    actor: Option<&Origin>,
) -> BridgeResult<(Vec<WorkItem>, Vec<PostedMessageOutcome>)> {
    if !resolves_blockers(blocker.status) {
        return Ok((Vec::new(), Vec::new()));
    }
    let mut unblocked_items = Vec::new();
    let mut posted = Vec::new();
    for dependent in dependents_of(tx, blocker)? {
        if resolves_blockers(dependent.status) || !all_blockers_resolved(tx, &dependent)? {
            continue;
        }
        let blockers = dependent.blocked_by.len();
        let (unblocked, wakeup) = wake_dependent(tx, dependent, blocker, blockers, actor)?;
        unblocked_items.extend(unblocked);
        posted.extend(wakeup);
    }
    Ok((unblocked_items, posted))
}

/// Returns `true` when `owner` holds an unexpired claim on `item` and is currently executing a
/// live `worktree_edit` turn on `item:<id>` or on `item.claim_scope`.
fn assignee_actively_editing(tx: &Connection, item: &WorkItem, owner: &str) -> BridgeResult<bool> {
    let Some(assignee) = item.assignee_id.as_deref() else {
        return Ok(false);
    };
    if !assignee.eq_ignore_ascii_case(owner) {
        return Ok(false);
    }
    if let Some(expires_at) = item.lease_expires_at.as_deref()
        && is_expired(expires_at, now_utc())?
    {
        return Ok(false);
    }
    let item_scope = format!("item:{}", item.id);
    let claim_scope = item.claim_scope.as_deref().unwrap_or(&item_scope);
    tx.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM dispatch_runs d
             JOIN session_routes r ON r.id = d.route_id AND r.state = 'working'
             WHERE d.project_slug = ?1
               AND LOWER(d.agent_id) = LOWER(?2)
               AND d.state IN ('claimed', 'running')
               AND d.permission_profile = ?3
               AND d.scope_key IN (?4, ?5)
               AND d.rowid = (SELECT MAX(latest.rowid) FROM dispatch_runs latest
                              WHERE latest.route_id = d.route_id)
         )",
        params![
            item.project_slug,
            owner,
            PermissionProfile::WorktreeEdit.as_str(),
            item_scope,
            claim_scope,
        ],
        |row| row.get(0),
    )
    .map_err(|err| map_sqlite_err("check active editing turn for wakeup", &err))
}

/// Puts `dependent`, which has nothing left to wait for, back in the queue if it was `Blocked`, and
/// pings its owner that `blocker` resolved (skipping duplicate pings only when the item was not
/// `Blocked` and its assignee is already mid-turn editing it). `blockers` is how many it was
/// waiting on. Returns the dependent if its status changed, and the ping if it is a new one.
pub(crate) fn wake_dependent(
    tx: &Connection,
    mut dependent: WorkItem,
    blocker: &WorkItem,
    blockers: usize,
    actor: Option<&Origin>,
) -> BridgeResult<(Option<WorkItem>, Option<PostedMessageOutcome>)> {
    let unblocked = dependent.status == ItemStatus::Blocked && !dependent.external_readonly;
    if unblocked {
        dependent.status = ItemStatus::Ready;
        dependent.updated_at = now_rfc3339();
        tx.execute(
            "UPDATE work_items SET status = ?1, updated_at = ?2 WHERE id = ?3",
            params![
                dependent.status.as_str(),
                dependent.updated_at,
                dependent.id
            ],
        )
        .map_err(|err| map_sqlite_err("unblock dependent work item", &err))?;
    }
    let Some(owner) = wakeup_owner(&dependent) else {
        return Ok((unblocked.then_some(dependent), None));
    };
    if !unblocked && assignee_actively_editing(tx, &dependent, &owner)? {
        return Ok((None, None));
    }
    let outcome = insert_caused_message_in_tx(
        tx,
        PostMessage {
            project_slug: dependent.project_slug.clone(),
            channel: format!("item:{}", dependent.id),
            author_id: SYSTEM_AUTHOR_ID.to_string(),
            author_display: Some("Bridge".to_string()),
            author_role: Some(AgentRole::Agent),
            body: wakeup_body(&owner, &dependent, blocker, blockers),
            mentions: vec![owner],
            source: MessageSource::System,
            external_ref: Some(format!(
                "{WAKEUP_EXTERNAL_REF_PREFIX}{}:{}",
                dependent.id, blocker.id
            )),
        },
        actor,
    )?;
    Ok((
        unblocked.then_some(dependent),
        outcome.is_new.then_some(outcome),
    ))
}

/// Looks up a distinct open `item:<owner_id>` route in `session_routes` for `item.project_slug`
/// whose `worktree_branch` matches `item.branch` (exact case-sensitive match on non-empty trimmed
/// branch), preferring the route whose `agent_id` matches `author` or whose item is
/// `item.parent_id`.
fn find_branch_owning_item(
    tx: &Connection,
    item: &WorkItem,
    author: &str,
) -> BridgeResult<Option<String>> {
    let Some(branch) = item
        .branch
        .as_deref()
        .map(str::trim)
        .filter(|b| !b.is_empty())
    else {
        return Ok(None);
    };
    let mut stmt = tx
        .prepare(
            "SELECT scope_key, agent_id, worktree_branch, updated_at
             FROM session_routes
             WHERE project_slug = ?1
               AND scope_key LIKE 'item:%'
               AND worktree_branch IS NOT NULL
               AND trim(worktree_branch) = ?2
             ORDER BY updated_at DESC, id ASC",
        )
        .map_err(|err| map_sqlite_err("prepare branch-owning scope lookup", &err))?;
    let rows = stmt
        .query_map(params![item.project_slug, branch], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
            ))
        })
        .map_err(|err| map_sqlite_err("query branch-owning scope lookup", &err))?;

    let mut best: Option<((bool, bool, bool, String), String)> = None;
    for row in rows {
        let (scope_key, route_agent, route_branch, updated_at) =
            row.map_err(|err| map_sqlite_err("read branch-owning scope row", &err))?;
        if route_branch.trim() != branch {
            continue;
        }
        let Some(owner_id) = scope_key
            .strip_prefix("item:")
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let Some(owner_item) = fetch_item_by_id(tx, owner_id)? else {
            continue;
        };
        if owner_item.project_slug != item.project_slug
            || resolves_blockers(owner_item.status)
            || owner_item.archived_at.is_some()
        {
            continue;
        }
        let rank = (
            route_agent.trim().eq_ignore_ascii_case(author),
            item.parent_id.as_deref() == Some(owner_id),
            owner_id == item.id,
            updated_at,
        );
        if best.as_ref().is_none_or(|(best_rank, _)| rank > *best_rank) {
            best = Some((rank, owner_item.id));
        }
    }

    Ok(best.and_then(|(_, owner_id)| (owner_id != item.id).then_some(owner_id)))
}

/// Tells the author of `item`'s pull request that it now conflicts with its base branch. The caller
/// checks that it didn't before, so this pings once however many syncs or pushes the conflict
/// lasts. The reference also names the head, so a conflict that comes and goes without a push
/// doesn't ping again.
///
/// When an open `item:<owner_id>` session route owns the PR's `worktree_branch`, the wakeup is
/// posted to that branch-owning `item:<owner_id>` channel so conflicts wake the exact worktree
/// checked out on `item.branch`.
pub(crate) fn wake_conflicting_author(
    tx: &Connection,
    item: &WorkItem,
) -> BridgeResult<Option<PostedMessageOutcome>> {
    let Some(pr_number) = item.pr_number else {
        return Ok(None);
    };
    if resolves_blockers(item.status) || item.archived_at.is_some() {
        return Ok(None);
    }
    // Whoever claims a PR may be reviewing it, so the author comes first. A mirrored task's author
    // is a placeholder until an agent opens a PR for it.
    let Some(author) = [Some(item.author_id.as_str()), item.assignee_id.as_deref()]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|a| !a.is_empty() && !a.eq_ignore_ascii_case(SYSTEM_AUTHOR_ID))
    else {
        return Ok(None);
    };
    let branch_owner_id = find_branch_owning_item(tx, item, author)?;
    let channel = branch_owner_id.as_deref().map_or_else(
        || format!("item:{}", item.id),
        |owner| format!("item:{owner}"),
    );
    let body = if let Some(ref owner_id) = branch_owner_id {
        format!(
            "@{author} [Conflicts] PR #{pr_number} {title}\nIt can't merge until its conflicts with the base branch are resolved.\nPR item: {id} · Branch owner: {owner_id} · Status: {status} · Priority: {priority}\nNext: merge the base branch into the PR's branch, resolve the conflicts and push.",
            title = defang_mentions(&item.title),
            id = item.id,
            status = item.status.as_str(),
            priority = item.priority.as_str(),
        )
    } else {
        format!(
            "@{author} [Conflicts] PR #{pr_number} {title}\nIt can't merge until its conflicts with the base branch are resolved.\nItem: {id} · Status: {status} · Priority: {priority}\nNext: merge the base branch into the PR's branch, resolve the conflicts and push.",
            title = defang_mentions(&item.title),
            id = item.id,
            status = item.status.as_str(),
            priority = item.priority.as_str(),
        )
    };
    let outcome = insert_caused_message_in_tx(
        tx,
        PostMessage {
            project_slug: item.project_slug.clone(),
            channel,
            author_id: SYSTEM_AUTHOR_ID.to_string(),
            author_display: Some("Bridge".to_string()),
            author_role: Some(AgentRole::Agent),
            body,
            mentions: vec![author.to_string()],
            source: MessageSource::System,
            external_ref: Some(format!(
                "{WAKEUP_EXTERNAL_REF_PREFIX}conflicts:{}:{pr_number}:{}",
                item.id,
                item.head_sha.as_deref().unwrap_or_default()
            )),
        },
        // The base branch moved, or the PR did on GitHub; no session here caused it.
        None,
    )?;
    Ok(outcome.is_new.then_some(outcome))
}
