//! Applies an export of a project's task files to its work items and milestones.
//!
//! The whole export is one transaction, so a refused one changes nothing. Only rows that differ are
//! written, so applying the same export again changes nothing either.

use std::collections::{BTreeMap, BTreeSet};

use bridge_core::{
    ApplyTaskExport, BridgeError, BridgeResult, CreateItem, DroppedBlocker,
    EXTERNAL_ID_TITLE_SEPARATOR, ExportedMilestone, ExportedTask, ItemKind, ItemStatus,
    MilestoneStatus, SYSTEM_AUTHOR_ID, TaskSyncReport, TaskSyncState, WorkItem, is_expired,
    now_rfc3339, now_utc, synced_status,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use uuid::Uuid;

use crate::helpers::{decode_json, encode_json, map_sqlite_err, require_non_empty};
use crate::items::{
    ITEM_COLUMNS, MAX_BLOCKERS_PER_ITEM, fetch_item_by_id, insert_item, maybe_auto_complete_parent,
    row_to_item, validate_blocked_by,
};
use crate::messages::PostedMessageOutcome;
use crate::milestones::MAX_MILESTONES_PER_PROJECT;
use crate::wakeups::{
    all_blockers_resolved, dependents_of, just_resolved, resolves_blockers, wake_dependent,
};

/// An item waiting on tasks this export finished.
struct Waiting {
    /// One of the finished ones, to name in the ping.
    blocker: WorkItem,
    finished: Vec<String>,
}

/// An applied export, with what the hub has to broadcast about it.
pub(crate) struct TaskSyncOutcome {
    pub(crate) report: TaskSyncReport,
    /// Every item that changed, as it is now.
    pub(crate) items: Vec<WorkItem>,
    pub(crate) milestone_ids: BTreeSet<String>,
    pub(crate) wakeups: Vec<PostedMessageOutcome>,
}

pub(crate) fn get_state(
    conn: &Connection,
    project_slug: &str,
) -> BridgeResult<Option<TaskSyncState>> {
    let row = conn
        .query_row(
            "SELECT project_slug, commit_sha, synced_at, report_json, last_error, last_error_at
             FROM task_sync_state WHERE project_slug = ?1",
            params![project_slug.trim()],
            |row| {
                Ok((
                    TaskSyncState {
                        project_slug: row.get(0)?,
                        commit: row.get(1)?,
                        synced_at: row.get(2)?,
                        report: None,
                        last_error: row.get(4)?,
                        last_error_at: row.get(5)?,
                    },
                    row.get::<_, Option<String>>(3)?,
                ))
            },
        )
        .optional()
        .map_err(|err| map_sqlite_err("query task_sync_state", &err))?;
    let Some((mut state, report)) = row else {
        return Ok(None);
    };
    state.report = report
        .map(|raw| decode_json("task_sync_state.report_json", &raw))
        .transpose()?;
    Ok(Some(state))
}

pub(crate) fn record_error(
    conn: &Connection,
    project_slug: &str,
    message: &str,
) -> BridgeResult<()> {
    let project_slug = require_non_empty("project_slug", project_slug)?;
    conn.execute(
        "INSERT INTO task_sync_state (project_slug, last_error, last_error_at) VALUES (?1, ?2, ?3)
         ON CONFLICT (project_slug) DO UPDATE
         SET last_error = excluded.last_error, last_error_at = excluded.last_error_at",
        params![project_slug, message, now_rfc3339()],
    )
    .map_err(|err| map_sqlite_err("record task sync error", &err))?;
    Ok(())
}

pub(crate) fn reset_commit(conn: &Connection, project_slug: &str) -> BridgeResult<()> {
    let project_slug = require_non_empty("project_slug", project_slug)?;
    conn.execute(
        "UPDATE task_sync_state SET commit_sha = NULL WHERE project_slug = ?1",
        params![project_slug],
    )
    .map_err(|err| map_sqlite_err("reset task sync commit", &err))?;
    Ok(())
}

fn save_state(
    tx: &Connection,
    project_slug: &str,
    report: &TaskSyncReport,
    now: &str,
) -> BridgeResult<()> {
    tx.execute(
        "INSERT INTO task_sync_state (project_slug, commit_sha, synced_at, report_json)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (project_slug) DO UPDATE
         SET commit_sha = excluded.commit_sha, synced_at = excluded.synced_at,
             report_json = excluded.report_json, last_error = NULL, last_error_at = NULL",
        params![
            project_slug,
            report.commit,
            now,
            encode_json("task_sync_state.report_json", report)?
        ],
    )
    .map_err(|err| map_sqlite_err("save task sync state", &err))?;
    Ok(())
}

pub(crate) fn apply(
    conn: &mut Connection,
    input: &ApplyTaskExport,
) -> BridgeResult<TaskSyncOutcome> {
    let project_slug = require_non_empty("project_slug", &input.project_slug)?;
    input.export.validate()?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin apply_task_export tx", &err))?;
    let project_exists: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM projects WHERE slug = ?1)",
            params![project_slug],
            |row| row.get(0),
        )
        .map_err(|err| map_sqlite_err("check task sync project", &err))?;
    if !project_exists {
        return Err(BridgeError::NotFound(format!("project '{project_slug}'")));
    }
    if get_state(&tx, project_slug)?.and_then(|s| s.commit) != input.expected_commit {
        return Err(BridgeError::Conflict(
            "another task sync finished while this one was running".to_string(),
        ));
    }

    let mut sync = Sync {
        tx: &tx,
        project_slug,
        now: now_rfc3339(),
        items: load_items(&tx, project_slug)?,
        milestones: BTreeMap::new(),
        created: BTreeSet::new(),
        updated: BTreeSet::new(),
        touched: BTreeSet::new(),
        milestone_ids: BTreeSet::new(),
        wakeups: Vec::new(),
        report: TaskSyncReport {
            commit: input.export.commit.to_ascii_lowercase(),
            ..TaskSyncReport::default()
        },
    };
    sync.apply_milestones(&input.export.milestones)?;
    let resolved = sync.apply_tasks(&input.export.items)?;
    // Found before the blockers change: the export only lists open ones, so afterwards nothing
    // would connect a finished task to those waiting on it. Woken after, so that a blocker added
    // by this export counts.
    let waiting = sync.waiting_on(&resolved)?;
    sync.apply_blockers(&input.export.items)?;
    sync.wake(waiting, &input.export.items)?;
    sync.complete_parents(&resolved)?;
    sync.note_missing(&input.export.items);

    let Sync {
        now,
        created,
        updated,
        touched,
        milestone_ids,
        wakeups,
        mut report,
        ..
    } = sync;
    report.created = created.len();
    report.updated = updated.len();
    report.unchanged =
        input.export.items.len() - report.created - report.updated - report.not_created;
    save_state(&tx, project_slug, &report, &now)?;
    let mut items = Vec::new();
    for id in created.iter().chain(&updated).chain(&touched) {
        items.extend(fetch_item_by_id(&tx, id)?);
    }
    tx.commit()
        .map_err(|err| map_sqlite_err("commit apply_task_export tx", &err))?;
    Ok(TaskSyncOutcome {
        report,
        items,
        milestone_ids,
        wakeups,
    })
}

