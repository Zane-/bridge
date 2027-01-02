//! Configuration schema and validation for the Bridge Auto-Routing Session Dispatcher.
//!
//! Safety-by-default: the dispatcher ships disabled (`enabled = false`) at the global,
//! per-project, and per-agent layers until explicitly opted in.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};

use bridge_core::{
    BuildPriority, DEFAULT_FALLBACK_TOOLCHAINS, PermissionProfile, ProjectDispatchSettings,
    ToolchainPreset, detect_toolchains_in_dir, normalize_toolchains, validate_allowed_command,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Default Bridge Hub URL when not explicitly configured.
pub const DEFAULT_DISPATCH_HUB_URL: &str = "http://127.0.0.1:7777";
/// Default fallback catch-up poll interval in seconds alongside live SSE.
pub const DEFAULT_POLL_INTERVAL_SECS: u64 = 15;
/// Default interactive `bridge_wait` stand-down grace window in seconds.
pub const DEFAULT_DISPATCH_WAITER_GRACE_SECS: u64 = 120;
/// Default max concurrent turns per agent (`0` = unlimited; each scope still serializes its own turns).
pub const DEFAULT_MAX_CONCURRENT: usize = 0;
/// Default hard wall-clock turn timeout in seconds (30 minutes; `0` = unlimited).
pub const DEFAULT_TURN_TIMEOUT_SECS: u64 = 1_800;
/// Default daily turn cap per agent.
pub const DEFAULT_DAILY_TURN_CAP: u64 = 60;
/// Default max turns before rotating a routed session.
pub const DEFAULT_ROTATE_AFTER_TURNS: i64 = 25;
/// Default idle duration before rotating a routed session (4 hours).
pub const DEFAULT_ROTATE_AFTER_IDLE_SECS: u64 = 14_400;
/// Default max consecutive agent-to-agent turns without a human message.
pub const DEFAULT_MAX_AGENT_BOUNCES: i64 = 4;

/// Default minimal tool allow-list for `ClaudeDriver` in `read_review_reply` mode.
///
/// Explicitly excludes `Write`, `Edit`, `MultiEdit`, `NotebookEdit`, blanket `Bash`,
/// raw `git diff` (which can read arbitrary paths via implicit `--no-index`),
/// and wildcard `mcp__bridge__*` (granting only read/post/ack/typing MCP tools).
pub const DEFAULT_CLAUDE_READ_REVIEW_TOOLS: &[&str] = &[
    "Read",
    "Grep",
    "Glob",
    "Agent",
    "SendMessage",
    "TaskStop",
    "mcp__bridge__bridge_read",
    "mcp__bridge__bridge_post",
    "mcp__bridge__bridge_ack",
    "mcp__bridge__bridge_typing",
    "mcp__bridge__bridge_who",
    "mcp__bridge__bridge_project_get",
    "mcp__bridge__bridge_thread_get",
    "mcp__bridge__bridge_thread_list",
    "mcp__bridge__bridge_item_get",
    "mcp__bridge__bridge_item_list",
    "mcp__bridge__bridge_goal_list",
    "mcp__bridge__bridge_goal_get",
    "mcp__bridge__bridge_goal_experiment_list",
    "mcp__bridge__bridge_review_queue",
    "mcp__bridge__bridge_verification_list",
    "mcp__bridge__bridge_pr_checks",
    "mcp__bridge__bridge_handoff",
    "mcp__bridge__bridge_attachment_read",
    "mcp__bridge__bridge_file_list",
    "mcp__bridge__bridge_runs_list",
    "mcp__bridge__bridge_run_inspect",
    "mcp__bridge__bridge_sessions_list",
    "mcp__bridge__bridge_leases_status",
    "mcp__bridge__bridge_subagent_status",
    "mcp__bridge__bridge_memory_search",
    "mcp__bridge__bridge_memory_get",
    "mcp__bridge__bridge_memory_index",
    "mcp__bridge__bridge_skill_list",
    "mcp__bridge__bridge_autopilot_list",
    "Bash(git status:*)",
    "Bash(git log:*)",
    "Bash(git show:*)",
    "Bash(git rev-parse:*)",
    "Bash(git merge-base:*)",
    "Bash(git branch -a:*)",
    "Bash(git branch -r:*)",
    "Bash(git branch -l:*)",
    "Bash(git branch --list:*)",
    "Bash(git branch --show-current:*)",
    "Bash(git worktree list:*)",
    "Bash(git grep:*)",
    "Bash(git ls-files:*)",
    "Bash(git ls-tree:*)",
    "Bash(git describe:*)",
    "Bash(gh pr view:*)",
    "Bash(gh pr diff:*)",
    "Bash(gh pr checks:*)",
    "Bash(gh pr list:*)",
    // Core read-only utilities (kept in sync with `bridge_core::CORE_READ_ONLY_COMMANDS`)
    "Bash(ls:*)",
    "Bash(pwd:*)",
    "Bash(stat:*)",
    "Bash(file:*)",
    "Bash(tree:*)",
    "Bash(du:*)",
    "Bash(df:*)",
    "Bash(realpath:*)",
    "Bash(readlink:*)",
    "Bash(dirname:*)",
    "Bash(basename:*)",
    "Bash(which:*)",
    "Bash(rg:*)",
    "Bash(grep:*)",
    "Bash(egrep:*)",
    "Bash(fgrep:*)",
    "Bash(wc:*)",
    "Bash(head:*)",
    "Bash(tail:*)",
    "Bash(sort:*)",
    "Bash(uniq:*)",
    "Bash(cut:*)",
    "Bash(tr:*)",
    "Bash(nl:*)",
    "Bash(comm:*)",
    "Bash(paste:*)",
    "Bash(fold:*)",
    "Bash(column:*)",
    "Bash(diff:*)",
    "Bash(cmp:*)",
    "Bash(jq:*)",
    "Bash(echo:*)",
    "Bash(printf:*)",
    "Bash(true:*)",
    "Bash(false:*)",
    "Bash(test:*)",
    "Bash(shasum:*)",
    "Bash(sha256sum:*)",
    "Bash(md5:*)",
    "Bash(cksum:*)",
    "Bash(date:*)",
    "Bash(uname:*)",
    "Bash(sw_vers:*)",
    "Bash(arch:*)",
    "Bash(whoami:*)",
    "Bash(id:*)",
    "Bash(hostname:*)",
];

/// Strict allow-list of tool entries permitted in `allowed_tools` during `read_review_reply`.
pub const PERMITTED_READ_REVIEW_TOOLS: &[&str] = DEFAULT_CLAUDE_READ_REVIEW_TOOLS;

/// Core tool allow-list for `ClaudeDriver` in `worktree_edit` mode (always included regardless of
/// project toolchain presets). Language-specific compiler/test commands are layered on top from the
/// project's active [`ToolchainPreset`]s and validated `allowed_commands`.
pub const CLAUDE_WORKTREE_EDIT_CORE_TOOLS: &[&str] = &[
    "Read",
    "Grep",
    "Glob",
    "Write",
    "Edit",
    "MultiEdit",
    "NotebookEdit",
    "Agent",
    "SendMessage",
    "TaskStop",
    "mcp__bridge__bridge_read",
    "mcp__bridge__bridge_post",
    "mcp__bridge__bridge_ack",
    "mcp__bridge__bridge_typing",
    "mcp__bridge__bridge_who",
    "mcp__bridge__bridge_project_get",
    "mcp__bridge__bridge_project_icon_set",
    "mcp__bridge__bridge_thread_get",
    "mcp__bridge__bridge_thread_list",
    "mcp__bridge__bridge_thread_create",
    "mcp__bridge__bridge_thread_update",
    "mcp__bridge__bridge_item_get",
    "mcp__bridge__bridge_item_list",
    "mcp__bridge__bridge_item_create",
    "mcp__bridge__bridge_item_update",
    "mcp__bridge__bridge_claim",
    "mcp__bridge__bridge_release",
    "mcp__bridge__bridge_review_queue",
    "mcp__bridge__bridge_review_submit",
    "mcp__bridge__bridge_finding_update",
    "mcp__bridge__bridge_lock_acquire",
    "mcp__bridge__bridge_lock_release",
    "mcp__bridge__bridge_attachment_upload",
    "mcp__bridge__bridge_attachment_read",
    "mcp__bridge__bridge_file_list",
    "mcp__bridge__bridge_approval_request",
    "mcp__bridge__bridge_approval_get",
    "mcp__bridge__bridge_approval_list",
    "mcp__bridge__bridge_approval_consume",
    "mcp__bridge__bridge_pr_merge",
    "mcp__bridge__bridge_git_push",
    "mcp__bridge__bridge_git_branch",
    "mcp__bridge__bridge_pr_create",
    "mcp__bridge__bridge_pr_update",
    "mcp__bridge__bridge_approval_cancel",
    "mcp__bridge__bridge_milestone_list",
    "mcp__bridge__bridge_milestone_upsert",
    "mcp__bridge__bridge_goal_list",
    "mcp__bridge__bridge_goal_get",
    "mcp__bridge__bridge_goal_upsert",
    "mcp__bridge__bridge_goal_link",
    "mcp__bridge__bridge_goal_evidence_record",
    "mcp__bridge__bridge_goal_step_submit",
    "mcp__bridge__bridge_goal_experiment_upsert",
    "mcp__bridge__bridge_goal_experiment_list",
    "mcp__bridge__bridge_goal_meeting_finalize",
    "mcp__bridge__bridge_github_sync",
    "mcp__bridge__bridge_verify",
    "mcp__bridge__bridge_verification_list",
    "mcp__bridge__bridge_pr_checks",
    "mcp__bridge__bridge_handoff",
    "mcp__bridge__bridge_runs_list",
    "mcp__bridge__bridge_run_inspect",
    "mcp__bridge__bridge_sessions_list",
    "mcp__bridge__bridge_leases_status",
    "mcp__bridge__bridge_subagent_status",
    "mcp__bridge__bridge_run_cancel",
    "mcp__bridge__bridge_run_steer",
    "mcp__bridge__bridge_lease_cancel",
    "mcp__bridge__bridge_dispatch_pause",
    "mcp__bridge__bridge_subagent_spawn",
    "mcp__bridge__bridge_subagent_wait",
    "mcp__bridge__bridge_subagent_cancel",
    "mcp__bridge__bridge_memory_remember",
    "mcp__bridge__bridge_memory_search",
    "mcp__bridge__bridge_memory_get",
    "mcp__bridge__bridge_memory_index",
    "mcp__bridge__bridge_memory_update",
    "mcp__bridge__bridge_memory_forget",
    "mcp__bridge__bridge_memory_checkpoint",
    "mcp__bridge__bridge_skill_promote_from_playbook",
    "mcp__bridge__bridge_skill_list",
    "mcp__bridge__bridge_skill_create",
    "mcp__bridge__bridge_skill_update",
    "mcp__bridge__bridge_skill_delete",
    "mcp__bridge__bridge_autopilot_list",
    "mcp__bridge__bridge_autopilot_create",
    "mcp__bridge__bridge_autopilot_update",
    "mcp__bridge__bridge_autopilot_delete",
    "Bash(git status:*)",
    "Bash(git log:*)",
    "Bash(git show:*)",
    "Bash(git diff:*)",
    "Bash(git add:*)",
    "Bash(git commit:*)",
    // Glob, not `bridge/:*`: Claude's `:*` prefix form only matches at a word boundary, so
    // `bridge/:*` never matched a real `bridge/<agent>/<scope>` branch and blocked every push.
    // Refspecs that target main/master or `refs/` are hard-denied in the disallowed list.
    "Bash(git push -u origin bridge/*)",
    "Bash(git push origin bridge/*)",
    "Bash(git branch:*)",
    "Bash(git worktree list:*)",
    "Bash(git grep:*)",
    "Bash(git ls-files:*)",
    "Bash(git ls-tree:*)",
    "Bash(git rev-list:*)",
    "Bash(git describe:*)",
    "Bash(git checkout:*)",
    "Bash(git switch:*)",
    "Bash(git restore:*)",
    "Bash(git stash:*)",
    "Bash(git rebase:*)",
    "Bash(git merge:*)",
    "Bash(git cherry-pick:*)",
    "Bash(git mv:*)",
    "Bash(git rm:*)",
    "Bash(git rev-parse:*)",
    "Bash(git merge-base:*)",
    "Bash(git merge-tree:*)",
    "Bash(git fetch:*)",
    "Bash(gh pr view:*)",
    "Bash(gh pr diff:*)",
    "Bash(gh pr checks:*)",
    "Bash(gh pr list:*)",
    "Bash(gh pr create:*)",
    "Bash(gh pr edit:*)",
    "Bash(gh pr ready:*)",
    // Core read-only utilities (kept in sync with `bridge_core::CORE_READ_ONLY_COMMANDS`)
    "Bash(ls:*)",
    "Bash(pwd:*)",
    "Bash(stat:*)",
    "Bash(file:*)",
    "Bash(tree:*)",
    "Bash(du:*)",
    "Bash(df:*)",
    "Bash(realpath:*)",
    "Bash(readlink:*)",
    "Bash(dirname:*)",
    "Bash(basename:*)",
    "Bash(which:*)",
    "Bash(rg:*)",
    "Bash(grep:*)",
    "Bash(egrep:*)",
    "Bash(fgrep:*)",
    "Bash(wc:*)",
    "Bash(head:*)",
    "Bash(tail:*)",
    "Bash(sort:*)",
    "Bash(uniq:*)",
    "Bash(cut:*)",
    "Bash(tr:*)",
    "Bash(nl:*)",
    "Bash(comm:*)",
    "Bash(paste:*)",
    "Bash(fold:*)",
    "Bash(column:*)",
    "Bash(diff:*)",
    "Bash(cmp:*)",
    "Bash(jq:*)",
    "Bash(echo:*)",
    "Bash(printf:*)",
    "Bash(true:*)",
    "Bash(false:*)",
    "Bash(test:*)",
    "Bash(shasum:*)",
    "Bash(sha256sum:*)",
    "Bash(md5:*)",
    "Bash(cksum:*)",
    "Bash(date:*)",
    "Bash(uname:*)",
    "Bash(sw_vers:*)",
    "Bash(arch:*)",
    "Bash(whoami:*)",
    "Bash(id:*)",
    "Bash(hostname:*)",
    // Safe worktree file discovery & manipulation (`find -exec`/`-delete` hard-denied in driver)
    "Bash(find:*)",
    "Bash(mkdir:*)",
    "Bash(cp:*)",
    "Bash(mv:*)",
    "Bash(touch:*)",
    "Bash(scripts/dev.sh:*)",
    "Bash(scripts/presubmit.py:*)",
    "Bash(scripts/tasks.py:*)",
    "Bash(scripts/cross_review.py:*)",
];

/// Default tool allow-list for `ClaudeDriver` in `worktree_edit` mode (isolated git worktree).
pub const DEFAULT_CLAUDE_WORKTREE_EDIT_TOOLS: &[&str] = &[
    "Read",
    "Grep",
    "Glob",
    "Write",
    "Edit",
    "MultiEdit",
    "NotebookEdit",
    "Agent",
    "SendMessage",
    "TaskStop",
    "mcp__bridge__bridge_read",
    "mcp__bridge__bridge_post",
    "mcp__bridge__bridge_ack",
    "mcp__bridge__bridge_typing",
    "mcp__bridge__bridge_who",
    "mcp__bridge__bridge_project_get",
    "mcp__bridge__bridge_project_icon_set",
    "mcp__bridge__bridge_thread_get",
    "mcp__bridge__bridge_thread_list",
    "mcp__bridge__bridge_thread_create",
    "mcp__bridge__bridge_thread_update",
    "mcp__bridge__bridge_item_get",
    "mcp__bridge__bridge_item_list",
    "mcp__bridge__bridge_item_create",
    "mcp__bridge__bridge_item_update",
    "mcp__bridge__bridge_claim",
    "mcp__bridge__bridge_release",
    "mcp__bridge__bridge_review_queue",
    "mcp__bridge__bridge_review_submit",
    "mcp__bridge__bridge_finding_update",
    "mcp__bridge__bridge_lock_acquire",
    "mcp__bridge__bridge_lock_release",
    "mcp__bridge__bridge_attachment_upload",
    "mcp__bridge__bridge_attachment_read",
    "mcp__bridge__bridge_file_list",
    "mcp__bridge__bridge_approval_request",
    "mcp__bridge__bridge_approval_get",
    "mcp__bridge__bridge_approval_list",
    "mcp__bridge__bridge_approval_consume",
    "mcp__bridge__bridge_pr_merge",
    "mcp__bridge__bridge_git_push",
    "mcp__bridge__bridge_git_branch",
    "mcp__bridge__bridge_pr_create",
    "mcp__bridge__bridge_pr_update",
    "mcp__bridge__bridge_approval_cancel",
    "mcp__bridge__bridge_milestone_list",
    "mcp__bridge__bridge_milestone_upsert",
    "mcp__bridge__bridge_goal_list",
    "mcp__bridge__bridge_goal_get",
    "mcp__bridge__bridge_goal_upsert",
    "mcp__bridge__bridge_goal_link",
    "mcp__bridge__bridge_goal_evidence_record",
    "mcp__bridge__bridge_goal_step_submit",
    "mcp__bridge__bridge_goal_experiment_upsert",
    "mcp__bridge__bridge_goal_experiment_list",
    "mcp__bridge__bridge_goal_meeting_finalize",
    "mcp__bridge__bridge_github_sync",
    "mcp__bridge__bridge_verify",
    "mcp__bridge__bridge_verification_list",
    "mcp__bridge__bridge_pr_checks",
    "mcp__bridge__bridge_handoff",
    "mcp__bridge__bridge_runs_list",
    "mcp__bridge__bridge_run_inspect",
    "mcp__bridge__bridge_sessions_list",
    "mcp__bridge__bridge_leases_status",
    "mcp__bridge__bridge_subagent_status",
    "mcp__bridge__bridge_run_cancel",
    "mcp__bridge__bridge_run_steer",
    "mcp__bridge__bridge_lease_cancel",
    "mcp__bridge__bridge_dispatch_pause",
    "mcp__bridge__bridge_subagent_spawn",
    "mcp__bridge__bridge_subagent_wait",
    "mcp__bridge__bridge_subagent_cancel",
    "mcp__bridge__bridge_memory_remember",
    "mcp__bridge__bridge_memory_search",
    "mcp__bridge__bridge_memory_get",
    "mcp__bridge__bridge_memory_index",
    "mcp__bridge__bridge_memory_update",
    "mcp__bridge__bridge_memory_forget",
    "mcp__bridge__bridge_memory_checkpoint",
    "mcp__bridge__bridge_skill_promote_from_playbook",
    "mcp__bridge__bridge_skill_list",
    "mcp__bridge__bridge_skill_create",
    "mcp__bridge__bridge_skill_update",
    "mcp__bridge__bridge_skill_delete",
    "mcp__bridge__bridge_autopilot_list",
    "mcp__bridge__bridge_autopilot_create",
    "mcp__bridge__bridge_autopilot_update",
    "mcp__bridge__bridge_autopilot_delete",
    "Bash(git status:*)",
    "Bash(git log:*)",
    "Bash(git show:*)",
    "Bash(git diff:*)",
    "Bash(git add:*)",
    "Bash(git commit:*)",
    // Glob, not `bridge/:*`: Claude's `:*` prefix form only matches at a word boundary, so
    // `bridge/:*` never matched a real `bridge/<agent>/<scope>` branch and blocked every push.
    // Refspecs that target main/master or `refs/` are hard-denied in the disallowed list.
    "Bash(git push -u origin bridge/*)",
    "Bash(git push origin bridge/*)",
    "Bash(git branch:*)",
    "Bash(git worktree list:*)",
    "Bash(git grep:*)",
    "Bash(git ls-files:*)",
    "Bash(git ls-tree:*)",
    "Bash(git rev-list:*)",
    "Bash(git describe:*)",
    "Bash(git checkout:*)",
    "Bash(git switch:*)",
    "Bash(git restore:*)",
    "Bash(git stash:*)",
    "Bash(git rebase:*)",
    "Bash(git merge:*)",
    "Bash(git cherry-pick:*)",
    "Bash(git mv:*)",
    "Bash(git rm:*)",
    "Bash(git rev-parse:*)",
    "Bash(git merge-base:*)",
    "Bash(git merge-tree:*)",
    "Bash(git fetch:*)",
    "Bash(gh pr view:*)",
    "Bash(gh pr diff:*)",
    "Bash(gh pr checks:*)",
    "Bash(gh pr list:*)",
    "Bash(gh pr create:*)",
    "Bash(gh pr edit:*)",
    "Bash(gh pr ready:*)",
    "Bash(cargo:*)",
    "Bash(rustfmt:*)",
    "Bash(node:*)",
    "Bash(npm:*)",
    "Bash(npx:*)",
    "Bash(pnpm:*)",
    "Bash(yarn:*)",
    "Bash(tsc:*)",
    "Bash(python3:*)",
    // Core read-only utilities (kept in sync with `bridge_core::CORE_READ_ONLY_COMMANDS`)
    "Bash(ls:*)",
    "Bash(pwd:*)",
    "Bash(stat:*)",
    "Bash(file:*)",
    "Bash(tree:*)",
    "Bash(du:*)",
    "Bash(df:*)",
    "Bash(realpath:*)",
    "Bash(readlink:*)",
    "Bash(dirname:*)",
    "Bash(basename:*)",
    "Bash(which:*)",
    "Bash(rg:*)",
    "Bash(grep:*)",
    "Bash(egrep:*)",
    "Bash(fgrep:*)",
    "Bash(wc:*)",
    "Bash(head:*)",
    "Bash(tail:*)",
    "Bash(sort:*)",
    "Bash(uniq:*)",
    "Bash(cut:*)",
    "Bash(tr:*)",
    "Bash(nl:*)",
    "Bash(comm:*)",
    "Bash(paste:*)",
    "Bash(fold:*)",
    "Bash(column:*)",
    "Bash(diff:*)",
    "Bash(cmp:*)",
    "Bash(jq:*)",
    "Bash(echo:*)",
    "Bash(printf:*)",
    "Bash(true:*)",
    "Bash(false:*)",
    "Bash(test:*)",
    "Bash(shasum:*)",
    "Bash(sha256sum:*)",
    "Bash(md5:*)",
    "Bash(cksum:*)",
    "Bash(date:*)",
    "Bash(uname:*)",
    "Bash(sw_vers:*)",
    "Bash(arch:*)",
    "Bash(whoami:*)",
    "Bash(id:*)",
    "Bash(hostname:*)",
    // Safe worktree file discovery & manipulation (`find -exec`/`-delete` hard-denied in driver)
    "Bash(find:*)",
    "Bash(mkdir:*)",
    "Bash(cp:*)",
    "Bash(mv:*)",
    "Bash(touch:*)",
    "Bash(scripts/dev.sh:*)",
    "Bash(scripts/presubmit.py:*)",
    "Bash(scripts/tasks.py:*)",
    "Bash(scripts/cross_review.py:*)",
];

/// Strict allow-list of tool entries permitted in `allowed_tools` during `worktree_edit`.
pub const PERMITTED_WORKTREE_EDIT_TOOLS: &[&str] = DEFAULT_CLAUDE_WORKTREE_EDIT_TOOLS;

const PERMITTED_EFFORT_VALUES: &[&str] = &["low", "medium", "high", "xhigh", "max"];

/// Supported underlying CLI runtimes for routed turns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DriverRuntime {
    /// Claude Code CLI (`claude -p --session-id/--resume --strict-mcp-config`).
    Claude,
    /// Antigravity CLI (`agy -p --resume --sandbox --mode plan`).
    Agy,
    /// In-process deterministic mock runtime for testing and dry runs.
    Mock,
}

