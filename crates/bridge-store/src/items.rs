//! Work item CRUD, lookup, filtering, hierarchy/blocker/AC invariants, and atomic claim leases.

use std::collections::{BTreeSet, VecDeque};

use bridge_core::{
    AUTOCLOSE_EXTERNAL_REF_PREFIX, AcceptanceCriterion, ActingSession, AgentRole, ApprovalRequest,
    BridgeError, BridgeResult, ClaimItem, CreateItem, DEFAULT_LEASE_SECS, ItemFilter, ItemKind,
    ItemStatus, MessageSource, Origin, PermissionProfile, PostMessage, PrState, Priority,
    ReleaseItem, SYSTEM_AUTHOR_ID, UpdateItem, WorkItem, format_timestamp,
    has_unchecked_acceptance_criteria, is_expired, now_rfc3339, now_utc, rfc3339_after_secs_from,
};
use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params, params_from_iter};
use uuid::Uuid;

use crate::helpers::{
    decode_json, encode_json, i64_to_u64, is_unique_violation, map_sqlite_err, parse_stored_enum,
    require_non_empty, u64_to_i64, usize_to_i64,
};
use crate::messages::{PostedMessageOutcome, insert_caused_message_in_tx};
use crate::wakeups::{
    just_resolved, resolves_blockers, wake_conflicting_author, wake_unblocked_dependents,
};

/// Recorded PR checks transition emitted when a PR item's `checks_status` changes or reports
/// on a new `head_sha`.
pub(crate) struct PrChecksTransition {
    pub(crate) project_slug: String,
    pub(crate) item_id: String,
    pub(crate) pr_number: u64,
    pub(crate) head_sha: String,
    pub(crate) previous_status: Option<String>,
    pub(crate) new_status: String,
}

/// Result of a work-item mutation that may also auto-complete its parent task and emit
/// `[Auto-Completed]` / `[Unblocked]` system messages inside the same transaction.
pub(crate) struct ItemMutationOutcome {
    pub(crate) item: WorkItem,
    pub(crate) auto_completed: Vec<WorkItem>,
    pub(crate) wakeups: Vec<PostedMessageOutcome>,
    pub(crate) checks_changed: Option<PrChecksTransition>,
    pub(crate) cancelled_approvals: Vec<ApprovalRequest>,
}

pub(crate) const MAX_BLOCKERS_PER_ITEM: usize = 20;
const MAX_ACCEPTANCE_CRITERIA: usize = 30;
const MAX_AC_TEXT_CHARS: usize = 300;
const MAX_AC_PROOF_CHARS: usize = 500;

pub(crate) const ITEM_COLUMNS: &str = "
    id, project_slug, external_id, title, kind, status, priority, description,
    author_id, author_model, assignee_id, lease_expires_at, lease_note,
    pr_number, pr_url, branch, head_sha, checks_status,
    parent_id, blocked_by_json, acceptance_criteria_json, external_readonly,
    created_at, updated_at, claimed_at, is_draft, milestone_id, archived_at,
    has_conflicts, is_fork, claim_scope, pr_state, needs_human
";

fn item_col<T: rusqlite::types::FromSql>(row: &Row<'_>, idx: usize, name: &str) -> BridgeResult<T> {
    row.get(idx)
        .map_err(|err| map_sqlite_err(&format!("read work_items.{name}"), &err))
}

pub(crate) fn row_to_item(row: &Row<'_>) -> BridgeResult<WorkItem> {
    let kind_raw: String = item_col(row, 4, "kind")?;
    let status_raw: String = item_col(row, 5, "status")?;
    let priority_raw: String = item_col(row, 6, "priority")?;
    let pr_number_raw: Option<i64> = item_col(row, 13, "pr_number")?;
    let pr_number = pr_number_raw
        .map(|val| i64_to_u64("work_items.pr_number", val))
        .transpose()?;
    let blocked_by_raw: String = item_col(row, 19, "blocked_by_json")?;
    let ac_raw: String = item_col(row, 20, "acceptance_criteria_json")?;
    let external_readonly_raw: i64 = item_col(row, 21, "external_readonly")?;
    let is_draft_raw: i64 = item_col(row, 25, "is_draft")?;
    let is_fork_raw: i64 = item_col(row, 29, "is_fork")?;
    let pr_state_raw: Option<String> = item_col(row, 31, "pr_state")?;
    let needs_human_raw: i64 = item_col(row, 32, "needs_human")?;
    let pr_state = pr_state_raw
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| parse_stored_enum::<PrState>("work_items.pr_state", s))
        .transpose()?;

    Ok(WorkItem {
        id: item_col(row, 0, "id")?,
        project_slug: item_col(row, 1, "project_slug")?,
        external_id: item_col(row, 2, "external_id")?,
        title: item_col(row, 3, "title")?,
        kind: parse_stored_enum::<ItemKind>("work_items.kind", &kind_raw)?,
        status: parse_stored_enum::<ItemStatus>("work_items.status", &status_raw)?,
        priority: parse_stored_enum::<Priority>("work_items.priority", &priority_raw)?,
        description: item_col(row, 7, "description")?,
        author_id: item_col(row, 8, "author_id")?,
        author_model: item_col(row, 9, "author_model")?,
        assignee_id: item_col(row, 10, "assignee_id")?,
        claimed_at: item_col(row, 24, "claimed_at")?,
        lease_expires_at: item_col(row, 11, "lease_expires_at")?,
        lease_note: item_col(row, 12, "lease_note")?,
        claim_scope: item_col(row, 30, "claim_scope")?,
        pr_number,
        pr_url: item_col(row, 14, "pr_url")?,
        pr_state,
        branch: item_col(row, 15, "branch")?,
        head_sha: item_col(row, 16, "head_sha")?,
        checks_status: item_col(row, 17, "checks_status")?,
        is_draft: is_draft_raw != 0,
        is_fork: is_fork_raw != 0,
        has_conflicts: item_col(row, 28, "has_conflicts")?,
        parent_id: item_col(row, 18, "parent_id")?,
        blocked_by: decode_json("work_items.blocked_by_json", &blocked_by_raw)?,
        acceptance_criteria: decode_json("work_items.acceptance_criteria_json", &ac_raw)?,
        external_readonly: external_readonly_raw != 0,
        needs_human: needs_human_raw != 0,
        milestone_id: item_col(row, 26, "milestone_id")?,
        archived_at: item_col(row, 27, "archived_at")?,
        created_at: item_col(row, 22, "created_at")?,
        updated_at: item_col(row, 23, "updated_at")?,
    })
}

pub(crate) fn fetch_item_by_id(conn: &Connection, item_id: &str) -> BridgeResult<Option<WorkItem>> {
    let sql = format!("SELECT {ITEM_COLUMNS} FROM work_items WHERE id = ?1");
    conn.query_row(&sql, params![item_id], |row| Ok(row_to_item(row)))
        .optional()
        .map_err(|err| map_sqlite_err("query work item by id", &err))?
        .transpose()
}

fn normalize_acceptance_criteria(
    raw: &[AcceptanceCriterion],
) -> BridgeResult<Vec<AcceptanceCriterion>> {
    if raw.len() > MAX_ACCEPTANCE_CRITERIA {
        return Err(BridgeError::InvalidInput(format!(
            "acceptance_criteria cannot exceed {MAX_ACCEPTANCE_CRITERIA} items"
        )));
    }
    let mut seen_ids = BTreeSet::new();
    let mut out = Vec::with_capacity(raw.len());
    for entry in raw {
        let text = entry.text.trim();
        if text.is_empty() {
            return Err(BridgeError::InvalidInput(
                "acceptance criterion 'text' must not be empty".to_string(),
            ));
        }
        if text.chars().count() > MAX_AC_TEXT_CHARS {
            return Err(BridgeError::InvalidInput(format!(
                "acceptance criterion 'text' exceeds {MAX_AC_TEXT_CHARS} characters"
            )));
        }
        let proof = entry
            .proof
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|p| {
                if p.chars().count() > MAX_AC_PROOF_CHARS {
                    Err(BridgeError::InvalidInput(format!(
                        "acceptance criterion 'proof' exceeds {MAX_AC_PROOF_CHARS} characters"
                    )))
                } else {
                    Ok(p.to_string())
                }
            })
            .transpose()?;
        let trimmed_id = entry.id.trim();
        let id = if trimmed_id.is_empty() {
            let short = Uuid::new_v4().simple().to_string();
            format!("ac-{}", &short[..8])
        } else {
            trimmed_id.to_string()
        };
        if !seen_ids.insert(id.to_ascii_lowercase()) {
            return Err(BridgeError::InvalidInput(format!(
                "duplicate acceptance criterion id '{id}'"
            )));
        }
        out.push(AcceptanceCriterion {
            id,
            text: text.to_string(),
            done: entry.done,
            proof,
        });
    }
    Ok(out)
}