/// The project's items by external ID. Pull request items carry one of their own (`GH-12`), which
/// is never a task's.
fn load_items(
    tx: &Connection,
    project_slug: &str,
) -> BridgeResult<BTreeMap<String, Vec<WorkItem>>> {
    let sql = format!(
        "SELECT {ITEM_COLUMNS} FROM work_items
         WHERE project_slug = ?1 AND external_id IS NOT NULL AND kind != ?2
         ORDER BY created_at ASC, id ASC"
    );
    let mut stmt = tx
        .prepare(&sql)
        .map_err(|err| map_sqlite_err("prepare task sync items", &err))?;
    let rows = stmt
        .query_map(params![project_slug, ItemKind::Pr.as_str()], |row| {
            Ok(row_to_item(row))
        })
        .map_err(|err| map_sqlite_err("query task sync items", &err))?;
    let mut items: BTreeMap<String, Vec<WorkItem>> = BTreeMap::new();
    for row in rows {
        let item = row.map_err(|err| map_sqlite_err("read task sync item", &err))??;
        if let Some(external_id) = item.external_id.clone() {
            items.entry(external_id).or_default().push(item);
        }
    }
    Ok(items)
}

struct Sync<'a> {
    tx: &'a Connection,
    project_slug: &'a str,
    now: String,
    items: BTreeMap<String, Vec<WorkItem>>,
    /// Bridge's milestone IDs by external ID.
    milestones: BTreeMap<String, String>,
    created: BTreeSet<String>,
    updated: BTreeSet<String>,
    /// Other items that changed because a task was finished.
    touched: BTreeSet<String>,
    milestone_ids: BTreeSet<String>,
    wakeups: Vec<PostedMessageOutcome>,
    report: TaskSyncReport,
}