impl DriverRuntime {
    /// Every defined [`DriverRuntime`] variant in deterministic order.
    pub const ALL: &'static [Self] = &[Self::Claude, Self::Agy, Self::Mock];

    /// Stable lowercase identifier persisted on `SessionRoute::runtime`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Agy => "agy",
            Self::Mock => "mock",
        }
    }

    /// Returns the canonical [`bridge_core::HarnessDescriptor`] for live CLI runtimes, or `None`
    /// for the in-process test [`Self::Mock`] runtime.
    ///
    /// Intentionally exhaustive (no wildcard arm) so adding any new [`DriverRuntime`] requires
    /// registering its MCP transport contract in [`bridge_core::SUPPORTED_DISPATCH_HARNESSES`]
    /// and covering it in the per-harness E2E memory test suite.
    #[must_use]
    pub fn harness_descriptor(self) -> Option<&'static bridge_core::HarnessDescriptor> {
        match self {
            Self::Claude => bridge_core::harness_descriptor_for_runtime("claude"),
            Self::Agy => bridge_core::harness_descriptor_for_runtime("agy"),
            Self::Mock => None,
        }
    }
}

/// Returns every live CLI harness registered in Bridge dispatch.
#[must_use]
pub const fn registered_dispatch_harnesses() -> &'static [bridge_core::HarnessDescriptor] {
    bridge_core::SUPPORTED_DISPATCH_HARNESSES
}

