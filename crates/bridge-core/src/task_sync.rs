//! One-way sync of a project's work items from its task files.
//!
//! A command in the project's repository prints the tasks as JSON ([`TASK_EXPORT_FORMAT`]) and the
//! hub applies them. The files are the source of truth for a task's title, kind, status, priority,
//! milestone and blockers. Everything that happens in Bridge (claims, messages, reviews, the
//! linked pull request) stays Bridge's.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::error::{BridgeError, BridgeResult};
use crate::types::{ItemKind, ItemStatus, Priority, WorkItem};
use crate::verify::{VerifySuite, is_full_commit_sha, normalize_verify_suites};

/// The only export format the hub accepts.
pub const TASK_EXPORT_FORMAT: &str = "bridge-tasks/1";

/// Separates a task's or milestone's external ID from the rest of its title, as in `M1 — First run`.
pub const EXTERNAL_ID_TITLE_SEPARATOR: &str = " \u{2014} ";

/// Time the export command may run when the project doesn't say, in seconds.
pub const DEFAULT_TASK_SYNC_TIMEOUT_SECS: u64 = 300;

/// The name the export command goes by where it is checked like a verification suite.
const SUITE_NAME: &str = "task-sync";

/// The export command of one project. Like a verification suite, only the hub owner can set it,
/// and it is never read from the repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskSyncConfig {
    /// Program and arguments, run without a shell from the root of a checkout of the default
    /// branch. It prints a [`TASK_EXPORT_FORMAT`] export on stdout.
    pub command: Vec<String>,
    /// Timeout in seconds (default 300, max 3600).
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    /// Extra environment variables. The hub's own environment is not inherited.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

impl TaskSyncConfig {
    /// Checks the command, timeout and environment against the limits verification suites have.
    ///
    /// # Errors
    /// Returns [`BridgeError::InvalidInput`] naming the first thing wrong with it.
    pub fn validate(&self) -> BridgeResult<()> {
        match normalize_verify_suites(vec![self.as_suite()]) {
            Ok(_) => Ok(()),
            Err(BridgeError::InvalidInput(message)) => Err(BridgeError::InvalidInput(
                message.replace(&format!("suite {SUITE_NAME:?}"), "task_sync"),
            )),
            Err(err) => Err(err),
        }
    }

    /// The command as a suite, so the hub runs it under the same rules.
    #[must_use]
    pub fn as_suite(&self) -> VerifySuite {
        VerifySuite {
            name: SUITE_NAME.to_string(),
            command: self.command.clone(),
            timeout_secs: Some(self.timeout_secs.unwrap_or(DEFAULT_TASK_SYNC_TIMEOUT_SECS)),
            required: false,
            env: self.env.clone(),
            link_paths: Vec::new(),
            paths: Vec::new(),
            npm_dirs: Vec::new(),
        }
    }
}

/// How one project's sync stands, as the app shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskSyncStatus {
    /// Whether the project has an export command.
    pub configured: bool,
    /// Whether an export is being run or applied right now.
    pub running: bool,
    /// `None` before the first attempt.
    pub state: Option<TaskSyncState>,
}

/// Everything one run of the export command printed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskExport {
    pub format: String,
    /// The commit the task files were read at.
    pub commit: String,
    #[serde(default)]
    pub milestones: Vec<ExportedMilestone>,
    pub items: Vec<ExportedTask>,
}