fn validate_parent_id(
    conn: &Connection,
    self_id: Option<&str>,
    project_slug: &str,
    raw_parent: Option<&str>,
) -> BridgeResult<Option<String>> {
    let Some(parent_id) = raw_parent.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if self_id == Some(parent_id) {
        return Err(BridgeError::InvalidInput(
            "work item cannot be its own parent".to_string(),
        ));
    }
    let parent = fetch_item_by_id(conn, parent_id)?
        .ok_or_else(|| BridgeError::NotFound(format!("parent work item '{parent_id}'")))?;
    if parent.project_slug != project_slug {
        return Err(BridgeError::InvalidInput(format!(
            "parent work item '{parent_id}' belongs to project '{}', not '{project_slug}'",
            parent.project_slug
        )));
    }
    if parent.parent_id.is_some() {
        return Err(BridgeError::InvalidInput(format!(
            "parent work item '{parent_id}' is already a subtask (hierarchy is limited to 1 level)"
        )));
    }
    if let Some(id) = self_id {
        let has_children: i64 = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM work_items WHERE parent_id = ?1)",
                params![id],
                |row| row.get(0),
            )
            .map_err(|err| map_sqlite_err("check work item children", &err))?;
        if has_children != 0 {
            return Err(BridgeError::InvalidInput(format!(
                "work item '{id}' already has subtasks and cannot become a subtask itself"
            )));
        }
    }
    Ok(Some(parent_id.to_string()))
}

pub(crate) fn validate_blocked_by(
    conn: &Connection,
    self_id: Option<&str>,
    project_slug: &str,
    raw_blockers: &[String],
) -> BridgeResult<Vec<String>> {
    let mut cleaned = Vec::new();
    let mut seen = BTreeSet::new();
    for raw in raw_blockers {
        let bid = raw.trim();
        if bid.is_empty() {
            continue;
        }
        if self_id == Some(bid) {
            return Err(BridgeError::InvalidInput(
                "work item cannot block itself".to_string(),
            ));
        }
        if seen.insert(bid.to_string()) {
            cleaned.push(bid.to_string());
        }
    }
    if cleaned.len() > MAX_BLOCKERS_PER_ITEM {
        return Err(BridgeError::InvalidInput(format!(
            "blocked_by cannot exceed {MAX_BLOCKERS_PER_ITEM} items"
        )));
    }

    // Verify every blocker exists in the same project and check for dependency cycles via BFS.
    let mut queue: VecDeque<String> = VecDeque::new();
    let mut visited = BTreeSet::new();
    for bid in &cleaned {
        let blocker = fetch_item_by_id(conn, bid)?
            .ok_or_else(|| BridgeError::NotFound(format!("blocker work item '{bid}'")))?;
        if blocker.project_slug != project_slug {
            return Err(BridgeError::InvalidInput(format!(
                "blocker work item '{bid}' belongs to project '{}', not '{project_slug}'",
                blocker.project_slug
            )));
        }
        if visited.insert(bid.clone()) {
            for transitive in blocker.blocked_by {
                queue.push_back(transitive);
            }
        }
    }
    if let Some(target_id) = self_id {
        while let Some(next_id) = queue.pop_front() {
            if next_id == target_id {
                return Err(BridgeError::InvalidInput(format!(
                    "blocked_by creates a circular dependency involving '{target_id}'"
                )));
            }
            if visited.insert(next_id.clone())
                && let Some(node) = fetch_item_by_id(conn, &next_id)?
            {
                for dep in node.blocked_by {
                    queue.push_back(dep);
                }
            }
        }
    }

    Ok(cleaned)
}