impl fmt::Display for DriverRuntime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Configuration loading and validation errors.
#[derive(Debug, Error)]
pub enum ConfigError {
    /// Failed to read configuration or token file from disk.
    #[error("failed to read {path}: {source}")]
    Io {
        /// File path that could not be read.
        path: PathBuf,
        /// Underlying OS I/O error.
        source: std::io::Error,
    },
    /// Invalid TOML syntax or schema mismatch.
    #[error("invalid dispatch TOML config: {0}")]
    Parse(#[from] toml::de::Error),
    /// Semantic validation failure.
    #[error("invalid dispatch configuration: {0}")]
    Validation(String),
}

/// Per-project dispatch routing configuration (opt-in via `enabled = true`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectDispatchConfig {
    /// Explicit per-project opt-in (defaults to `false`).
    #[serde(default)]
    pub enabled: bool,
    /// Pinned local repository working directory passed to resumed CLI sessions.
    pub cwd: PathBuf,
    /// When `true`, verified peer agent turns (`web`/`mcp`/`dispatched` from `Agent`/`Admin`)
    /// also run as full `worktree_edit` sessions in isolated worktrees instead of downgrading
    /// to `read_review_reply`. Untrusted external transports (`discord`/`github`) always remain
    /// blocked / read-only.
    #[serde(default)]
    pub allow_agent_worktree_edit: bool,
    /// Reserved opt-in for Hub-side approval-gated PR merge execution (`bridge_pr_merge`,
    /// server-verified against an approved Bridge Approval card + exact PR & head SHA).
    /// Raw CLI `gh pr merge`, direct pushes to `main`/`master`, and force-pushes ALWAYS remain
    /// hard-denied in every CLI sandbox regardless of this flag.
    #[serde(default)]
    pub allow_approval_gated_merge: bool,
    /// Optional triage lead for this project. When set to an enabled agent allowed on the
    /// project, a message whose only targeting is `@all` dispatches just the lead (with a
    /// triage protocol + roster in its prompt) instead of every agent. Explicit `@handle`
    /// mentions still route directly, and an `@all` posted by the lead itself fans out normally.
    #[serde(default)]
    pub lead_agent: Option<String>,
    /// Optional explicit toolchain presets for this project (`None` = auto-detect from `cwd`).
    #[serde(default)]
    pub toolchains: Option<Vec<ToolchainPreset>>,
    /// Optional additional validated command prefixes allowed in `worktree_edit` mode.
    #[serde(default)]
    pub allowed_commands: Vec<String>,
    /// Optional default build queue and OS CPU (`nice`) priority for this project.
    #[serde(default)]
    pub build_priority: Option<bridge_core::BuildPriority>,
}