impl TaskExport {
    /// Checks that the export is in [`TASK_EXPORT_FORMAT`] and doesn't contradict itself.
    ///
    /// # Errors
    /// Returns [`BridgeError::InvalidInput`] naming the first thing wrong with it.
    pub fn validate(&self) -> BridgeResult<()> {
        check_format(&self.format)?;
        if !is_full_commit_sha(&self.commit) {
            return Err(invalid(&format!(
                "'{}' is not a full commit SHA",
                self.commit
            )));
        }
        let mut milestones = BTreeSet::new();
        for milestone in &self.milestones {
            check_named("milestone", &milestone.external_id, &milestone.title)?;
            if !milestones.insert(milestone.external_id.as_str()) {
                return Err(invalid(&format!(
                    "milestone {} is listed twice",
                    milestone.external_id
                )));
            }
        }
        let mut tasks = BTreeSet::new();
        for task in &self.items {
            let id = task.external_id.as_str();
            check_named("task", id, &task.title)?;
            if !tasks.insert(id) {
                return Err(invalid(&format!("task {id} is listed twice")));
            }
            if !matches!(task.kind, ItemKind::Task | ItemKind::Bug | ItemKind::Design) {
                return Err(invalid(&format!(
                    "task {id} has the kind '{}'",
                    task.kind.as_str()
                )));
            }
            // Review and merge states come from the pull request, never from a file.
            if !matches!(
                task.status,
                ItemStatus::Backlog
                    | ItemStatus::Ready
                    | ItemStatus::InProgress
                    | ItemStatus::Blocked
                    | ItemStatus::Closed
            ) {
                return Err(invalid(&format!(
                    "task {id} has the status '{}'",
                    task.status.as_str()
                )));
            }
            if let Some(milestone) = task.milestone.as_deref()
                && !milestones.contains(milestone)
            {
                return Err(invalid(&format!(
                    "task {id} is in milestone {milestone}, which is not listed"
                )));
            }
            if task.blocked_by.iter().any(|blocker| blocker == id) {
                return Err(invalid(&format!("task {id} blocks itself")));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportedMilestone {
    pub external_id: String,
    pub title: String,
    pub sort_order: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportedTask {
    pub external_id: String,
    pub title: String,
    pub kind: ItemKind,
    pub status: ItemStatus,
    pub priority: Priority,
    /// External ID of the milestone. `None` takes the task off its milestone.
    #[serde(default)]
    pub milestone: Option<String>,
    /// External IDs of the blockers that are still open.
    #[serde(default)]
    pub blocked_by: Vec<String>,
    /// Pull requests the task file names. For information only: tasks can share one.
    #[serde(default)]
    pub prs: Vec<u64>,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default, rename = "type")]
    pub task_type: Option<String>,
    #[serde(default)]
    pub subsystem: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    /// Whether to create the task when Bridge doesn't have it.
    pub create: bool,
}

impl ExportedTask {
    /// The description a newly created item starts with. The sync never touches it afterwards.
    #[must_use]
    pub fn initial_description(&self) -> String {
        let mut lines = Vec::new();
        if let Some(path) = self.path.as_deref().filter(|p| !p.trim().is_empty()) {
            lines.push(format!("Task file: `{path}`"));
        }
        if let Some(kind) = self.task_type.as_deref().filter(|t| !t.trim().is_empty()) {
            lines.push(format!("Type: {kind}"));
        }
        if let Some(subsystem) = self.subsystem.as_deref().filter(|s| !s.trim().is_empty()) {
            lines.push(format!("Subsystem: {subsystem}"));
        }
        if !self.tags.is_empty() {
            lines.push(format!("Tags: {}", self.tags.join(", ")));
        }
        lines.join("\n\n")
    }
}

/// Parses and validates what the export command printed.
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] when the text isn't an export in [`TASK_EXPORT_FORMAT`],
/// or contradicts itself.
pub fn parse_task_export(raw: &str) -> BridgeResult<TaskExport> {
    #[derive(Deserialize)]
    struct Header {
        format: String,
    }
    // Checked first, so a newer format is reported as such and not as a missing field.
    let header: Header = serde_json::from_str(raw)
        .map_err(|err| invalid(&format!("the output is not a task export: {err}")))?;
    check_format(&header.format)?;
    let export: TaskExport = serde_json::from_str(raw).map_err(|err| invalid(&err.to_string()))?;
    export.validate()?;
    Ok(export)
}

fn invalid(message: &str) -> BridgeError {
    BridgeError::InvalidInput(format!("task export: {message}"))
}

fn check_format(format: &str) -> BridgeResult<()> {
    if format == TASK_EXPORT_FORMAT {
        return Ok(());
    }
    Err(invalid(&format!(
        "unknown format '{format}'; this hub reads '{TASK_EXPORT_FORMAT}'"
    )))
}

fn check_named(what: &str, external_id: &str, title: &str) -> BridgeResult<()> {
    if external_id.is_empty() || external_id.trim() != external_id {
        return Err(invalid(&format!("a {what} has the ID '{external_id}'")));
    }
    if title.trim().is_empty() {
        return Err(invalid(&format!("{what} {external_id} has no title")));
    }
    Ok(())
}

/// The status a synced item takes, given what its task file says.
///
/// The file wins, except where Bridge knows something the default branch can't yet:
/// - an item in review keeps its status while it has a pull request, unless the file closed it.
///   GitHub sync moves it on when the pull request ends;
/// - an item in progress under a live claim isn't put back in the queue;
/// - `merged` already says everything `closed` would.
#[must_use]
pub fn synced_status(current: &WorkItem, exported: ItemStatus, claimed: bool) -> ItemStatus {
    let keep = match current.status {
        ItemStatus::Merged => exported == ItemStatus::Closed,
        ItemStatus::InReview | ItemStatus::ChangesRequested | ItemStatus::Approved => {
            exported == ItemStatus::InProgress
                || (current.pr_number.is_some() && exported != ItemStatus::Closed)
        }
        ItemStatus::InProgress => {
            claimed && matches!(exported, ItemStatus::Backlog | ItemStatus::Ready)
        }
        _ => false,
    };
    if keep { current.status } else { exported }
}

/// One export to apply to a project.
#[derive(Debug, Clone)]
pub struct ApplyTaskExport {
    pub project_slug: String,
    pub export: TaskExport,
    /// The last synced commit the caller compared the export's commit with. The export is refused
    /// if another sync has finished since.
    pub expected_commit: Option<String>,
}

/// A blocker in the task files that couldn't be recorded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DroppedBlocker {
    pub task: String,
    pub blocker: String,
}

/// What applying an export changed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskSyncReport {
    pub commit: String,
    pub created: usize,
    pub updated: usize,
    pub unchanged: usize,
    pub milestones_created: usize,
    pub milestones_updated: usize,
    /// Tasks Bridge doesn't have and the export said not to create.
    pub not_created: usize,
    /// Open synced items the task files no longer mention. They are left as they are.
    pub missing: Vec<String>,
    /// Blockers with no item in Bridge, or past the limit for one item.
    pub dropped_blockers: Vec<DroppedBlocker>,
}