/// Validates that `raw` names an existing milestone in `project_slug` (blank -> `None`).
fn validate_milestone_id(
    conn: &Connection,
    project_slug: &str,
    raw: Option<&str>,
) -> BridgeResult<Option<String>> {
    let Some(milestone_id) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let owner: Option<String> = conn
        .query_row(
            "SELECT project_slug FROM milestones WHERE id = ?1",
            params![milestone_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(|err| map_sqlite_err("query milestone project", &err))?;
    match owner {
        None => Err(BridgeError::NotFound(format!("milestone '{milestone_id}'"))),
        Some(owner) if owner != project_slug => Err(BridgeError::InvalidInput(format!(
            "milestone '{milestone_id}' belongs to project '{owner}', not '{project_slug}'"
        ))),
        Some(_) => Ok(Some(milestone_id.to_string())),
    }
}

fn reject_forged_pr_merge(
    pr_number: Option<u64>,
    existing_pr_state: Option<PrState>,
    next_status: Option<ItemStatus>,
    next_pr_state: Option<PrState>,
    from_github_sync: bool,
) -> BridgeResult<()> {
    if from_github_sync {
        return Ok(());
    }
    if next_pr_state == Some(PrState::Merged) {
        return Err(BridgeError::InvalidInput(
            "PR merge state is server-derived from GitHub sync and cannot be set manually"
                .to_string(),
        ));
    }
    if pr_number.is_some()
        && next_status == Some(ItemStatus::Merged)
        && existing_pr_state != Some(PrState::Merged)
    {
        return Err(BridgeError::InvalidInput(
            "PR merge status is server-derived from GitHub sync and cannot be set manually"
                .to_string(),
        ));
    }
    Ok(())
}

fn has_open_blockers(tx: &Connection, blocked_by: &[String]) -> BridgeResult<bool> {
    for bid in blocked_by {
        let trimmed = bid.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(blocker) = fetch_item_by_id(tx, trimmed)?
            && !resolves_blockers(blocker.status)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Inserts a new work item.
pub(crate) fn create_item(conn: &mut Connection, input: CreateItem) -> BridgeResult<WorkItem> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin create_item tx", &err))?;
    let item = insert_item(&tx, input)?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit create_item tx", &err))?;
    Ok(item)
}

fn clear_claim_lease_fields(item: &mut WorkItem) {
    item.assignee_id = None;
    item.claimed_at = None;
    item.lease_expires_at = None;
    item.lease_note = None;
    item.claim_scope = None;
}

fn initial_pr_state(pr_number: Option<u64>, status: ItemStatus) -> Option<PrState> {
    pr_number.map(|_| match status {
        ItemStatus::Merged => PrState::Merged,
        ItemStatus::Closed => PrState::Closed,
        _ => PrState::Open,
    })
}

fn persist_new_item(tx: &Connection, item: &WorkItem) -> BridgeResult<()> {
    let pr_number_i64 = item
        .pr_number
        .map(|num| u64_to_i64("pr_number", num))
        .transpose()?;
    let blocked_by_json = encode_json("work_items.blocked_by_json", &item.blocked_by)?;
    let ac_json = encode_json(
        "work_items.acceptance_criteria_json",
        &item.acceptance_criteria,
    )?;
    let insert_result = tx.execute(
        "INSERT INTO work_items (
            id, project_slug, external_id, title, kind, status, priority, description,
            author_id, author_model, assignee_id, lease_expires_at, lease_note,
            pr_number, pr_url, pr_state, branch, head_sha, checks_status, is_draft, is_fork,
            parent_id, blocked_by_json, acceptance_criteria_json, external_readonly,
            created_at, updated_at, milestone_id, needs_human
        ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8,
            ?9, ?10, NULL, NULL, NULL,
            ?11, ?12, ?25, ?13, ?14, ?15, ?16, ?24,
            ?17, ?18, ?19, ?20,
            ?21, ?22, ?23, ?26
        )",
        params![
            item.id,
            item.project_slug,
            item.external_id,
            item.title,
            item.kind.as_str(),
            item.status.as_str(),
            item.priority.as_str(),
            item.description,
            item.author_id,
            item.author_model,
            pr_number_i64,
            item.pr_url,
            item.branch,
            item.head_sha,
            item.checks_status,
            i64::from(item.is_draft),
            item.parent_id,
            blocked_by_json,
            ac_json,
            i64::from(item.external_readonly),
            item.created_at,
            item.updated_at,
            item.milestone_id,
            i64::from(item.is_fork),
            item.pr_state.map(PrState::as_str),
            i64::from(item.needs_human),
        ],
    );
    if let Err(err) = insert_result {
        if is_unique_violation(&err) {
            return Err(BridgeError::InvalidInput(format!(
                "work item already exists for project '{}' PR {:?}",
                item.project_slug, item.pr_number
            )));
        }
        return Err(map_sqlite_err("insert work item", &err));
    }
    Ok(())
}

/// Validates and inserts a new work item inside the caller's write transaction.
pub(crate) fn insert_item(tx: &Connection, input: CreateItem) -> BridgeResult<WorkItem> {
    let project_slug = require_non_empty("project_slug", &input.project_slug)?.to_string();
    let title = require_non_empty("title", &input.title)?.to_string();
    let author_id = require_non_empty("author_id", &input.author_id)?.to_string();
    let status = input.status.unwrap_or(ItemStatus::Ready);
    reject_forged_pr_merge(
        input.pr_number,
        None,
        Some(status),
        None,
        input.from_github_sync,
    )?;
    let pr_state = initial_pr_state(input.pr_number, status);
    let is_draft = !pr_state.is_some_and(PrState::is_terminal) && input.is_draft;
    let acceptance_criteria = normalize_acceptance_criteria(&input.acceptance_criteria)?;

    let id = Uuid::new_v4().to_string();
    let now = now_rfc3339();
    let parent_id = validate_parent_id(tx, Some(&id), &project_slug, input.parent_id.as_deref())?;
    let blocked_by = validate_blocked_by(tx, Some(&id), &project_slug, &input.blocked_by)?;
    let milestone_id = validate_milestone_id(tx, &project_slug, input.milestone_id.as_deref())?;

    let item = WorkItem {
        id,
        project_slug,
        external_id: input.external_id,
        title,
        kind: input.kind,
        status,
        priority: input.priority,
        description: input.description,
        author_id,
        author_model: input.author_model,
        assignee_id: None,
        claimed_at: None,
        lease_expires_at: None,
        lease_note: None,
        claim_scope: None,
        pr_number: input.pr_number,
        pr_url: input.pr_url,
        pr_state,
        branch: input.branch,
        head_sha: input.head_sha,
        checks_status: input.checks_status,
        is_draft,
        is_fork: input.is_fork,
        has_conflicts: None,
        parent_id,
        blocked_by,
        acceptance_criteria,
        external_readonly: input.external_readonly,
        needs_human: input.needs_human,
        milestone_id,
        archived_at: None,
        created_at: now.clone(),
        updated_at: now,
    };
    persist_new_item(tx, &item)?;
    Ok(item)
}

fn apply_pr_update_fields(item: &mut WorkItem, patch: &mut UpdateItem) {
    if let Some(pr_number) = patch.pr_number.take() {
        if item.pr_number != Some(pr_number) {
            item.has_conflicts = None;
            item.is_fork = false;
            item.pr_state = Some(PrState::Open);
        }
        item.pr_number = Some(pr_number);
    }
    if let Some(pr_url) = patch.pr_url.take() {
        item.pr_url = Some(pr_url);
    }
    if let Some(pr_state) = patch.pr_state.take() {
        if item.pr_number.is_some() {
            item.pr_state = Some(pr_state);
        }
    } else if patch.from_github_sync && item.pr_number.is_some() {
        match patch.status {
            Some(ItemStatus::Merged) => item.pr_state = Some(PrState::Merged),
            Some(ItemStatus::Closed) => item.pr_state = Some(PrState::Closed),
            _ => {}
        }
    }
    if let Some(branch) = patch.branch.take() {
        item.branch = Some(branch);
    }
    if let Some(head_sha) = patch.head_sha.take() {
        // A checks verdict belongs to the commit it ran on. Until the new head reports, a PR that
        // had checks is pending, not whatever the old head was (`None` would pass the merge gate).
        let moved = item.head_sha.as_ref().is_some_and(|old| *old != head_sha);
        if moved && item.checks_status.is_some() {
            item.checks_status = Some("pending".to_string());
        }
        item.head_sha = Some(head_sha);
    }
    if let Some(checks_status) = patch.checks_status.take() {
        item.checks_status = Some(checks_status);
    }
    if let Some(is_draft) = patch.is_draft.take() {
        item.is_draft = is_draft;
    }
    if let Some(is_fork) = patch.is_fork.take() {
        item.is_fork = is_fork;
    }
    if let Some(has_conflicts) = patch.has_conflicts.take() {
        item.has_conflicts = Some(has_conflicts);
    }
    if item.pr_state.is_some_and(PrState::is_terminal) {
        item.is_draft = false;
        if item.has_conflicts == Some(true) {
            item.has_conflicts = Some(false);
        }
    }
}

fn apply_update_fields(
    tx: &Connection,
    item: &mut WorkItem,
    mut patch: UpdateItem,
) -> BridgeResult<()> {
    if let Some(title) = patch.title.take() {
        item.title = require_non_empty("title", &title)?.to_string();
    }
    if let Some(kind) = patch.kind.take() {
        item.kind = kind;
    }
    if let Some(status) = patch.status {
        item.status = status;
    }
    if let Some(priority) = patch.priority.take() {
        item.priority = priority;
    }
    if let Some(description) = patch.description.take() {
        item.description = description;
    }
    if let Some(author_id) = patch.author_id.take() {
        item.author_id = require_non_empty("author_id", &author_id)?.to_string();
    }
    match std::mem::replace(
        &mut patch.author_model,
        bridge_core::AuthorModelPatch::Unchanged,
    ) {
        bridge_core::AuthorModelPatch::Unchanged => {}
        bridge_core::AuthorModelPatch::Clear => item.author_model = None,
        bridge_core::AuthorModelPatch::Set(model) => {
            let trimmed = model.trim();
            if !trimmed.is_empty() {
                item.author_model = Some(trimmed.to_string());
            }
        }
    }
    if let Some(external_id) = patch.external_id.take() {
        item.external_id = Some(external_id);
    }
    apply_pr_update_fields(item, &mut patch);
    if patch.clear_parent {
        item.parent_id = None;
    } else if let Some(raw_parent) = patch.parent_id {
        item.parent_id =
            validate_parent_id(tx, Some(&item.id), &item.project_slug, Some(&raw_parent))?;
    }
    if let Some(raw_blockers) = patch.blocked_by {
        item.blocked_by =
            validate_blocked_by(tx, Some(&item.id), &item.project_slug, &raw_blockers)?;
    }
    if let Some(raw_ac) = patch.acceptance_criteria {
        item.acceptance_criteria = normalize_acceptance_criteria(&raw_ac)?;
    }
    if patch.clear_milestone {
        item.milestone_id = None;
    } else if let Some(raw_milestone) = patch.milestone_id {
        item.milestone_id = validate_milestone_id(tx, &item.project_slug, Some(&raw_milestone))?;
    }
    if let Some(archived) = patch.archived {
        item.archived_at = if archived {
            Some(item.archived_at.clone().unwrap_or_else(now_rfc3339))
        } else {
            None
        };
    }
    if let Some(needs_human) = patch.needs_human {
        item.needs_human = needs_human;
    }
    Ok(())
}

const fn is_archive_only_patch(patch: &UpdateItem) -> bool {
    patch.archived.is_some()
        && patch.title.is_none()
        && patch.kind.is_none()
        && patch.status.is_none()
        && patch.priority.is_none()
        && patch.description.is_none()
        && patch.external_id.is_none()
        && patch.pr_number.is_none()
        && patch.pr_url.is_none()
        && patch.pr_state.is_none()
        && patch.branch.is_none()
        && patch.head_sha.is_none()
        && patch.checks_status.is_none()
        && patch.is_draft.is_none()
        && patch.is_fork.is_none()
        && patch.has_conflicts.is_none()
        && patch.parent_id.is_none()
        && !patch.clear_parent
        && patch.blocked_by.is_none()
        && patch.acceptance_criteria.is_none()
        && patch.milestone_id.is_none()
        && !patch.clear_milestone
        && patch.needs_human.is_none()
        && patch.author_id.is_none()
        && matches!(patch.author_model, bridge_core::AuthorModelPatch::Unchanged)
}

fn fetch_children_by_parent(tx: &Connection, parent_id: &str) -> BridgeResult<Vec<WorkItem>> {
    let sql = format!(
        "SELECT {ITEM_COLUMNS} FROM work_items WHERE parent_id = ?1 ORDER BY created_at ASC, id ASC"
    );
    let mut stmt = tx
        .prepare(&sql)
        .map_err(|err| map_sqlite_err("prepare parent children query", &err))?;
    let rows = stmt
        .query_map(params![parent_id], |row| Ok(row_to_item(row)))
        .map_err(|err| map_sqlite_err("query parent children", &err))?;
    let mut children = Vec::new();
    for row in rows {
        let parsed = row.map_err(|err| map_sqlite_err("decode child work item", &err))?;
        children.push(parsed?);
    }
    Ok(children)
}

fn summarize_merged_children(children: &[WorkItem]) -> String {
    let labels: Vec<String> = children
        .iter()
        .filter(|child| child.status == ItemStatus::Merged)
        .map(|child| {
            child.pr_number.map_or_else(
                || format!("item {}", &child.id[..child.id.len().min(8)]),
                |pr| format!("PR #{pr}"),
            )
        })
        .collect();
    labels.join(", ")
}

/// Whom the session changing an item acts for.
fn actor_origin(conn: &Connection, actor: Option<&ActingSession>) -> BridgeResult<Option<Origin>> {
    actor.map_or(Ok(None), |session| crate::origin::of_session(conn, session))
}

/// Automatically marks a top-level parent work item `Merged` when every linked child is resolved
/// (`Merged` or `Closed`) and at least one child actually `Merged`.
///
/// Safety invariants:
/// - Never mutates `external_readonly` items or parents that already resolved.
/// - Never overrides a parent that tracks its own direct `pr_number` (GitHub sync owns that PR).
/// - Never closes a parent that still has unchecked acceptance criteria.
/// - Closing/abandoning unmerged PRs alone (`Closed` without any `Merged` child) never closes the
///   parent task.
/// - Releases any stale claim lease on the parent, records a deduplicated `[Auto-Completed]`
///   system audit note, and wakes any items that were blocked on the parent.
pub(crate) fn maybe_auto_complete_parent(
    tx: &Connection,
    parent_id: &str,
    trigger_item: &WorkItem,
    actor: Option<&Origin>,
) -> BridgeResult<(Vec<WorkItem>, Vec<PostedMessageOutcome>)> {
    let Some(mut parent) = fetch_item_by_id(tx, parent_id)? else {
        return Ok((Vec::new(), Vec::new()));
    };
    if parent.external_readonly
        || resolves_blockers(parent.status)
        || parent.pr_number.is_some()
        || has_unchecked_acceptance_criteria(&parent)
    {
        return Ok((Vec::new(), Vec::new()));
    }

    let children = fetch_children_by_parent(tx, &parent.id)?;
    if children.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    let all_resolved = children.iter().all(|c| resolves_blockers(c.status));
    let any_merged = children.iter().any(|c| c.status == ItemStatus::Merged);
    if !all_resolved || !any_merged {
        return Ok((Vec::new(), Vec::new()));
    }

    parent.status = ItemStatus::Merged;
    parent.assignee_id = None;
    parent.claimed_at = None;
    parent.lease_expires_at = None;
    parent.lease_note = None;
    parent.claim_scope = None;
    parent.updated_at = now_rfc3339();

    tx.execute(
        "UPDATE work_items
         SET status = ?1, assignee_id = NULL, claimed_at = NULL, lease_expires_at = NULL,
             lease_note = NULL, claim_scope = NULL, claim_session = NULL, updated_at = ?2
         WHERE id = ?3",
        params![parent.status.as_str(), parent.updated_at, parent.id],
    )
    .map_err(|err| map_sqlite_err("auto-complete parent work item", &err))?;

    let mut messages = Vec::new();
    let merged_summary = summarize_merged_children(&children);
    let audit_body = format!(
        "[Auto-Completed] Marked merged after all linked work finished (merged: {merged_summary})."
    );
    let audit = insert_caused_message_in_tx(
        tx,
        PostMessage {
            project_slug: parent.project_slug.clone(),
            channel: format!("item:{}", parent.id),
            author_id: SYSTEM_AUTHOR_ID.to_string(),
            author_display: Some("Bridge".to_string()),
            author_role: Some(AgentRole::Agent),
            body: audit_body,
            mentions: Vec::new(),
            source: MessageSource::System,
            external_ref: Some(format!(
                "{AUTOCLOSE_EXTERNAL_REF_PREFIX}{}:{}",
                parent.id, trigger_item.id
            )),
        },
        actor,
    )?;
    if audit.is_new {
        messages.push(audit);
    }

    let (unblocked, wake_msgs) = wake_unblocked_dependents(tx, &parent, actor)?;
    messages.extend(wake_msgs);
    let mut updated = vec![parent];
    updated.extend(unblocked);
    Ok((updated, messages))
}

pub(crate) fn finalize_item_transitions(
    tx: &Connection,
    item: &WorkItem,
    previous_status: ItemStatus,
    previous_parent_id: Option<&str>,
    actor: Option<&Origin>,
) -> BridgeResult<(Vec<WorkItem>, Vec<PostedMessageOutcome>)> {
    let mut wakeups = Vec::new();
    let mut auto_completed = Vec::new();
    let mut candidate_parents: Vec<String> = Vec::new();

    if just_resolved(previous_status, item.status) {
        let (unblocked, wake_msgs) = wake_unblocked_dependents(tx, item, actor)?;
        auto_completed.extend(unblocked);
        wakeups.extend(wake_msgs);
        if let Some(ref pid) = item.parent_id {
            candidate_parents.push(pid.clone());
        }
    }
    if previous_parent_id != item.parent_id.as_deref() {
        if let Some(old_pid) = previous_parent_id
            && !candidate_parents.iter().any(|p| p == old_pid)
        {
            candidate_parents.push(old_pid.to_string());
        }
        if resolves_blockers(item.status)
            && let Some(ref new_pid) = item.parent_id
            && !candidate_parents.contains(new_pid)
        {
            candidate_parents.push(new_pid.clone());
        }
    }

    for parent_id in candidate_parents {
        let (completed_items, parent_msgs) =
            maybe_auto_complete_parent(tx, &parent_id, item, actor)?;
        auto_completed.extend(completed_items);
        wakeups.extend(parent_msgs);
    }

    Ok((auto_completed, wakeups))
}

fn detect_pr_checks_transition(
    item: &WorkItem,
    previous_checks_status: Option<String>,
    previous_head_sha: Option<&str>,
) -> Option<PrChecksTransition> {
    if matches!(item.status, ItemStatus::Merged | ItemStatus::Closed)
        || item.pr_state.is_some_and(PrState::is_terminal)
    {
        return None;
    }
    let pr_number = item.pr_number?;
    let head_sha = item
        .head_sha
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let next_status = item
        .checks_status
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    if previous_checks_status.as_deref().map(str::trim) == Some(next_status)
        && previous_head_sha.map(str::trim) == Some(head_sha)
    {
        return None;
    }
    Some(PrChecksTransition {
        project_slug: item.project_slug.clone(),
        item_id: item.id.clone(),
        pr_number,
        head_sha: head_sha.to_string(),
        previous_status: previous_checks_status.filter(|s| !s.trim().is_empty()),
        new_status: next_status.to_string(),
    })
}

fn persist_updated_item(tx: &Connection, item: &WorkItem) -> BridgeResult<()> {
    let pr_number_i64 = item
        .pr_number
        .map(|num| u64_to_i64("pr_number", num))
        .transpose()?;
    let blocked_by_json = encode_json("work_items.blocked_by_json", &item.blocked_by)?;
    let ac_json = encode_json(
        "work_items.acceptance_criteria_json",
        &item.acceptance_criteria,
    )?;

    let update_res = tx.execute(
        "UPDATE work_items
         SET title = ?1, kind = ?2, status = ?3, priority = ?4, description = ?5,
             external_id = ?6, pr_number = ?7, pr_url = ?8, branch = ?9,
             head_sha = ?10, checks_status = ?11, is_draft = ?12, parent_id = ?13,
             blocked_by_json = ?14, acceptance_criteria_json = ?15, updated_at = ?16,
             milestone_id = ?18, author_model = ?19, author_id = ?20, archived_at = ?21,
             has_conflicts = ?22, is_fork = ?23, pr_state = ?24, needs_human = ?25
         WHERE id = ?17",
        params![
            item.title,
            item.kind.as_str(),
            item.status.as_str(),
            item.priority.as_str(),
            item.description,
            item.external_id,
            pr_number_i64,
            item.pr_url,
            item.branch,
            item.head_sha,
            item.checks_status,
            i64::from(item.is_draft),
            item.parent_id,
            blocked_by_json,
            ac_json,
            item.updated_at,
            item.id,
            item.milestone_id,
            item.author_model,
            item.author_id,
            item.archived_at,
            item.has_conflicts,
            i64::from(item.is_fork),
            item.pr_state.map(PrState::as_str),
            i64::from(item.needs_human),
        ],
    );

    if let Err(err) = update_res {
        if is_unique_violation(&err) {
            return Err(BridgeError::InvalidInput(format!(
                "work item already exists for project '{}' PR {:?}",
                item.project_slug, item.pr_number
            )));
        }
        return Err(map_sqlite_err("update work item", &err));
    }
    Ok(())
}

fn maybe_autoclose_on_ac_completion(
    tx: &Connection,
    item: &mut WorkItem,
    patch_status_was_none: bool,
    had_unchecked_ac: bool,
) -> BridgeResult<Option<u64>> {
    let Some(pr_number) = item.pr_number else {
        return Ok(None);
    };
    if item.external_readonly
        || item.kind == ItemKind::Pr
        || item.pr_state != Some(PrState::Merged)
        || matches!(item.status, ItemStatus::Merged | ItemStatus::Closed)
        || !patch_status_was_none
        || !had_unchecked_ac
        || has_unchecked_acceptance_criteria(item)
        || has_open_blockers(tx, &item.blocked_by)?
    {
        return Ok(None);
    }
    item.status = ItemStatus::Merged;
    clear_claim_lease_fields(item);
    Ok(Some(pr_number))
}

fn reconcile_approvals_if_terminal_pr(
    tx: &Connection,
    item: &WorkItem,
    previous_status: ItemStatus,
    previous_pr_state: Option<PrState>,
) -> BridgeResult<Vec<ApprovalRequest>> {
    let was_terminal = matches!(previous_status, ItemStatus::Merged | ItemStatus::Closed)
        || previous_pr_state.is_some_and(PrState::is_terminal);
    let is_terminal = matches!(item.status, ItemStatus::Merged | ItemStatus::Closed)
        || item.pr_state.is_some_and(PrState::is_terminal);
    if item.pr_number.is_some() && !was_terminal && is_terminal {
        crate::approvals::reconcile_stale_merge_approvals_in_tx(tx, Some(&item.project_slug))
    } else {
        Ok(Vec::new())
    }
}

fn finish_ac_autoclose(
    tx: &Connection,
    item: &WorkItem,
    pr_number: u64,
    actor: Option<&Origin>,
) -> BridgeResult<Option<PostedMessageOutcome>> {
    tx.execute(
        "UPDATE work_items
         SET assignee_id = NULL, claimed_at = NULL, lease_expires_at = NULL,
             lease_note = NULL, claim_scope = NULL, claim_session = NULL
         WHERE id = ?1",
        params![item.id],
    )
    .map_err(|err| map_sqlite_err("clear claim lease on AC auto-close", &err))?;
    let audit = insert_caused_message_in_tx(
        tx,
        PostMessage {
            project_slug: item.project_slug.clone(),
            channel: format!("item:{}", item.id),
            author_id: SYSTEM_AUTHOR_ID.to_string(),
            author_display: Some("Bridge".to_string()),
            author_role: Some(AgentRole::Agent),
            body: format!(
                "[Auto-Completed] Marked merged after PR #{pr_number} merged and all acceptance criteria were completed."
            ),
            mentions: Vec::new(),
            source: MessageSource::System,
            external_ref: Some(format!("ac-autoclose:{}:pr:{pr_number}", item.id)),
        },
        actor,
    )?;
    Ok(audit.is_new.then_some(audit))
}

/// Applies a partial update patch to an existing work item. When the update resolves the item
/// (merged/closed), also auto-completes its parent if all sibling work finished and returns any
/// `[Auto-Completed]` / `[Unblocked]` system messages committed in the same transaction.
pub(crate) fn update_item(
    conn: &mut Connection,
    item_id: &str,
    patch: UpdateItem,
) -> BridgeResult<ItemMutationOutcome> {
    let id = require_non_empty("item_id", item_id)?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin update_item tx", &err))?;

    let mut item = fetch_item_by_id(&tx, id)?
        .ok_or_else(|| BridgeError::NotFound(format!("work item '{id}'")))?;

    if item.external_readonly && !patch.from_github_sync && !is_archive_only_patch(&patch) {
        return Err(BridgeError::Conflict(format!(
            "work item '{id}' is external_readonly (mirrored from git) and cannot be edited in Bridge"
        )));
    }

    let effective_pr = patch.pr_number.or(item.pr_number);
    let pr_changed = patch
        .pr_number
        .is_some_and(|next_pr| item.pr_number != Some(next_pr));
    let existing_pr_state_for_pr = if pr_changed { None } else { item.pr_state };
    reject_forged_pr_merge(
        effective_pr,
        existing_pr_state_for_pr,
        patch.status,
        patch.pr_state,
        patch.from_github_sync,
    )?;

    let previous_status = item.status;
    let previous_pr_state = item.pr_state;
    let previous_parent_id = item.parent_id.clone();
    let previous_checks_status = item.checks_status.clone();
    let previous_head_sha = item.head_sha.clone();
    let had_conflicts = item.has_conflicts == Some(true);
    let had_unchecked_ac = has_unchecked_acceptance_criteria(&item);
    let patch_status_was_none = patch.status.is_none();
    let wake_author_on_conflicts = patch.wake_author_on_conflicts;
    let emit_checks = !patch.from_github_sync || patch.allow_checks_event;
    let set_to_ready = patch.status == Some(ItemStatus::Ready);
    let actor = actor_origin(&tx, patch.actor.as_ref())?;
    apply_update_fields(&tx, &mut item, patch)?;

    let ac_autoclose_pr =
        maybe_autoclose_on_ac_completion(&tx, &mut item, patch_status_was_none, had_unchecked_ac)?;

    let base_now = now_rfc3339();
    item.updated_at = if set_to_ready && item.status == ItemStatus::Ready {
        crate::work_queue::bump_past_closed_handouts(&tx, &item.id, base_now)?
    } else {
        base_now
    };
    persist_updated_item(&tx, &item)?;
    let mut wakeups = Vec::new();
    if let Some(pr_number) = ac_autoclose_pr
        && let Some(audit) = finish_ac_autoclose(&tx, &item, pr_number, actor.as_ref())?
    {
        wakeups.push(audit);
    }

    let (auto_completed, transition_wakeups) = finalize_item_transitions(
        &tx,
        &item,
        previous_status,
        previous_parent_id.as_deref(),
        actor.as_ref(),
    )?;
    wakeups.extend(transition_wakeups);
    if wake_author_on_conflicts
        && !had_conflicts
        && item.has_conflicts == Some(true)
        && !item.pr_state.is_some_and(PrState::is_terminal)
    {
        wakeups.extend(wake_conflicting_author(&tx, &item)?);
    }

    let checks_changed = if emit_checks {
        detect_pr_checks_transition(&item, previous_checks_status, previous_head_sha.as_deref())
    } else {
        None
    };

    let cancelled_approvals =
        reconcile_approvals_if_terminal_pr(&tx, &item, previous_status, previous_pr_state)?;

    tx.commit()
        .map_err(|err| map_sqlite_err("commit update_item tx", &err))?;
    Ok(ItemMutationOutcome {
        item,
        auto_completed,
        wakeups,
        checks_changed,
        cancelled_approvals,
    })
}

/// Fetches a work item by ID.
pub(crate) fn get_item(conn: &Connection, item_id: &str) -> BridgeResult<Option<WorkItem>> {
    fetch_item_by_id(conn, item_id.trim())
}

/// Atomically transitions a backlog item to `ready` when `needs_human = 0`, `archived_at IS NULL`,
/// `pr_number IS NULL`, and `external_readonly = 0`. Returns `Ok(Some(item))` when promoted, or
/// `Ok(None)` when missing or ineligible.
pub(crate) fn promote_backlog_item_to_ready(
    conn: &mut Connection,
    item_id: &str,
) -> BridgeResult<Option<WorkItem>> {
    let id = require_non_empty("item_id", item_id)?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin promote_backlog_item_to_ready tx", &err))?;
    let updated_at = crate::work_queue::bump_past_closed_handouts(&tx, id, now_rfc3339())?;
    let changed = tx
        .execute(
            "UPDATE work_items
             SET status = ?1, updated_at = ?2
             WHERE id = ?3
               AND status = ?4
               AND needs_human = 0
               AND archived_at IS NULL
               AND pr_number IS NULL
               AND external_readonly = 0",
            params![
                ItemStatus::Ready.as_str(),
                updated_at,
                id,
                ItemStatus::Backlog.as_str(),
            ],
        )
        .map_err(|err| map_sqlite_err("promote backlog item to ready", &err))?;
    if changed == 0 {
        tx.commit()
            .map_err(|err| map_sqlite_err("commit promote_backlog_item_to_ready noop tx", &err))?;
        return Ok(None);
    }
    let promoted = fetch_item_by_id(&tx, id)?
        .ok_or_else(|| BridgeError::Storage("work item vanished after promotion".to_string()))?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit promote_backlog_item_to_ready tx", &err))?;
    Ok(Some(promoted))
}

/// Permanently deletes a work item, unlinks its subtasks/goal links, and removes its discussion
/// messages (`item:<id>`).
pub(crate) fn delete_item(conn: &mut Connection, item_id: &str) -> BridgeResult<WorkItem> {
    let id = require_non_empty("item_id", item_id)?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin delete_item tx", &err))?;

    let item = fetch_item_by_id(&tx, id)?
        .ok_or_else(|| BridgeError::NotFound(format!("work item '{id}'")))?;
    let channel = format!("item:{}", item.id);

    tx.execute(
        "UPDATE work_items SET parent_id = NULL WHERE parent_id = ?1",
        params![item.id],
    )
    .map_err(|err| map_sqlite_err("unlink subtasks before delete_item", &err))?;
    tx.execute(
        "DELETE FROM goal_links WHERE target_kind = 'item' AND target_id = ?1",
        params![item.id],
    )
    .map_err(|err| map_sqlite_err("delete item goal links", &err))?;
    tx.execute(
        "DELETE FROM work_queue_handouts WHERE item_id = ?1",
        params![item.id],
    )
    .map_err(|err| map_sqlite_err("delete item work queue handouts", &err))?;
    tx.execute(
        "DELETE FROM messages WHERE project_slug = ?1 AND channel = ?2",
        params![item.project_slug, channel],
    )
    .map_err(|err| map_sqlite_err("delete item discussion messages", &err))?;
    tx.execute("DELETE FROM work_items WHERE id = ?1", params![item.id])
        .map_err(|err| map_sqlite_err("delete work item", &err))?;

    tx.commit()
        .map_err(|err| map_sqlite_err("commit delete_item tx", &err))?;
    Ok(item)
}

/// Finds a work item by `(project_slug, pr_number)`.
pub(crate) fn find_item_by_pr(
    conn: &Connection,
    project_slug: &str,
    pr_number: u64,
) -> BridgeResult<Option<WorkItem>> {
    let pr_i64 = u64_to_i64("pr_number", pr_number)?;
    let sql =
        format!("SELECT {ITEM_COLUMNS} FROM work_items WHERE project_slug = ?1 AND pr_number = ?2");
    conn.query_row(&sql, params![project_slug.trim(), pr_i64], |row| {
        Ok(row_to_item(row))
    })
    .optional()
    .map_err(|err| map_sqlite_err("query work item by pr", &err))?
    .transpose()
}

/// Returns `true` when any work item in `project_slug` has a non-empty `checks_status`.
pub(crate) fn project_has_observed_ci_checks(
    conn: &Connection,
    project_slug: &str,
) -> BridgeResult<bool> {
    let slug = project_slug.trim();
    if slug.is_empty() {
        return Ok(false);
    }
    let exists: i64 = conn
        .query_row(
            "SELECT EXISTS(
                SELECT 1 FROM work_items
                WHERE project_slug = ?1
                  AND checks_status IS NOT NULL
                  AND trim(checks_status) != ''
             )",
            params![slug],
            |row| row.get(0),
        )
        .map_err(|err| map_sqlite_err("query project_has_observed_ci_checks", &err))?;
    Ok(exists != 0)
}

/// Lists work items matching `filter` in deterministic `(priority, created_at, id)` order.
pub(crate) fn list_items(conn: &Connection, filter: &ItemFilter) -> BridgeResult<Vec<WorkItem>> {
    if filter.limit == Some(0) {
        return Ok(Vec::new());
    }

    let mut sql = format!("SELECT {ITEM_COLUMNS} FROM work_items WHERE 1 = 1");
    let mut values: Vec<Value> = Vec::new();

    if let Some(ref project_slug) = filter.project_slug {
        sql.push_str(" AND project_slug = ?");
        values.push(Value::Text(project_slug.clone()));
    }
    if let Some(kind) = filter.kind {
        sql.push_str(" AND kind = ?");
        values.push(Value::Text(kind.as_str().to_string()));
    }
    if let Some(status) = filter.status {
        sql.push_str(" AND status = ?");
        values.push(Value::Text(status.as_str().to_string()));
    }
    if let Some(priority) = filter.priority {
        sql.push_str(" AND priority = ?");
        values.push(Value::Text(priority.as_str().to_string()));
    }
    if let Some(ref assignee_id) = filter.assignee_id {
        sql.push_str(" AND assignee_id = ?");
        values.push(Value::Text(assignee_id.clone()));
    }
    match filter.milestone_id.as_deref().map(str::trim) {
        None | Some("") => {}
        Some(m) if m.eq_ignore_ascii_case("none") => sql.push_str(" AND milestone_id IS NULL"),
        Some(m) => {
            sql.push_str(" AND milestone_id = ?");
            values.push(Value::Text(m.to_string()));
        }
    }

    sql.push_str(" ORDER BY priority ASC, created_at ASC, rowid ASC");

    if let Some(limit) = filter.limit {
        sql.push_str(" LIMIT ?");
        values.push(Value::Integer(usize_to_i64("limit", limit)?));
    }

    let mut stmt = conn
        .prepare(&sql)
        .map_err(|err| map_sqlite_err("prepare list_items", &err))?;
    let rows = stmt
        .query_map(params_from_iter(values), |row| Ok(row_to_item(row)))
        .map_err(|err| map_sqlite_err("query list_items", &err))?;

    let mut items = Vec::new();
    for row in rows {
        let parsed = row.map_err(|err| map_sqlite_err("read work item row", &err))?;
        items.push(parsed?);
    }
    Ok(items)
}

/// Returns the opaque internal claiming session key recorded on a work item's lease, if any.
pub(crate) fn item_claim_session(conn: &Connection, item_id: &str) -> BridgeResult<Option<String>> {
    conn.query_row(
        "SELECT claim_session FROM work_items WHERE id = ?1",
        params![item_id.trim()],
        |row| row.get::<_, Option<String>>(0),
    )
    .optional()
    .map_err(|err| map_sqlite_err("read work_items.claim_session", &err))
    .map(Option::flatten)
}

struct CallerClaimIdentity {
    scope: Option<String>,
    route_project: Option<String>,
    session: Option<String>,
    ambiguous_dispatched: bool,
    active_edit_scopes: Vec<(String, String)>,
}

fn resolve_caller_claim_identity(
    conn: &Connection,
    agent_id: &str,
    item_project: &str,
    claim_scope: Option<&str>,
    claim_session: Option<&str>,
    actor: Option<&ActingSession>,
) -> BridgeResult<CallerClaimIdentity> {
    if let Some(actor) = actor {
        if let Some(run_id) = actor.run_id.as_deref() {
            let found: Option<(String, String, String)> = conn
                .query_row(
                    "SELECT route_id, project_slug, scope_key
                     FROM dispatch_runs
                     WHERE id = ?1 AND LOWER(agent_id) = LOWER(?2)",
                    params![run_id, agent_id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .optional()
                .map_err(|err| map_sqlite_err("lookup dispatch run for claim_item", &err))?;
            return Ok(match found {
                Some((route_id, project_slug, scope_key)) => CallerClaimIdentity {
                    scope: Some(scope_key),
                    route_project: Some(project_slug),
                    session: Some(format!("route:{route_id}")),
                    ambiguous_dispatched: false,
                    active_edit_scopes: Vec::new(),
                },
                None => CallerClaimIdentity {
                    scope: None,
                    route_project: None,
                    session: claim_session.map(ToString::to_string),
                    ambiguous_dispatched: false,
                    active_edit_scopes: Vec::new(),
                },
            });
        }
        if actor.dispatched {
            let runs: Vec<(String, String)> = conn
                .prepare(
                    "SELECT d.project_slug, d.scope_key
                     FROM dispatch_runs d
                     JOIN session_routes r ON r.id = d.route_id AND r.state = 'working'
                     WHERE LOWER(d.agent_id) = LOWER(?1)
                       AND d.state IN ('claimed', 'running')
                       AND d.permission_profile = ?2
                       AND d.rowid = (SELECT MAX(latest.rowid) FROM dispatch_runs latest
                                      WHERE latest.route_id = d.route_id)",
                )
                .and_then(|mut stmt| {
                    stmt.query_map(
                        params![agent_id, PermissionProfile::WorktreeEdit.as_str()],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .and_then(Iterator::collect)
                })
                .map_err(|err| map_sqlite_err("list active editing runs for claim_item", &err))?;
            return Ok(match runs.len() {
                1 => {
                    let (project_slug, scope_key) = runs.into_iter().next().unwrap_or_default();
                    CallerClaimIdentity {
                        scope: Some(scope_key),
                        route_project: Some(project_slug),
                        session: claim_session.map(ToString::to_string),
                        ambiguous_dispatched: false,
                        active_edit_scopes: Vec::new(),
                    }
                }
                0 => CallerClaimIdentity {
                    scope: None,
                    route_project: None,
                    session: claim_session.map(ToString::to_string),
                    ambiguous_dispatched: false,
                    active_edit_scopes: Vec::new(),
                },
                _ => CallerClaimIdentity {
                    scope: None,
                    route_project: None,
                    session: claim_session.map(ToString::to_string),
                    ambiguous_dispatched: true,
                    active_edit_scopes: runs,
                },
            });
        }
    }

    Ok(CallerClaimIdentity {
        scope: claim_scope.map(ToString::to_string),
        route_project: claim_scope.map(|_| item_project.to_string()),
        session: claim_session.map(ToString::to_string),
        ambiguous_dispatched: false,
        active_edit_scopes: Vec::new(),
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClaimMatch {
    /// Caller belongs to a different session or scope than the live lease holder.
    Denied,
    /// Caller is allowed past the lease check without a positively matching session or scope
    /// (legacy untagged lease or takeover of a closed MCP session).
    Untagged,
    /// Caller positively matches the live lease's session key or project-scoped route.
    Confirmed,
}

fn claim_ownership(
    item_project: &str,
    existing_scope: Option<&str>,
    existing_session: Option<&str>,
    caller: &CallerClaimIdentity,
    stale_claim_session: Option<&str>,
) -> ClaimMatch {
    // Same non-null session key (e.g. `mcp:<sid>` or `route:<id>`) always identifies the exact
    // same lease holder, including cross-project claims where `claim_scope` is omitted.
    if let (Some(es), Some(cs)) = (existing_session, caller.session.as_deref())
        && es == cs
    {
        return ClaimMatch::Confirmed;
    }

    let existing_session_closed = existing_session
        .is_some_and(|sess| sess.starts_with("mcp:") && stale_claim_session == Some(sess));
    let same_session = match (existing_session, caller.session.as_deref()) {
        (Some(es), Some(cs)) => es == cs || existing_session_closed,
        (Some(_), None) => existing_session_closed,
        (None, _) => true,
    };
    let caller_matches_project = caller
        .route_project
        .as_deref()
        .is_none_or(|p| p.eq_ignore_ascii_case(item_project));

    match (existing_scope, caller.scope.as_deref()) {
        (Some(es), Some(cs)) => {
            if !caller_matches_project || es != cs {
                return ClaimMatch::Denied;
            }
            match (existing_session, caller.session.as_deref()) {
                (Some(esess), Some(csess))
                    if esess.starts_with("mcp:") && csess.starts_with("mcp:") =>
                {
                    if esess == csess || existing_session_closed {
                        ClaimMatch::Confirmed
                    } else {
                        ClaimMatch::Denied
                    }
                }
                _ => ClaimMatch::Confirmed,
            }
        }
        (Some(es), None) => {
            if !caller.ambiguous_dispatched {
                return ClaimMatch::Denied;
            }
            let scope_is_active = caller
                .active_edit_scopes
                .iter()
                .any(|(p, s)| p.eq_ignore_ascii_case(item_project) && s == es);
            if scope_is_active && same_session {
                ClaimMatch::Confirmed
            } else {
                ClaimMatch::Denied
            }
        }
        (None, Some(_) | None) => {
            if same_session {
                ClaimMatch::Untagged
            } else {
                ClaimMatch::Denied
            }
        }
    }
}

fn active_item_edit_run(
    conn: &Connection,
    project_slug: &str,
    item_id: &str,
) -> BridgeResult<Option<String>> {
    let scope = format!("item:{item_id}");
    conn.query_row(
        "SELECT d.agent_id
         FROM dispatch_runs d
         JOIN session_routes r ON r.id = d.route_id AND r.state = 'working'
         WHERE d.project_slug = ?1
           AND d.scope_key = ?2
           AND d.state IN ('claimed', 'running')
           AND d.permission_profile = ?3
           AND d.rowid = (SELECT MAX(latest.rowid) FROM dispatch_runs latest
                          WHERE latest.route_id = d.route_id)
         LIMIT 1",
        params![
            project_slug,
            scope,
            PermissionProfile::WorktreeEdit.as_str()
        ],
        |row| row.get(0),
    )
    .optional()
    .map_err(|err| map_sqlite_err("query active item editing run", &err))
}

fn holder_scope_label(
    conn: &Connection,
    item_project: &str,
    claim_scope: Option<&str>,
    claim_session: Option<&str>,
) -> BridgeResult<Option<String>> {
    if let Some(scope) = claim_scope.map(str::trim).filter(|s| !s.is_empty()) {
        return Ok(Some(scope.to_string()));
    }
    let Some(sess) = claim_session.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if sess.starts_with("mcp:") {
        return Ok(Some("another MCP session".to_string()));
    }
    if let Some(route_id) = sess.strip_prefix("route:") {
        let route: Option<(String, String)> = conn
            .query_row(
                "SELECT project_slug, scope_key FROM session_routes WHERE id = ?1",
                params![route_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(|err| map_sqlite_err("read route scope for already_claimed", &err))?;
        return Ok(Some(match route {
            Some((proj, scope)) if !proj.eq_ignore_ascii_case(item_project) => {
                format!("{proj}/{scope}")
            }
            Some((_, scope)) => scope,
            None => "another session".to_string(),
        }));
    }
    Ok(Some("another session".to_string()))
}

fn ensure_claim_allowed(
    tx: &Connection,
    item: &WorkItem,
    existing_session: Option<&str>,
    agent_id: &str,
    caller: &CallerClaimIdentity,
    input: &ClaimItem,
    now: jiff::Timestamp,
) -> BridgeResult<(bool, bool)> {
    if input.force {
        return Ok((false, false));
    }
    let mut lease_is_live = false;
    let mut same_holder = false;
    let mut confirmed_renewal = false;
    if let Some(ref holder) = item.assignee_id {
        lease_is_live = match item.lease_expires_at.as_deref() {
            Some(expires_at) => !is_expired(expires_at, now)?,
            None => true,
        };
        if lease_is_live {
            same_holder = holder.eq_ignore_ascii_case(agent_id);
            let ownership = if same_holder {
                claim_ownership(
                    &item.project_slug,
                    item.claim_scope.as_deref(),
                    existing_session,
                    caller,
                    input.stale_claim_session.as_deref(),
                )
            } else {
                ClaimMatch::Denied
            };
            if ownership == ClaimMatch::Denied {
                let expires_at = item
                    .lease_expires_at
                    .clone()
                    .unwrap_or_else(|| format_timestamp(now));
                let holder_scope = holder_scope_label(
                    tx,
                    &item.project_slug,
                    item.claim_scope.as_deref(),
                    same_holder.then_some(existing_session).flatten(),
                )?;
                return Err(BridgeError::AlreadyClaimed {
                    holder: holder.clone(),
                    expires_at,
                    holder_scope,
                });
            }
            confirmed_renewal = ownership == ClaimMatch::Confirmed;
        }
    }

    if !confirmed_renewal
        && let Some(active_agent) = active_item_edit_run(tx, &item.project_slug, &item.id)?
    {
        let item_scope = format!("item:{}", item.id);
        let caller_matches_item = caller
            .route_project
            .as_deref()
            .is_some_and(|p| p.eq_ignore_ascii_case(&item.project_slug))
            && caller.scope.as_deref() == Some(item_scope.as_str());
        let same_agent_ambiguous =
            caller.ambiguous_dispatched && active_agent.eq_ignore_ascii_case(agent_id);
        if !active_agent.eq_ignore_ascii_case(agent_id)
            || (!caller_matches_item && !same_agent_ambiguous)
        {
            return Err(BridgeError::Conflict(format!(
                "work item '{}' already has an active worktree_edit turn for {active_agent} in session {item_scope}",
                item.id
            )));
        }
    }

    Ok((lease_is_live, same_holder))
}

/// Atomically claims or renews a TTL lease on a work item inside a `BEGIN IMMEDIATE` transaction.
pub(crate) fn claim_item(conn: &mut Connection, input: ClaimItem) -> BridgeResult<WorkItem> {
    let item_id = require_non_empty("item_id", &input.item_id)?.to_string();
    let agent_id = require_non_empty("agent_id", &input.agent_id)?.to_string();
    let lease_secs = input.lease_secs.unwrap_or(DEFAULT_LEASE_SECS);

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin claim_item tx", &err))?;

    let mut item = fetch_item_by_id(&tx, &item_id)?
        .ok_or_else(|| BridgeError::NotFound(format!("work item '{item_id}'")))?;
    let existing_session = item_claim_session(&tx, &item.id)?;
    let caller = resolve_caller_claim_identity(
        &tx,
        &agent_id,
        &item.project_slug,
        input.claim_scope.as_deref(),
        input.claim_session.as_deref(),
        input.actor.as_ref(),
    )?;

    let now = now_utc();
    let now_str = format_timestamp(now);
    let (lease_is_live, same_holder) = ensure_claim_allowed(
        &tx,
        &item,
        existing_session.as_deref(),
        &agent_id,
        &caller,
        &input,
        now,
    )?;

    // Do not store a cross-project route's scope on `claim_scope`, since `claim_guards::work_of`
    // and wakeup checks match `claim_scope` within `item.project_slug`. The route's opaque
    // `claim_session` (`route:<id>`) still identifies and guards the lease across renewals.
    let caller_scope_in_item_project = caller.scope.filter(|_| {
        caller
            .route_project
            .as_deref()
            .is_none_or(|p| p.eq_ignore_ascii_case(&item.project_slug))
    });
    let next_claim_scope = if !input.force
        && lease_is_live
        && same_holder
        && caller_scope_in_item_project.is_none()
        && caller.ambiguous_dispatched
        && item.claim_scope.is_some()
    {
        item.claim_scope.clone()
    } else {
        caller_scope_in_item_project
    };
    let next_claim_session = caller.session;

    let lease_expires_at = rfc3339_after_secs_from(now, lease_secs)?;
    if matches!(item.status, ItemStatus::Backlog | ItemStatus::Ready) && !item.external_readonly {
        item.status = ItemStatus::InProgress;
    }
    item.assignee_id = Some(agent_id);
    item.claimed_at = Some(now_str.clone());
    item.lease_expires_at = Some(lease_expires_at);
    item.lease_note = input.note;
    item.claim_scope = next_claim_scope;
    item.updated_at = now_str;

    tx.execute(
        "UPDATE work_items
         SET status = ?1, assignee_id = ?2, claimed_at = ?3, lease_expires_at = ?4,
             lease_note = ?5, claim_scope = ?6, claim_session = ?7, updated_at = ?8
         WHERE id = ?9",
        params![
            item.status.as_str(),
            item.assignee_id,
            item.claimed_at,
            item.lease_expires_at,
            item.lease_note,
            item.claim_scope,
            next_claim_session,
            item.updated_at,
            item.id,
        ],
    )
    .map_err(|err| map_sqlite_err("update claimed work item", &err))?;

    tx.commit()
        .map_err(|err| map_sqlite_err("commit claim_item tx", &err))?;
    Ok(item)
}

/// Atomically releases a claim lease on a work item and optionally transitions its status
/// (posting `[Auto-Completed]` / `[Unblocked]` system messages when that transition resolves the
/// item or completes its parent).
pub(crate) fn release_item(
    conn: &mut Connection,
    input: &ReleaseItem,
) -> BridgeResult<ItemMutationOutcome> {
    let item_id = require_non_empty("item_id", &input.item_id)?.to_string();
    let agent_id = require_non_empty("agent_id", &input.agent_id)?.to_string();

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin release_item tx", &err))?;

    let mut item = fetch_item_by_id(&tx, &item_id)?
        .ok_or_else(|| BridgeError::NotFound(format!("work item '{item_id}'")))?;

    if item.external_readonly && input.next_status.is_some() {
        return Err(BridgeError::Conflict(format!(
            "work item '{item_id}' is external_readonly and its status cannot be changed on release"
        )));
    }
    reject_forged_pr_merge(
        item.pr_number,
        item.pr_state,
        input.next_status,
        None,
        false,
    )?;

    let now = now_utc();
    if let Some(ref holder) = item.assignee_id
        && !input.force
    {
        let lease_live = match item.lease_expires_at.as_deref() {
            Some(expires_at) => !is_expired(expires_at, now)?,
            None => true,
        };
        if lease_live {
            if !holder.eq_ignore_ascii_case(&agent_id) {
                return Err(BridgeError::Forbidden);
            }
            if input.actor.is_some() || input.claim_session.is_some() {
                let existing_session = item_claim_session(&tx, &item.id)?;
                let caller = resolve_caller_claim_identity(
                    &tx,
                    &agent_id,
                    &item.project_slug,
                    None,
                    input.claim_session.as_deref(),
                    input.actor.as_ref(),
                )?;
                let ownership = claim_ownership(
                    &item.project_slug,
                    item.claim_scope.as_deref(),
                    existing_session.as_deref(),
                    &caller,
                    input.stale_claim_session.as_deref(),
                );
                if ownership == ClaimMatch::Denied {
                    return Err(BridgeError::Forbidden);
                }
            }
        }
    }

    let previous_status = item.status;
    clear_claim_lease_fields(&mut item);
    if let Some(next_status) = input.next_status {
        item.status = next_status;
    }
    let base_now = format_timestamp(now);
    item.updated_at = if item.status == ItemStatus::Ready {
        crate::work_queue::bump_past_closed_handouts(&tx, &item.id, base_now)?
    } else {
        base_now
    };

    tx.execute(
        "UPDATE work_items
         SET status = ?1, assignee_id = NULL, claimed_at = NULL, lease_expires_at = NULL,
             lease_note = NULL, claim_scope = NULL, claim_session = NULL, updated_at = ?2
         WHERE id = ?3",
        params![item.status.as_str(), item.updated_at, item.id],
    )
    .map_err(|err| map_sqlite_err("update released work item", &err))?;

    let mut wakeups = Vec::new();
    let mut auto_completed = Vec::new();
    if just_resolved(previous_status, item.status) {
        let actor = actor_origin(&tx, input.actor.as_ref())?;
        let (unblocked, wake_msgs) = wake_unblocked_dependents(&tx, &item, actor.as_ref())?;
        auto_completed.extend(unblocked);
        wakeups.extend(wake_msgs);
        if let Some(ref pid) = item.parent_id {
            let (completed_items, parent_msgs) =
                maybe_auto_complete_parent(&tx, pid, &item, actor.as_ref())?;
            auto_completed.extend(completed_items);
            wakeups.extend(parent_msgs);
        }
    }

    let cancelled_approvals =
        reconcile_approvals_if_terminal_pr(&tx, &item, previous_status, item.pr_state)?;

    tx.commit()
        .map_err(|err| map_sqlite_err("commit release_item tx", &err))?;
    Ok(ItemMutationOutcome {
        item,
        auto_completed,
        wakeups,
        checks_changed: None,
        cancelled_approvals,
    })
}