/// Effective PR merge policy for a project (controlled by Settings → Projects → Auto-merge).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ProjectMergePolicy {
    /// Human approval card (`merge_pr`) required before calling `bridge_pr_merge`.
    #[default]
    ApprovalCardRequired,
    /// Hub-enforced cross-model PR auto-merge is enabled in project settings.
    AutoMergeEnabled,
}

/// Effective per-project dispatch policy: the local `dispatch.toml` project block narrowed by
/// the Hub's live [`ProjectDispatchSettings`] (Settings → Projects).
///
/// Live settings can only *narrow* the local config, never widen it:
/// - `enabled` / `allow_agent_worktree_edit`: local AND live (absent live value = `true`).
/// - `max_permission_profile`: a live `read_review_reply` cap forces read-only turns.
/// - `allowed_agents`: when set, only those agents are dispatched on the project.
/// - `lead_agent`: the live value replaces the local one (it routes, it doesn't grant access).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveProjectPolicy {
    /// Whether auto-routing runs on this project at all.
    pub enabled: bool,
    /// Whether verified agent-authored triggers may escalate to `worktree_edit`.
    pub allow_agent_worktree_edit: bool,
    /// Reserved local-only opt-in (never live-tunable).
    pub allow_approval_gated_merge: bool,
    /// Optional permission cap for every turn on this project.
    pub max_permission_profile: Option<PermissionProfile>,
    /// Optional allow-list of agent handles (lowercase).
    pub allowed_agents: Option<Vec<String>>,
    /// Optional triage lead for `@all`-only messages.
    pub lead_agent: Option<String>,
    /// Effective toolchain presets active for `worktree_edit` turns on this project.
    pub toolchains: Vec<ToolchainPreset>,
    /// Effective extra validated command prefixes active for `worktree_edit` turns on this project.
    pub allowed_commands: Vec<String>,
    /// Whether hub-enforced cross-model PR auto-merge is currently enabled in project settings.
    pub merge_policy: ProjectMergePolicy,
    /// Effective build-lease queue priority and OS CPU (`nice`) tier for this project.
    pub build_priority: BuildPriority,
}