/// How the sync of one project stands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskSyncState {
    pub project_slug: String,
    /// The last commit applied successfully.
    pub commit: Option<String>,
    pub synced_at: Option<String>,
    pub report: Option<TaskSyncReport>,
    /// Why the latest attempt failed. Cleared by the next success.
    pub last_error: Option<String>,
    pub last_error_at: Option<String>,
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    const SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    fn export() -> Value {
        json!({
            "format": "bridge-tasks/1",
            "commit": SHA,
            "milestones": [{ "external_id": "M1", "title": "M1 — First run", "sort_order": 1 }],
            "items": [{
                "external_id": "P4.3", "title": "P4.3 — Some title", "kind": "task",
                "status": "blocked", "priority": "P1", "milestone": "M1",
                "blocked_by": ["P4.2"], "prs": [41, 44],
                "path": "docs/tasks/p4/P4.3-slug.md", "type": "feature",
                "subsystem": null, "tags": ["latency"], "create": true
            }]
        })
    }

    fn rejects(change: impl FnOnce(&mut Value), expected: &str) {
        let mut raw = export();
        change(&mut raw);
        let err = parse_task_export(&raw.to_string()).expect_err("export should be refused");
        assert!(err.to_string().contains(expected), "{err}");
    }

    #[test]
    fn parses_an_export() {
        let parsed = parse_task_export(&export().to_string()).unwrap();
        let task = &parsed.items[0];
        assert_eq!(task.kind, ItemKind::Task);
        assert_eq!(task.status, ItemStatus::Blocked);
        assert_eq!(task.priority, Priority::P1);
        assert_eq!(
            task.initial_description(),
            "Task file: `docs/tasks/p4/P4.3-slug.md`\n\nType: feature\n\nTags: latency"
        );
    }

    #[test]
    fn refuses_exports_it_cannot_trust() {
        assert!(parse_task_export("Traceback (most recent call last):").is_err());
        // Reported as an unknown format even though it also lacks this format's fields.
        let newer = json!({ "format": "bridge-tasks/2" }).to_string();
        let err = parse_task_export(&newer).unwrap_err().to_string();
        assert!(err.contains("unknown format 'bridge-tasks/2'"), "{err}");

        rejects(|e| e["commit"] = json!("abc123"), "full commit SHA");
        rejects(|e| e["items"][0]["status"] = json!("merged"), "'merged'");
        rejects(
            |e| e["items"][0]["status"] = json!("approved"),
            "'approved'",
        );
        rejects(|e| e["items"][0]["kind"] = json!("pr"), "'pr'");
        rejects(|e| e["items"][0]["milestone"] = json!("M9"), "M9");
        rejects(|e| e["items"][0]["blocked_by"] = json!(["P4.3"]), "itself");
        rejects(|e| e["items"][0]["title"] = json!(" "), "no title");
        rejects(|e| e["items"][0]["external_id"] = json!(""), "the ID ''");
        rejects(
            |e| {
                let first = e["items"][0].clone();
                e["items"].as_array_mut().unwrap().push(first);
            },
            "listed twice",
        );
    }

    fn item(status: ItemStatus, pr_number: Option<u64>) -> WorkItem {
        serde_json::from_value(json!({
            "id": "i", "project_slug": "p", "external_id": "P1", "title": "t", "kind": "task",
            "status": status.as_str(), "priority": "P1", "description": "", "author_id": "a",
            "author_model": null, "assignee_id": null, "claimed_at": null,
            "lease_expires_at": null, "lease_note": null, "pr_number": pr_number,
            "pr_url": null, "branch": null, "head_sha": null, "checks_status": null,
            "is_draft": false, "parent_id": null, "blocked_by": [],
            "acceptance_criteria": [], "external_readonly": true, "milestone_id": null,
            "created_at": "", "updated_at": ""
        }))
        .unwrap()
    }

    #[test]
    fn the_file_decides_the_status_unless_bridge_knows_more() {
        use ItemStatus::{
            Approved, Backlog, Blocked, ChangesRequested, Closed, InProgress, InReview, Merged,
            Ready,
        };
        for reviewing in [InReview, ChangesRequested, Approved] {
            let with_pr = item(reviewing, Some(7));
            for exported in [Backlog, Ready, InProgress, Blocked] {
                assert_eq!(synced_status(&with_pr, exported, false), reviewing);
            }
            assert_eq!(synced_status(&with_pr, Closed, false), Closed);

            let without_pr = item(reviewing, None);
            assert_eq!(synced_status(&without_pr, InProgress, false), reviewing);
            assert_eq!(synced_status(&without_pr, Ready, false), Ready);
        }
        // Closed by a pull request, but the file is still open or already closed.
        assert_eq!(synced_status(&item(Merged, Some(7)), Ready, false), Ready);
        assert_eq!(synced_status(&item(Merged, Some(7)), Closed, false), Merged);
        assert_eq!(synced_status(&item(Closed, None), Ready, false), Ready);
        // A live claim keeps the task out of the queue, but doesn't hide that it is blocked.
        let working = item(InProgress, None);
        assert_eq!(synced_status(&working, Ready, true), InProgress);
        assert_eq!(synced_status(&working, Ready, false), Ready);
        assert_eq!(synced_status(&working, Blocked, true), Blocked);
    }
}