impl Sync<'_> {
    /// The one item with this external ID. External IDs aren't unique in the schema, and guessing
    /// which of two items a task means could overwrite the wrong one.
    fn item(&self, external_id: &str) -> BridgeResult<Option<&WorkItem>> {
        match self.items.get(external_id).map(Vec::as_slice) {
            None | Some([]) => Ok(None),
            Some([item]) => Ok(Some(item)),
            Some([first, second, ..]) => Err(BridgeError::Conflict(format!(
                "work items '{}' and '{}' both have the external ID '{external_id}'",
                first.id, second.id
            ))),
        }
    }

    fn apply_milestones(&mut self, exported: &[ExportedMilestone]) -> BridgeResult<()> {
        for milestone in exported {
            let id = match self.find_milestone(milestone)? {
                Some((id, unchanged)) => {
                    if !unchanged {
                        self.tx
                            .execute(
                                "UPDATE milestones SET external_id = ?1, title = ?2, sort_order = ?3,
                                     updated_at = ?4
                                 WHERE id = ?5",
                                params![
                                    milestone.external_id,
                                    milestone.title,
                                    milestone.sort_order,
                                    self.now,
                                    id
                                ],
                            )
                            .map_err(|err| map_sqlite_err("update synced milestone", &err))?;
                        self.report.milestones_updated += 1;
                        self.milestone_ids.insert(id.clone());
                    }
                    id
                }
                None => self.create_milestone(milestone)?,
            };
            self.milestones.insert(milestone.external_id.clone(), id);
        }
        Ok(())
    }

    /// The milestone mirroring `exported`, and whether it is up to date. One made by hand is
    /// adopted if its title starts with the external ID.
    fn find_milestone(&self, exported: &ExportedMilestone) -> BridgeResult<Option<(String, bool)>> {
        let mut stmt = self
            .tx
            .prepare(
                "SELECT id, title, sort_order, external_id FROM milestones
                 WHERE project_slug = ?1 AND (external_id = ?2 OR external_id IS NULL)",
            )
            .map_err(|err| map_sqlite_err("prepare synced milestone", &err))?;
        let rows: Vec<(String, String, i64, Option<String>)> = stmt
            .query_map(params![self.project_slug, exported.external_id], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .and_then(Iterator::collect)
            .map_err(|err| map_sqlite_err("query synced milestone", &err))?;
        if let Some((id, title, sort_order, _)) = rows.iter().find(|row| row.3.is_some()) {
            let unchanged = *title == exported.title && *sort_order == exported.sort_order;
            return Ok(Some((id.clone(), unchanged)));
        }
        let prefix = format!("{}{EXTERNAL_ID_TITLE_SEPARATOR}", exported.external_id);
        let mut adoptable = rows.iter().filter(|row| row.1.starts_with(&prefix));
        match (adoptable.next(), adoptable.next()) {
            (Some(first), Some(second)) => Err(BridgeError::Conflict(format!(
                "milestones '{}' and '{}' could both be {}",
                first.0, second.0, exported.external_id
            ))),
            (first, _) => Ok(first.map(|row| (row.0.clone(), false))),
        }
    }

    fn create_milestone(&mut self, exported: &ExportedMilestone) -> BridgeResult<String> {
        let existing: i64 = self
            .tx
            .query_row(
                "SELECT COUNT(*) FROM milestones WHERE project_slug = ?1",
                params![self.project_slug],
                |row| row.get(0),
            )
            .map_err(|err| map_sqlite_err("count project milestones", &err))?;
        if existing >= MAX_MILESTONES_PER_PROJECT {
            return Err(BridgeError::InvalidInput(format!(
                "project '{}' already has {MAX_MILESTONES_PER_PROJECT} milestones",
                self.project_slug
            )));
        }
        let id = Uuid::new_v4().to_string();
        self.tx
            .execute(
                "INSERT INTO milestones (
                    id, project_slug, title, status, sort_order, created_by, created_at,
                    updated_at, external_id
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7, ?8)",
                params![
                    id,
                    self.project_slug,
                    exported.title,
                    MilestoneStatus::default().as_str(),
                    exported.sort_order,
                    SYSTEM_AUTHOR_ID,
                    self.now,
                    exported.external_id,
                ],
            )
            .map_err(|err| map_sqlite_err("insert synced milestone", &err))?;
        self.report.milestones_created += 1;
        self.milestone_ids.insert(id.clone());
        Ok(id)
    }

    /// Writes everything but the blockers, which may name tasks further down the list. Returns the
    /// items this finished.
    fn apply_tasks(&mut self, tasks: &[ExportedTask]) -> BridgeResult<Vec<WorkItem>> {
        let mut resolved = Vec::new();
        for task in tasks {
            let milestone_id = task
                .milestone
                .as_ref()
                .and_then(|m| self.milestones.get(m))
                .cloned();
            let Some(current) = self.item(&task.external_id)?.cloned() else {
                if task.create {
                    self.create_task(task, milestone_id)?;
                } else {
                    self.report.not_created += 1;
                }
                continue;
            };
            let next = WorkItem {
                title: task.title.trim().to_string(),
                kind: task.kind,
                status: synced_status(&current, task.status, has_live_claim(&current)?),
                priority: task.priority,
                milestone_id,
                external_readonly: true,
                ..current.clone()
            };
            if next == current {
                continue;
            }
            self.tx
                .execute(
                    "UPDATE work_items
                     SET title = ?1, kind = ?2, status = ?3, priority = ?4, milestone_id = ?5,
                         external_readonly = 1, updated_at = ?6
                     WHERE id = ?7",
                    params![
                        next.title,
                        next.kind.as_str(),
                        next.status.as_str(),
                        next.priority.as_str(),
                        next.milestone_id,
                        self.now,
                        next.id,
                    ],
                )
                .map_err(|err| map_sqlite_err("update synced work item", &err))?;
            self.updated.insert(next.id.clone());
            self.milestone_ids.extend(current.milestone_id);
            self.milestone_ids.extend(next.milestone_id.clone());
            if just_resolved(current.status, next.status) {
                resolved.push(next.clone());
            }
            self.items.insert(task.external_id.clone(), vec![next]);
        }
        Ok(resolved)
    }

    fn create_task(
        &mut self,
        task: &ExportedTask,
        milestone_id: Option<String>,
    ) -> BridgeResult<()> {
        let item = insert_item(
            self.tx,
            CreateItem {
                project_slug: self.project_slug.to_string(),
                external_id: Some(task.external_id.clone()),
                title: task.title.clone(),
                kind: task.kind,
                status: Some(task.status),
                priority: task.priority,
                description: task.initial_description(),
                author_id: SYSTEM_AUTHOR_ID.to_string(),
                author_model: None,
                pr_number: None,
                pr_url: None,
                branch: None,
                head_sha: None,
                checks_status: None,
                is_draft: false,
                is_fork: false,
                parent_id: None,
                blocked_by: Vec::new(),
                acceptance_criteria: Vec::new(),
                external_readonly: true,
                needs_human: false,
                milestone_id,
                from_github_sync: false,
                allow_checks_event: false,
            },
        )?;
        self.created.insert(item.id.clone());
        self.milestone_ids.extend(item.milestone_id.clone());
        self.items.insert(task.external_id.clone(), vec![item]);
        Ok(())
    }

    /// The items blocked by any of `resolved`, once each however many of those they waited on.
    fn waiting_on(&self, resolved: &[WorkItem]) -> BridgeResult<BTreeMap<String, Waiting>> {
        let mut waiting: BTreeMap<String, Waiting> = BTreeMap::new();
        for blocker in resolved {
            for dependent in dependents_of(self.tx, blocker)? {
                waiting
                    .entry(dependent.id)
                    .or_insert_with(|| Waiting {
                        blocker: blocker.clone(),
                        finished: Vec::new(),
                    })
                    .finished
                    .push(blocker.id.clone());
            }
        }
        Ok(waiting)
    }

    /// Pings whoever now has nothing left to wait for.
    fn wake(
        &mut self,
        waiting: BTreeMap<String, Waiting>,
        tasks: &[ExportedTask],
    ) -> BridgeResult<()> {
        // A file can say its task still waits on something Bridge has no item for.
        let held: BTreeSet<&str> = tasks
            .iter()
            .filter(|task| task.status == ItemStatus::Blocked || !task.blocked_by.is_empty())
            .map(|task| task.external_id.as_str())
            .collect();
        for (id, Waiting { blocker, finished }) in waiting {
            let Some(dependent) = fetch_item_by_id(self.tx, &id)? else {
                continue;
            };
            // Its milestone may no longer count it as blocked.
            self.milestone_ids.extend(dependent.milestone_id.clone());
            let held_by_its_file = dependent.external_readonly
                && dependent
                    .external_id
                    .as_deref()
                    .is_some_and(|external_id| held.contains(external_id));
            if held_by_its_file
                || resolves_blockers(dependent.status)
                || !all_blockers_resolved(self.tx, &dependent)?
            {
                continue;
            }
            // What it was waiting on: what it still lists, and what this export took off the list.
            let blockers = dependent
                .blocked_by
                .iter()
                .chain(&finished)
                .collect::<BTreeSet<_>>()
                .len();
            let (unblocked, wakeup) = wake_dependent(self.tx, dependent, &blocker, blockers, None)?;
            if let Some(item) = unblocked {
                self.note_touched(item.id);
            }
            self.wakeups.extend(wakeup);
        }
        Ok(())
    }

    /// Finishes the parents whose last open subtask this export finished.
    fn complete_parents(&mut self, resolved: &[WorkItem]) -> BridgeResult<()> {
        for item in resolved {
            let Some(parent_id) = item.parent_id.as_deref() else {
                continue;
            };
            let (changed, wakeups) = maybe_auto_complete_parent(self.tx, parent_id, item, None)?;
            for other in changed {
                self.milestone_ids.extend(other.milestone_id);
                self.note_touched(other.id);
            }
            self.wakeups.extend(wakeups);
        }
        Ok(())
    }

    fn note_touched(&mut self, id: String) {
        if !self.updated.contains(&id) {
            self.touched.insert(id);
        }
    }

    fn apply_blockers(&mut self, tasks: &[ExportedTask]) -> BridgeResult<()> {
        let mut changed: Vec<(String, Vec<String>)> = Vec::new();
        for task in tasks {
            let Some(item) = self.item(&task.external_id)?.cloned() else {
                continue;
            };
            let mut blockers: Vec<String> = Vec::new();
            for name in &task.blocked_by {
                match self.item(name)? {
                    Some(blocker) if blockers.contains(&blocker.id) => {}
                    Some(blocker) if blockers.len() < MAX_BLOCKERS_PER_ITEM => {
                        blockers.push(blocker.id.clone());
                    }
                    _ => self.report.dropped_blockers.push(DroppedBlocker {
                        task: task.external_id.clone(),
                        blocker: name.clone(),
                    }),
                }
            }
            if item.blocked_by != blockers {
                // Milestones count their blocked items.
                self.milestone_ids.extend(item.milestone_id);
                changed.push((item.id, blockers));
            }
        }
        // Cleared first, so that turning A→B into B→A doesn't look like a cycle halfway through.
        for (id, _) in &changed {
            self.write_blockers(id, &[])?;
        }
        for (id, blockers) in changed {
            let blockers = validate_blocked_by(self.tx, Some(&id), self.project_slug, &blockers)?;
            self.write_blockers(&id, &blockers)?;
            if !self.created.contains(&id) {
                self.updated.insert(id);
            }
        }
        Ok(())
    }

    fn write_blockers(&self, item_id: &str, blockers: &[String]) -> BridgeResult<()> {
        self.tx
            .execute(
                "UPDATE work_items SET blocked_by_json = ?1, updated_at = ?2 WHERE id = ?3",
                params![
                    encode_json("work_items.blocked_by_json", &blockers)?,
                    self.now,
                    item_id
                ],
            )
            .map_err(|err| map_sqlite_err("update synced blockers", &err))?;
        Ok(())
    }

    fn note_missing(&mut self, tasks: &[ExportedTask]) {
        let exported: BTreeSet<&str> = tasks.iter().map(|t| t.external_id.as_str()).collect();
        self.report.missing = self
            .items
            .iter()
            .filter(|(id, items)| {
                !exported.contains(id.as_str())
                    && items
                        .iter()
                        .any(|item| item.external_readonly && !resolves_blockers(item.status))
            })
            .map(|(id, _)| id.clone())
            .collect();
    }
}

fn has_live_claim(item: &WorkItem) -> BridgeResult<bool> {
    if item.assignee_id.is_none() {
        return Ok(false);
    }
    item.lease_expires_at
        .as_deref()
        .map_or(Ok(true), |expires_at| {
            is_expired(expires_at, now_utc()).map(|expired| !expired)
        })
}