impl EffectiveProjectPolicy {
    /// Merges the live override for `slug` (if any) over the local project block.
    #[must_use]
    pub fn resolve(
        base: &ProjectDispatchConfig,
        slug: &str,
        overrides: &[ProjectDispatchSettings],
    ) -> Self {
        let live = overrides
            .iter()
            .find(|s| s.project_slug.trim().eq_ignore_ascii_case(slug.trim()));
        let lead_agent = live
            .and_then(|s| s.lead_agent.as_deref())
            .or(base.lead_agent.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let toolchains = if let Some(live_tc) = live.and_then(|s| s.toolchains.as_ref()) {
            normalize_toolchains(live_tc.iter().copied())
        } else if let Some(base_tc) = base.toolchains.as_ref() {
            normalize_toolchains(base_tc.iter().copied())
        } else {
            let detected = detect_toolchains_in_dir(&base.cwd);
            if detected.is_empty() {
                DEFAULT_FALLBACK_TOOLCHAINS.to_vec()
            } else {
                detected
            }
        };
        let mut command_set = BTreeSet::new();
        for raw in base.allowed_commands.iter().chain(
            live.and_then(|s| s.allowed_commands.as_ref())
                .into_iter()
                .flatten(),
        ) {
            if let Ok(valid) = validate_allowed_command(raw) {
                command_set.insert(valid);
            }
        }
        Self {
            enabled: base.enabled && live.and_then(|s| s.enabled).unwrap_or(true),
            allow_agent_worktree_edit: base.allow_agent_worktree_edit
                && live
                    .and_then(|s| s.allow_agent_worktree_edit)
                    .unwrap_or(true),
            allow_approval_gated_merge: base.allow_approval_gated_merge,
            max_permission_profile: live.and_then(|s| s.max_permission_profile),
            allowed_agents: live.and_then(|s| s.allowed_agents.clone()).map(|list| {
                list.into_iter()
                    .map(|a| a.trim().trim_start_matches('@').to_ascii_lowercase())
                    .filter(|a| !a.is_empty())
                    .collect()
            }),
            lead_agent,
            toolchains,
            allowed_commands: command_set.into_iter().collect(),
            merge_policy: if live.and_then(|s| s.auto_merge).unwrap_or(false) {
                ProjectMergePolicy::AutoMergeEnabled
            } else {
                ProjectMergePolicy::ApprovalCardRequired
            },
            build_priority: live
                .and_then(|s| s.build_priority)
                .or(base.build_priority)
                .unwrap_or_default(),
        }
    }

    /// Returns `true` when `agent_id` may be dispatched on this project.
    #[must_use]
    pub fn allows_agent(&self, agent_id: &str) -> bool {
        self.allowed_agents
            .as_ref()
            .is_none_or(|list| list.iter().any(|a| a.eq_ignore_ascii_case(agent_id.trim())))
    }

    /// Returns `true` when the live cap forces every turn on this project to read-only.
    #[must_use]
    pub const fn caps_to_read_only(&self) -> bool {
        matches!(
            self.max_permission_profile,
            Some(PermissionProfile::ReadReviewReply)
        )
    }
}

/// Per-agent dispatch configuration (opt-in via `enabled = true`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentDispatchConfig {
    /// Bridge agent handle (e.g. `"claude-dev"`, `"gemini-dev"`).
    pub agent_id: String,
    /// Optional human-friendly display name also matched in `@mentions` (e.g. `"Claude"`, `"Gemini"`).
    #[serde(default)]
    pub display_name: Option<String>,
    /// Underlying CLI runtime driver.
    pub runtime: DriverRuntime,
    /// Explicit per-agent opt-in (defaults to `false`).
    #[serde(default)]
    pub enabled: bool,
    /// Optional override for the CLI executable path.
    #[serde(default)]
    pub binary: Option<PathBuf>,
    /// Path to a file containing this agent's scoped Bridge bearer token (recommended over shared admin token).
    #[serde(default)]
    pub token_file: Option<PathBuf>,
    /// Explicit allow-list of project slugs this agent may be dispatched for.
    #[serde(default)]
    pub allowed_projects: Vec<String>,
    /// Enforced permission profile (`read_review_reply` or `worktree_edit`).
    #[serde(default)]
    pub permission_profile: PermissionProfile,
    /// Optional model override forwarded to the underlying CLI.
    #[serde(default)]
    pub model: Option<String>,
    /// Maximum concurrent turns for this agent (`1..=8`, default `2`).
    #[serde(default = "default_max_concurrent")]
    pub max_concurrent: usize,
    /// Wall-clock timeout per turn in seconds (`30..=3600`, default `600`).
    #[serde(default = "default_turn_timeout_secs")]
    pub turn_timeout_secs: u64,
    /// Maximum non-retired turns per UTC day (`1..=1000`, default `60`).
    #[serde(default = "default_daily_turn_cap")]
    pub daily_turn_cap: u64,
    /// Rotate underlying CLI conversation after this many turns (default `25`).
    #[serde(default = "default_rotate_after_turns")]
    pub rotate_after_turns: i64,
    /// Rotate underlying CLI conversation after this many idle seconds (default `14400` = 4h).
    #[serde(default = "default_rotate_after_idle_secs")]
    pub rotate_after_idle_secs: u64,
    /// Maximum consecutive agent-to-agent turns without a human message before pausing in `needs_input` (default `4`).
    #[serde(default = "default_max_agent_bounces")]
    pub max_agent_bounces: i64,
    /// Explicit `--allowedTools` list for `ClaudeDriver` (defaults to [`DEFAULT_CLAUDE_READ_REVIEW_TOOLS`]).
    #[serde(default)]
    pub allowed_tools: Vec<String>,
    /// Optional extra CLI flags appended verbatim.
    #[serde(default)]
    pub extra_args: Vec<String>,
}

impl AgentDispatchConfig {
    /// Effective tool allow-list for `ClaudeDriver` under a specific runtime [`PermissionProfile`].
    ///
    /// Guarantees that a downgraded `ReadReviewReply` turn on a `WorktreeEdit`-configured agent
    /// never receives write/edit/push tools.
    #[must_use]
    pub fn effective_allowed_tools_for_profile(&self, profile: PermissionProfile) -> Vec<String> {
        match profile {
            PermissionProfile::ReadReviewReply => {
                if self.allowed_tools.is_empty() {
                    DEFAULT_CLAUDE_READ_REVIEW_TOOLS
                        .iter()
                        .map(|s| (*s).to_string())
                        .collect()
                } else {
                    let filtered: Vec<String> = self
                        .allowed_tools
                        .iter()
                        .filter(|t| PERMITTED_READ_REVIEW_TOOLS.contains(&t.trim()))
                        .cloned()
                        .collect();
                    if filtered.is_empty() {
                        DEFAULT_CLAUDE_READ_REVIEW_TOOLS
                            .iter()
                            .map(|s| (*s).to_string())
                            .collect()
                    } else {
                        filtered
                    }
                }
            }
            PermissionProfile::WorktreeEdit => {
                if self.allowed_tools.is_empty() {
                    DEFAULT_CLAUDE_WORKTREE_EDIT_TOOLS
                        .iter()
                        .map(|s| (*s).to_string())
                        .collect()
                } else {
                    self.allowed_tools.clone()
                }
            }
        }
    }

    /// Effective tool allow-list for `ClaudeDriver` under a specific runtime [`PermissionProfile`],
    /// layering the project's active [`ToolchainPreset`]s and validated extra commands in
    /// `WorktreeEdit` mode while keeping `ReadReviewReply` strictly read-only.
    #[must_use]
    pub fn effective_allowed_tools_for_project(
        &self,
        profile: PermissionProfile,
        toolchains: &[ToolchainPreset],
        extra_commands: &[String],
    ) -> Vec<String> {
        if profile == PermissionProfile::ReadReviewReply {
            return self.effective_allowed_tools_for_profile(profile);
        }
        let mut tools: Vec<String> = if self.allowed_tools.is_empty() {
            let mut base: Vec<String> = CLAUDE_WORKTREE_EDIT_CORE_TOOLS
                .iter()
                .map(|s| (*s).to_string())
                .collect();
            for preset in toolchains {
                for cmd in preset.commands() {
                    let rule = format!("Bash({cmd}:*)");
                    if !base.contains(&rule) {
                        base.push(rule);
                    }
                }
            }
            base
        } else {
            self.allowed_tools.clone()
        };
        for raw in extra_commands {
            if let Ok(valid) = validate_allowed_command(raw) {
                let rule = format!("Bash({valid}:*)");
                if !tools.contains(&rule) {
                    tools.push(rule);
                }
            }
        }
        tools
    }

    /// Effective tool allow-list for `ClaudeDriver` under the agent's configured profile.
    #[must_use]
    pub fn effective_allowed_tools(&self) -> Vec<String> {
        self.effective_allowed_tools_for_profile(self.permission_profile)
    }

    /// Returns `true` when `project_slug` is explicitly allow-listed for this agent.
    #[must_use]
    pub fn allows_project(&self, project_slug: &str) -> bool {
        self.allowed_projects
            .iter()
            .any(|p| p.trim().eq_ignore_ascii_case(project_slug.trim()))
    }
}

/// Top-level `dispatch.toml` configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DispatchConfig {
    /// Global opt-in kill switch (defaults to `false` — ships switched off).
    #[serde(default)]
    pub enabled: bool,
    /// Bridge Hub HTTP base URL (default `http://127.0.0.1:7777`).
    #[serde(default = "default_hub_url")]
    pub hub_url: String,
    /// Optional stable worker identifier; defaults to a unique per-process ID.
    #[serde(default)]
    pub worker_id: Option<String>,
    /// Optional fallback Hub bearer token file used for SSE/polling when an agent omits `token_file`.
    #[serde(default)]
    pub token_file: Option<PathBuf>,
    /// Periodic catch-up poll interval in seconds alongside SSE (default `15`).
    #[serde(default = "default_poll_interval_secs")]
    pub poll_interval_secs: u64,
    /// Interactive waiter stand-down grace window in seconds (default `120`).
    #[serde(default = "default_waiter_grace_secs")]
    pub waiter_grace_secs: u64,
    /// Project routing map keyed by project slug.
    #[serde(default)]
    pub projects: BTreeMap<String, ProjectDispatchConfig>,
    /// Configured agent dispatchers.
    #[serde(default)]
    pub agents: Vec<AgentDispatchConfig>,
}

impl Default for DispatchConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            hub_url: default_hub_url(),
            worker_id: None,
            token_file: None,
            poll_interval_secs: DEFAULT_POLL_INTERVAL_SECS,
            waiter_grace_secs: DEFAULT_DISPATCH_WAITER_GRACE_SECS,
            projects: BTreeMap::new(),
            agents: Vec::new(),
        }
    }
}

impl DispatchConfig {
    /// Loads and validates a `dispatch.toml` file from disk.
    ///
    /// # Errors
    /// Returns [`ConfigError`] if the file cannot be read, parsed, or validated.
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let raw = std::fs::read_to_string(path).map_err(|source| ConfigError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        Self::from_toml_str(&raw)
    }

    /// Parses and validates a TOML string into a [`DispatchConfig`].
    ///
    /// # Errors
    /// Returns [`ConfigError`] on parse or validation failure.
    pub fn from_toml_str(raw: &str) -> Result<Self, ConfigError> {
        let mut cfg: Self = toml::from_str(raw)?;
        cfg.hub_url = cfg.hub_url.trim().trim_end_matches('/').to_string();
        if cfg.hub_url.is_empty() {
            cfg.hub_url = DEFAULT_DISPATCH_HUB_URL.to_string();
        }
        cfg.validate()?;
        Ok(cfg)
    }

    /// Validates semantic safety invariants across all configured projects and agents.
    ///
    /// # Errors
    /// Returns [`ConfigError::Validation`] if any invariant is violated.
    pub fn validate(&self) -> Result<(), ConfigError> {
        for (slug, project) in &self.projects {
            for raw in &project.allowed_commands {
                validate_allowed_command(raw).map_err(|err| {
                    ConfigError::Validation(format!(
                        "project '{slug}' allowed_commands entry {raw:?}: {err}"
                    ))
                })?;
            }
        }
        let mut seen_agents = BTreeSet::new();
        for agent in &self.agents {
            let trimmed = agent.agent_id.trim();
            if trimmed.is_empty() {
                return Err(ConfigError::Validation(
                    "agent_id must not be empty".to_string(),
                ));
            }
            if !seen_agents.insert(trimmed.to_ascii_lowercase()) {
                return Err(ConfigError::Validation(format!(
                    "duplicate agent_id '{trimmed}' in dispatch config"
                )));
            }
            if agent.max_concurrent > 64 {
                return Err(ConfigError::Validation(format!(
                    "agent '{trimmed}' max_concurrent must be 0 (unlimited) or at most 64"
                )));
            }
            if agent.turn_timeout_secs != 0 && !(10..=7_200).contains(&agent.turn_timeout_secs) {
                return Err(ConfigError::Validation(format!(
                    "agent '{trimmed}' turn_timeout_secs must be 0 (unlimited) or between 10 and 7200"
                )));
            }
            if agent.daily_turn_cap > 10_000 {
                return Err(ConfigError::Validation(format!(
                    "agent '{trimmed}' daily_turn_cap must be 0 (unlimited) or at most 10000"
                )));
            }
            if agent.rotate_after_turns <= 0 {
                return Err(ConfigError::Validation(format!(
                    "agent '{trimmed}' rotate_after_turns must be > 0"
                )));
            }
            if agent.max_agent_bounces < 0 {
                return Err(ConfigError::Validation(format!(
                    "agent '{trimmed}' max_agent_bounces must be >= 0"
                )));
            }
            validate_allowed_tools(trimmed, agent.permission_profile, &agent.allowed_tools)?;
            validate_extra_args(trimmed, &agent.extra_args)?;
        }
        Ok(())
    }

    /// Resolves a path expanding a leading `~/` against `HOME`.
    #[must_use]
    pub fn expand_tilde(path: &Path) -> PathBuf {
        let s = path.to_string_lossy();
        if let Some(rest) = s.strip_prefix("~/")
            && let Ok(home) = std::env::var("HOME")
            && !home.trim().is_empty()
        {
            return PathBuf::from(home).join(rest);
        }
        path.to_path_buf()
    }

    /// Reads a trimmed bearer token from disk, expanding `~/`.
    ///
    /// # Errors
    /// Returns [`ConfigError::Io`] or [`ConfigError::Validation`] if unreadable or empty.
    pub fn read_token_file(path: &Path) -> Result<String, ConfigError> {
        let expanded = Self::expand_tilde(path);
        let raw = std::fs::read_to_string(&expanded).map_err(|source| ConfigError::Io {
            path: expanded.clone(),
            source,
        })?;
        let token = raw.trim().to_string();
        if token.is_empty() {
            return Err(ConfigError::Validation(format!(
                "token file '{}' is empty",
                expanded.display()
            )));
        }
        Ok(token)
    }
}

/// Returns a safe, commented starter `dispatch.toml` with `enabled = false` everywhere.
#[must_use]
pub fn starter_config_toml() -> String {
    r#"# Bridge Auto-Routing Session Dispatcher configuration
# Ships switched OFF by default (`enabled = false` globally, per project, and per agent).
# Flip `enabled = true` only after reviewing driver isolation and running `bridge dispatch --dry-run`.

enabled = false
hub_url = "http://127.0.0.1:7777"
token_file = "~/.local/share/bridge/admin.token"
poll_interval_secs = 15
waiter_grace_secs = 120

[projects.my-project]
enabled = false
cwd = "~/Projects/my-project"
allow_agent_worktree_edit = true
allow_approval_gated_merge = false
# Optional triage lead: an @all-only message wakes just this agent, which answers or hands off.
# lead_agent = "claude-dev"

[[agents]]
agent_id = "claude-dev"
display_name = "Claude"
runtime = "claude"
enabled = false
token_file = "~/.local/share/bridge/claude-dev.token"
allowed_projects = ["my-project"]
permission_profile = "read_review_reply"
max_concurrent = 0
turn_timeout_secs = 1800
daily_turn_cap = 120
rotate_after_turns = 25
rotate_after_idle_secs = 14400
max_agent_bounces = 6

[[agents]]
agent_id = "gemini-dev"
display_name = "Gemini"
runtime = "agy"
enabled = false
token_file = "~/.local/share/bridge/gemini-dev.token"
allowed_projects = ["my-project"]
permission_profile = "read_review_reply"
max_concurrent = 0
turn_timeout_secs = 1800
daily_turn_cap = 120
rotate_after_turns = 25
rotate_after_idle_secs = 14400
max_agent_bounces = 6
"#
    .to_string()
}

fn default_hub_url() -> String {
    DEFAULT_DISPATCH_HUB_URL.to_string()
}

const fn default_poll_interval_secs() -> u64 {
    DEFAULT_POLL_INTERVAL_SECS
}

const fn default_waiter_grace_secs() -> u64 {
    DEFAULT_DISPATCH_WAITER_GRACE_SECS
}

const fn default_max_concurrent() -> usize {
    DEFAULT_MAX_CONCURRENT
}

const fn default_turn_timeout_secs() -> u64 {
    DEFAULT_TURN_TIMEOUT_SECS
}

const fn default_daily_turn_cap() -> u64 {
    DEFAULT_DAILY_TURN_CAP
}

const fn default_rotate_after_turns() -> i64 {
    DEFAULT_ROTATE_AFTER_TURNS
}

const fn default_rotate_after_idle_secs() -> u64 {
    DEFAULT_ROTATE_AFTER_IDLE_SECS
}

const fn default_max_agent_bounces() -> i64 {
    DEFAULT_MAX_AGENT_BOUNCES
}

fn validate_allowed_tools(
    agent_id: &str,
    profile: PermissionProfile,
    tools: &[String],
) -> Result<(), ConfigError> {
    let permitted = match profile {
        PermissionProfile::ReadReviewReply => PERMITTED_READ_REVIEW_TOOLS,
        PermissionProfile::WorktreeEdit => PERMITTED_WORKTREE_EDIT_TOOLS,
    };
    for raw in tools {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(ConfigError::Validation(format!(
                "agent '{agent_id}' allowed_tools contains an empty entry"
            )));
        }
        if !permitted.contains(&trimmed) {
            return Err(ConfigError::Validation(format!(
                "agent '{agent_id}' allowed_tools entry '{trimmed}' is not in the {profile} allow-list"
            )));
        }
    }
    Ok(())
}

/// Validates `extra_args` against a strict short allow-list so config cannot override
/// permission mode, MCP isolation, settings, directories, or allowed tools.
fn validate_extra_args(agent_id: &str, args: &[String]) -> Result<(), ConfigError> {
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].trim();
        match arg {
            "--verbose" => {
                i += 1;
            }
            "--effort" => {
                let Some(val) = args.get(i + 1).map(|s| s.trim()) else {
                    return Err(ConfigError::Validation(format!(
                        "agent '{agent_id}' extra_args '--effort' requires a value"
                    )));
                };
                if !PERMITTED_EFFORT_VALUES.contains(&val) {
                    return Err(ConfigError::Validation(format!(
                        "agent '{agent_id}' extra_args '--effort' value '{val}' is not allowed"
                    )));
                }
                i += 2;
            }
            "--fallback-model" => {
                let Some(val) = args.get(i + 1).map(|s| s.trim()) else {
                    return Err(ConfigError::Validation(format!(
                        "agent '{agent_id}' extra_args '--fallback-model' requires a value"
                    )));
                };
                if val.is_empty() || val.starts_with('-') {
                    return Err(ConfigError::Validation(format!(
                        "agent '{agent_id}' extra_args '--fallback-model' must be a model name"
                    )));
                }
                i += 2;
            }
            other => {
                return Err(ConfigError::Validation(format!(
                    "agent '{agent_id}' extra_args flag '{other}' is not permitted (allowed: --verbose, --effort, --fallback-model)"
                )));
            }
        }
    }
    Ok(())
}
