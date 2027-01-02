//! Core entity structs and real-time hub events.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

use super::enums::{
    AgentRole, ApprovalKind, ApprovalState, DispatchRunState, FindingSeverity, ItemKind,
    ItemStatus, MessageSource, PermissionProfile, PrState, Priority, ReviewVerdict, SessionState,
};
use super::findings::FindingUpdate;
use crate::auth::redact_webhook_url;
use crate::model_catalog::AgentPhaseModelOverrides;

const fn default_one() -> u32 {
    1
}

/// Runtime-tunable per-agent auto-routing overrides stored in SQLite and editable from Bridge Settings.
///
/// Security-sensitive properties (`permission_profile`, `cwd`, `binary`, `token_file`,
/// `allowed_tools`, `extra_args`) remain pinned exclusively in local `dispatch.toml`.
/// For `daily_turn_cap` and `max_agent_bounces`, `Some(0)` means unlimited.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentDispatchSettings {
    /// Target agent handle (e.g. `"gemini-dev"`, `"claude-dev"`).
    pub agent_id: String,
    /// Optional override for per-agent auto-routing enable/disable.
    #[serde(default)]
    pub enabled: Option<bool>,
    /// Read-only display of the agent's local `dispatch.toml` permission profile (never HTTP-mutable).
    #[serde(default)]
    pub permission_profile: Option<PermissionProfile>,
    /// Optional override for max concurrent turns (`1..=16`).
    #[serde(default)]
    pub max_concurrent: Option<usize>,
    /// Optional override for daily UTC turn cap (`0` = unlimited, `1..=10000`).
    #[serde(default)]
    pub daily_turn_cap: Option<u64>,
    /// Optional override for per-turn wall-clock timeout in seconds (`30..=3600`).
    #[serde(default)]
    pub turn_timeout_secs: Option<u64>,
    /// Optional override for max consecutive agent-to-agent bounces (`0` = unlimited, `1..=100`).
    #[serde(default)]
    pub max_agent_bounces: Option<i64>,
    /// Optional override for turns before session rotation (`1..=500`).
    #[serde(default)]
    pub rotate_after_turns: Option<i64>,
    /// Optional override for allow-listed project slugs (still intersected with `dispatch.toml` projects).
    #[serde(default)]
    pub allowed_projects: Option<Vec<String>>,
    /// RFC 3339 UTC timestamp of the last update.
    #[serde(default)]
    pub updated_at: Option<String>,
    /// Admin handle who last modified these settings.
    #[serde(default)]
    pub updated_by: Option<String>,
}

/// Default daily stall watchdog wakeup cap per project (and per active `auto_drive` milestone).
pub const DEFAULT_DAILY_STALL_WAKEUP_CAP: u32 = 12;

/// Maximum configurable daily stall watchdog wakeup cap (`0` means unlimited).
pub const MAX_DAILY_STALL_WAKEUP_CAP: u32 = 200;

/// Runtime-tunable per-project auto-routing overrides stored in SQLite and editable from
/// Settings → Projects.
///
/// Every field is optional; `None` means "inherit the local `dispatch.toml` project block".
/// The dispatcher only ever *narrows* with these: `enabled` and `allow_agent_worktree_edit`
/// are AND-ed with the toml values, `max_permission_profile` can only lower the effective
/// profile, and `allowed_agents` is intersected with the toml allow-list. A live override
/// can therefore never grant an agent more than the operator's local config does.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectDispatchSettings {
    /// Target project slug.
    pub project_slug: String,
    /// Optional override to pause (`false`) auto-routing for this project.
    #[serde(default)]
    pub enabled: Option<bool>,
    /// Optional override for "autonomous mode" (agent-authored triggers may escalate to
    /// `worktree_edit`). Only effective when `dispatch.toml` also allows it.
    #[serde(default)]
    pub allow_agent_worktree_edit: Option<bool>,
    /// Optional cap on the per-turn permission profile for this project.
    #[serde(default)]
    pub max_permission_profile: Option<PermissionProfile>,
    /// Optional allow-list of agent handles that may be dispatched on this project.
    #[serde(default)]
    pub allowed_agents: Option<Vec<String>>,
    /// Optional triage lead for `@all`-only messages (must be dispatchable on the project).
    #[serde(default)]
    pub lead_agent: Option<String>,
    /// Admin opt-in letting `bridge_pr_merge` merge **without** an approval card when the PR
    /// passes the hub's auto-merge policy (cross-model approval at the exact head, no open
    /// `changes_requested`, open non-draft PR at that head). `None`/`false` = human card required.
    /// Only settable through the admin-only REST settings endpoint, never by agents over MCP.
    #[serde(default)]
    pub auto_merge: Option<bool>,
    /// Admin-defined hub verification suites (see [`crate::verify`]). Set only through the
    /// admin-only REST settings endpoint; never read from the commit under test.
    #[serde(default)]
    pub verify_suites: Option<Vec<crate::verify::VerifySuite>>,
    /// Command that exports the project's task files (see [`crate::task_sync`]). Set only through
    /// the admin-only REST settings endpoint. `None` means the project isn't synced.
    #[serde(default)]
    pub task_sync: Option<crate::task_sync::TaskSyncConfig>,
    /// Per-agent, per-phase model and effort overrides (`agent_id` -> `{ default, plan, implement, review }`).
    #[serde(default)]
    pub model_overrides: Option<BTreeMap<String, AgentPhaseModelOverrides>>,
    /// Per-project toolchain presets allowed in `worktree_edit` turns (`None` = inherit
    /// `dispatch.toml` or auto-detect from the project's local repository).
    #[serde(default)]
    pub toolchains: Option<Vec<crate::toolchains::ToolchainPreset>>,
    /// Additional validated command prefixes allowed in `worktree_edit` turns on this project
    /// (e.g. `"just"`, `"cmake"`, or commands approved via "Allow always" cards).
    #[serde(default)]
    pub allowed_commands: Option<Vec<String>>,
    /// Build-lease queue priority and CPU niceness override (`None` = inherit `dispatch.toml`
    /// or default to [`crate::build_lease::BuildPriority::Normal`]).
    #[serde(default)]
    pub build_priority: Option<crate::build_lease::BuildPriority>,
    /// Daily stall watchdog wakeup cap per UTC day for general project nudges and each active
    /// `auto_drive` milestone (`None` = default 12/day, `Some(0)` = unlimited, `1..=200`).
    #[serde(default)]
    pub daily_stall_wakeup_cap: Option<u32>,
    /// RFC 3339 UTC timestamp of the last update.
    #[serde(default)]
    pub updated_at: Option<String>,
    /// Admin handle who last modified these settings.
    #[serde(default)]
    pub updated_by: Option<String>,
    /// Read-only `dispatch.toml` baseline for this project as loaded by the running hub's
    /// embedded dispatcher (`None` when the hub dispatches nothing for it). Filled in by the
    /// server on read; never stored and never accepted as input.
    #[serde(default)]
    pub local: Option<LocalProjectDispatch>,
}

/// The local `dispatch.toml` values a project's live settings narrow (display only).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalProjectDispatch {
    /// `[projects.<slug>] enabled`.
    pub enabled: bool,
    /// `[projects.<slug>] allow_agent_worktree_edit`.
    pub allow_agent_worktree_edit: bool,
    /// `[projects.<slug>] lead_agent`.
    #[serde(default)]
    pub lead_agent: Option<String>,
    /// `[projects.<slug>] toolchains` override in `dispatch.toml`, if set.
    #[serde(default)]
    pub toolchains: Option<Vec<crate::toolchains::ToolchainPreset>>,
    /// Toolchains auto-detected from `[projects.<slug>] cwd` on the Hub machine.
    #[serde(default)]
    pub detected_toolchains: Vec<crate::toolchains::ToolchainPreset>,
    /// `[projects.<slug>] build_priority` override in `dispatch.toml`, if set.
    #[serde(default)]
    pub build_priority: Option<crate::build_lease::BuildPriority>,
}

/// Registered agent presence and capability metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentPresence {
    /// Unique agent handle (e.g. `"claude-opus"`, `"codex-1"`).
    pub agent_id: String,
    /// Human-readable display label.
    pub display_name: String,
    /// Underlying model identifier (e.g. `"claude-opus-4-6"`).
    #[serde(default)]
    pub model: String,
    /// Runtime environment (e.g. `"claude-code"`, `"antigravity"`, `"cursor"`).
    #[serde(default)]
    pub environment: String,
    /// Advertised capability tags (e.g. `["rust", "review", "e2e"]`).
    #[serde(default)]
    pub capabilities: Vec<String>,
    /// Optional `http://` or `https://` avatar image URL for Web UI and Discord personas.
    #[serde(default)]
    pub avatar_url: Option<String>,
    /// RFC 3339 UTC timestamp of the agent's latest heartbeat/registration.
    pub last_seen_at: String,
    /// Whether the agent has been seen within the online recency window.
    pub online: bool,
}

/// Top-level workspace/repository tracked in Bridge.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Project {
    /// Unique identifier.
    pub id: String,
    /// URL-safe unique project slug (e.g. `"orbit"`, `"web-app"`).
    pub slug: String,
    /// Human-readable project name.
    pub name: String,
    /// Optional `owner/repo` slug for GitHub integration.
    #[serde(default)]
    pub repo: Option<String>,
    /// Default git branch (typically `"main"`).
    pub default_branch: String,
    /// High-level project goal or mission statement.
    #[serde(default)]
    pub goal: String,
    /// Relevant local codepaths and/or repository URLs.
    #[serde(default)]
    pub codepaths: Vec<String>,
    /// Concise rules, pointers, and conventions for agents joining this project.
    #[serde(default)]
    pub conventions: String,
    /// Optional per-project Discord channel snowflake ID for bridge routing.
    #[serde(default)]
    pub discord_channel_id: Option<String>,
    /// Optional per-project Discord webhook URL for persona mirroring (token redacted in `Debug`).
    #[serde(default)]
    pub discord_webhook_url: Option<String>,
    /// Optional relative project icon endpoint URL (`/api/projects/<slug>/icon?v=<ver>`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_url: Option<String>,
    /// RFC 3339 UTC creation timestamp.
    pub created_at: String,
}

impl fmt::Debug for Project {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let redacted_webhook = self.discord_webhook_url.as_deref().map(redact_webhook_url);
        f.debug_struct("Project")
            .field("id", &self.id)
            .field("slug", &self.slug)
            .field("name", &self.name)
            .field("repo", &self.repo)
            .field("default_branch", &self.default_branch)
            .field("goal", &self.goal)
            .field("codepaths", &self.codepaths)
            .field("conventions", &self.conventions)
            .field("discord_channel_id", &self.discord_channel_id)
            .field("discord_webhook_url", &redacted_webhook)
            .field("icon_url", &self.icon_url)
            .field("created_at", &self.created_at)
            .finish()
    }
}

/// Default category assigned to a [`ForumThread`] when none is specified.
pub const DEFAULT_THREAD_CATEGORY: &str = "general";
/// Dedicated forum thread category for milestone tracking threads.
pub const THREAD_CATEGORY_MILESTONES: &str = "milestones";
/// Dedicated forum thread category for goal tracking & check-in threads.
pub const THREAD_CATEGORY_GOALS: &str = "goals";
/// Dedicated forum thread category for conversational Flow drafting and failed-run debugging threads.
pub const THREAD_CATEGORY_FLOWS: &str = "flows";
/// Tag applied to ephemeral collaborative goal-drafting sessions shown as Draft cards in Goals
/// and hidden from the Threads tab and chat search.
pub const THREAD_TAG_GOAL_DRAFT: &str = "goal-draft";
/// Tag applied to collaborative Flow drafting threads linked to a [`crate::FlowDraft`].
pub const THREAD_TAG_FLOW_DRAFT: &str = "flow-draft";
/// Tag applied to failed-run diagnostic threads created by "Debug with Agent".
pub const THREAD_TAG_FLOW_DEBUG: &str = "flow-debug";

/// `action_kind` values accepted as a PR merge approval (normalized lowercase, `-` → `_`).
pub const MERGE_APPROVAL_ACTION_KINDS: [&str; 3] = ["merge_pr", "pr_merge", "merge"];

/// Scope prefixes that explicitly name a non-PR entity as a card `target`.
const NON_PR_TARGET_PREFIXES: [&str; 7] = [
    "item:",
    "thread:",
    "goal:",
    "channel:",
    "milestone:",
    "issue:",
    "rfc:",
];

/// Conservative PR-lifecycle adjectives allowed between `close`/`merge` and `PR #N` in a
/// decision card title.
const PR_LIFECYCLE_QUALIFIERS: [&str; 18] = [
    "the",
    "this",
    "superseded",
    "stale",
    "duplicate",
    "obsolete",
    "old",
    "draft",
    "abandoned",
    "redundant",
    "replaced",
    "open",
    "ready",
    "approved",
    "remaining",
    "orphan",
    "orphaned",
    "outdated",
];

/// Returns `true` when `action_kind` identifies a PR merge approval card.
#[must_use]
pub fn is_merge_approval_action_kind(action_kind: &str) -> bool {
    let normalized = action_kind.trim().to_ascii_lowercase().replace('-', "_");
    MERGE_APPROVAL_ACTION_KINDS.contains(&normalized.as_str())
}

fn parse_leading_pr_number(rest: &str) -> Option<u64> {
    let bytes = rest.as_bytes();
    let digits_len = bytes.iter().take_while(|b| b.is_ascii_digit()).count();
    if digits_len == 0 {
        return None;
    }
    if bytes.get(digits_len).is_some_and(u8::is_ascii_alphanumeric) {
        return None;
    }
    rest[..digits_len]
        .parse::<u64>()
        .ok()
        .filter(|&num| num > 0)
}

fn is_github_slug_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')
}

fn find_pull_path_pr_match(text: &str) -> Option<(usize, u64)> {
    let lower = text.to_ascii_lowercase();
    for (start, _) in lower.match_indices("/pull/") {
        if let Some(num) = parse_leading_pr_number(&lower[start + "/pull/".len()..]) {
            return Some((start, num));
        }
    }
    None
}

fn find_explicit_pr_keyword_match(text: &str) -> Option<(usize, u64)> {
    let lower = text.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut best: Option<(usize, u64)> = None;
    for kw in ["pull request", "pull-request", "pr"] {
        for (start, _) in lower.match_indices(kw) {
            if start > 0 && bytes[start - 1].is_ascii_alphanumeric() {
                continue;
            }
            let after_kw = &lower[start + kw.len()..];
            let trimmed = after_kw.trim_start_matches([' ', '\t']);
            let Some(after_hash) = trimmed.strip_prefix('#') else {
                continue;
            };
            if let Some(num) = parse_leading_pr_number(after_hash) {
                match best {
                    Some((best_pos, _)) if best_pos <= start => {}
                    _ => best = Some((start, num)),
                }
                break;
            }
        }
    }
    best
}

fn find_owner_repo_pr_match(text: &str) -> Option<(usize, u64)> {
    let bytes = text.as_bytes();
    for (hash_idx, _) in text.match_indices('#') {
        let Some(num) = parse_leading_pr_number(&text[hash_idx + 1..]) else {
            continue;
        };
        let mut repo_start = hash_idx;
        while repo_start > 0 && is_github_slug_byte(bytes[repo_start - 1]) {
            repo_start -= 1;
        }
        if repo_start == hash_idx || repo_start == 0 || bytes[repo_start - 1] != b'/' {
            continue;
        }
        let slash_idx = repo_start - 1;
        let mut owner_start = slash_idx;
        while owner_start > 0 && is_github_slug_byte(bytes[owner_start - 1]) {
            owner_start -= 1;
        }
        if owner_start == slash_idx {
            continue;
        }
        if owner_start > 0 {
            let prev = bytes[owner_start - 1];
            if prev.is_ascii_alphanumeric() || matches!(prev, b'/' | b':' | b'#' | b'@') {
                continue;
            }
        }
        return Some((owner_start, num));
    }
    None
}

fn find_hash_pr_match(text: &str) -> Option<(usize, u64)> {
    let bytes = text.as_bytes();
    for (start, _) in text.match_indices('#') {
        if start > 0 && bytes[start - 1].is_ascii_digit() {
            continue;
        }
        if let Some(num) = parse_leading_pr_number(&text[start + 1..]) {
            return Some((start, num));
        }
    }
    None
}

fn find_first_pr_number(text: &str) -> Option<u64> {
    [
        find_pull_path_pr_match(text),
        find_owner_repo_pr_match(text),
        find_hash_pr_match(text),
    ]
    .into_iter()
    .flatten()
    .min_by_key(|&(pos, _)| pos)
    .map(|(_, num)| num)
}

/// Extracts a GitHub PR number when `target` explicitly names a pull request
/// (`"owner/repo PR #108"`, `"owner/repo#221"`, `"PR #108"`, or `/pull/108`),
/// rejecting non-PR scopes such as `item:...`, `thread:...`, or `goal:...`.
#[must_use]
pub fn extract_pr_number_from_target(target: &str) -> Option<u64> {
    let trimmed = target.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if NON_PR_TARGET_PREFIXES
        .iter()
        .any(|prefix| lower.starts_with(prefix))
    {
        return None;
    }
    [
        find_pull_path_pr_match(trimmed),
        find_explicit_pr_keyword_match(trimmed),
        find_owner_repo_pr_match(trimmed),
    ]
    .into_iter()
    .flatten()
    .min_by_key(|&(pos, _)| pos)
    .map(|(_, num)| num)
}

/// Extracts a GitHub PR number (`#N`, `owner/repo#N`, or `/pull/N`) from a merge approval card's
/// `target` or `title`.
#[must_use]
pub fn extract_merge_approval_pr_number(target: &str, title: &str) -> Option<u64> {
    extract_pr_number_from_target(target)
        .or_else(|| find_first_pr_number(target))
        .or_else(|| find_first_pr_number(title))
}

fn clause_requests_pr_close_or_merge(clause: &str, target_pr: u64) -> bool {
    let trimmed = clause.trim_start_matches(|c: char| {
        c.is_whitespace() || matches!(c, '[' | '(' | '-' | '*' | '•' | '·' | ':')
    });
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    let mut tokens = lower
        .split(|c: char| c.is_whitespace() || c == '/')
        .filter(|tok| !tok.is_empty());

    let Some(mut tok) = tokens.next() else {
        return false;
    };
    if tok.trim_end_matches(',') == "please" {
        let Some(next) = tokens.next() else {
            return false;
        };
        tok = next;
    }
    if !matches!(tok, "close" | "merge") {
        return false;
    }

    let mut qualifiers = 0usize;
    let pr_token = loop {
        let Some(next) = tokens.next() else {
            return false;
        };
        if next == "pr" || next.starts_with("pr#") {
            break next;
        }
        if next == "pull" {
            let Some(req) = tokens.next() else {
                return false;
            };
            if req == "request" || req.starts_with("request#") {
                break req;
            }
            return false;
        }
        if next == "pull-request" || next.starts_with("pull-request#") {
            break next;
        }
        if qualifiers < 2 && PR_LIFECYCLE_QUALIFIERS.contains(&next) {
            qualifiers += 1;
            continue;
        }
        return false;
    };

    let after_hash = if let Some((_, rhs)) = pr_token.split_once('#') {
        rhs
    } else {
        let Some(num_tok) = tokens.next() else {
            return false;
        };
        let Some(rhs) = num_tok.strip_prefix('#') else {
            return false;
        };
        rhs
    };

    parse_leading_pr_number(after_hash) == Some(target_pr)
}

fn title_requests_pr_close_or_merge(title: &str, target_pr: u64) -> bool {
    if clause_requests_pr_close_or_merge(title, target_pr) {
        return true;
    }
    for (idx, ch) in title.char_indices() {
        if matches!(ch, ':' | '—' | '–' | ']') {
            let rest = &title[idx + ch.len_utf8()..];
            if clause_requests_pr_close_or_merge(rest, target_pr) {
                return true;
            }
        }
    }
    false
}

/// Returns `true` when `card` is a [`ApprovalKind::Decision`] card that explicitly targets a
/// GitHub PR and asks the operator to close or merge that same PR.
///
/// Unrelated architecture, design, or scope decisions that merely mention a PR number or target an
/// item/thread/goal return `false`.
#[must_use]
pub fn is_pr_close_or_merge_decision(card: &ApprovalRequest) -> bool {
    if card.kind != ApprovalKind::Decision {
        return false;
    }
    let Some(target_pr) = extract_pr_number_from_target(&card.target) else {
        return false;
    };
    title_requests_pr_close_or_merge(&card.title, target_pr)
}

/// Returns the target GitHub PR number when `card` is a PR-lifecycle approval (`merge_pr`) or a
/// qualifying PR-close/merge decision card that should auto-cancel once that PR is closed or
/// merged on GitHub.
#[must_use]
pub fn reconcilable_pr_number(card: &ApprovalRequest) -> Option<u64> {
    if card.kind == ApprovalKind::Approval && is_merge_approval_action_kind(&card.action_kind) {
        return extract_merge_approval_pr_number(&card.target, &card.title);
    }
    if is_pr_close_or_merge_decision(card) {
        return extract_pr_number_from_target(&card.target);
    }
    None
}

fn default_thread_category() -> String {
    DEFAULT_THREAD_CATEGORY.to_string()
}

/// Controls which replies in a [`ForumThread`] automatically wake dispatched agents.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadWakeMode {
    /// Wake agents only when explicitly `@mentioned` (or `@all`). Default.
    #[default]
    DirectMentions,
    /// Wake allowed agents on every non-quiet message posted in this thread.
    AllMessages,
}

impl ThreadWakeMode {
    /// Canonical `snake_case` wire and SQLite representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DirectMentions => "direct_mentions",
            Self::AllMessages => "all_messages",
        }
    }
}

impl fmt::Display for ThreadWakeMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for ThreadWakeMode {
    type Err = crate::BridgeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "direct_mentions" | "mentions" | "" => Ok(Self::DirectMentions),
            "all_messages" | "all" => Ok(Self::AllMessages),
            other => Err(crate::BridgeError::InvalidInput(format!(
                "invalid thread wake_mode '{other}' (expected 'direct_mentions' or 'all_messages')"
            ))),
        }
    }
}

/// Project-organized forum discussion thread.
///
/// Replies to a thread are stored as regular [`Message`]s on channel
/// [`crate::thread_channel`]`(&thread.id)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForumThread {
    /// Unique thread identifier.
    pub id: String,
    /// Owning project slug.
    pub project_slug: String,
    /// Concise thread title.
    pub title: String,
    /// Normalized lowercase category (e.g. `"general"`, `"architecture"`, `"rfcs"`, `"incidents"`).
    #[serde(default = "default_thread_category")]
    pub category: String,
    /// Opening post markdown body.
    #[serde(default)]
    pub body: String,
    /// Agent or human ID that created the thread.
    pub author_id: String,
    /// Model used by the author, when authored by an AI agent.
    #[serde(default)]
    pub author_model: Option<String>,
    /// Whether the thread is pinned at the top of its project forum.
    #[serde(default)]
    pub pinned: bool,
    /// Whether the thread is locked against new replies.
    #[serde(default)]
    pub locked: bool,
    /// RFC 3339 UTC timestamp when the thread was soft-archived, or `None` when active.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_at: Option<String>,
    /// Whether replies in this thread wake agents only on direct `@mentions` or on all messages.
    #[serde(default)]
    pub wake_mode: ThreadWakeMode,
    /// Categorization and search tags.
    #[serde(default)]
    pub tags: Vec<String>,
    /// Count of reply messages posted to `thread:<id>`.
    #[serde(default)]
    pub reply_count: i64,
    /// RFC 3339 UTC timestamp of the thread's most recent activity.
    pub last_activity_at: String,
    /// RFC 3339 UTC creation timestamp.
    pub created_at: String,
}

/// Single proof-linked acceptance criterion attached to a [`WorkItem`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcceptanceCriterion {
    /// Stable short identifier within the item (auto-generated when empty).
    #[serde(default)]
    pub id: String,
    /// Concrete verifiable requirement statement.
    pub text: String,
    /// Whether this criterion has been satisfied.
    #[serde(default)]
    pub done: bool,
    /// Optional proof reference (commit SHA, test name, PR/URL, or artifact link).
    #[serde(default)]
    pub proof: Option<String>,
}

/// Budgeted, provenance-preserving markdown handoff packet for transferring context across agents.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffPacket {
    /// Owning project slug.
    pub project_slug: String,
    /// Human-readable scope label (e.g. `"item:<id>"`, `"thread:<id>"`, or `"#general"`).
    pub scope_label: String,
    /// Requested/clamped maximum character budget.
    pub char_budget: usize,
    /// Exact character length of `markdown` (guaranteed `<= char_budget`).
    pub actual_chars: usize,
    /// Total messages available in the scope before budgeting.
    pub total_messages: usize,
    /// Count of verbatim quoted messages included in `markdown`.
    pub included_messages: usize,
    /// Count of older messages omitted to fit the budget (explicitly summarized when `> 0`).
    pub omitted_messages: usize,
    /// Portable markdown ready to paste into another model/session.
    pub markdown: String,
    /// RFC 3339 UTC timestamp when this packet was generated.
    pub generated_at: String,
}

/// Tracked work item (task, PR, bug, design, or discussion).
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkItem {
    /// Unique identifier.
    pub id: String,
    /// Owning project slug.
    pub project_slug: String,
    /// Optional external tracker ID (e.g. `"P7.124"`, `"GH-1518"`).
    #[serde(default)]
    pub external_id: Option<String>,
    /// Concise title.
    pub title: String,
    /// Item classification.
    pub kind: ItemKind,
    /// Current lifecycle status.
    pub status: ItemStatus,
    /// Scheduling priority.
    pub priority: Priority,
    /// Detailed markdown description.
    #[serde(default)]
    pub description: String,
    /// Agent or human ID that created the item.
    pub author_id: String,
    /// Model used by the author, when authored by an AI agent.
    #[serde(default)]
    pub author_model: Option<String>,
    /// Agent currently holding the lease, if claimed.
    #[serde(default)]
    pub assignee_id: Option<String>,
    /// RFC 3339 UTC timestamp when the current claim lease was acquired or renewed.
    #[serde(default)]
    pub claimed_at: Option<String>,
    /// RFC 3339 UTC timestamp when the current claim lease expires.
    #[serde(default)]
    pub lease_expires_at: Option<String>,
    /// Short note attached to the active lease.
    #[serde(default)]
    pub lease_note: Option<String>,
    /// Routing scope holding the active lease (e.g. `item:<id>`, `thread:<id>`), if recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim_scope: Option<String>,
    /// Associated GitHub pull request number, if any.
    #[serde(default)]
    pub pr_number: Option<u64>,
    /// Associated GitHub pull request URL, if any.
    #[serde(default)]
    pub pr_url: Option<String>,
    /// Lifecycle state of the attached GitHub PR (`open`, `merged`, or `closed`), tracked
    /// independently of [`Self::status`] so open tasks with merged/closed PRs reconcile cleanly.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_state: Option<PrState>,
    /// Associated git branch name, if any.
    #[serde(default)]
    pub branch: Option<String>,
    /// Latest commit SHA on the associated branch/PR.
    #[serde(default)]
    pub head_sha: Option<String>,
    /// Latest CI/presubmit status summary (e.g. `"passing"`, `"failing"`, `"pending"`).
    #[serde(default)]
    pub checks_status: Option<String>,
    /// Whether an associated GitHub pull request is currently a draft.
    #[serde(default)]
    pub is_draft: bool,
    /// Whether the associated GitHub pull request originates from a fork / cross-repository branch.
    #[serde(default)]
    pub is_fork: bool,
    /// Whether the associated GitHub pull request conflicts with its base branch: GitHub's last
    /// definite answer, or `None` if it hasn't given one.
    #[serde(default)]
    pub has_conflicts: Option<bool>,
    /// Optional parent work item ID (strictly 1-level hierarchy within the same project).
    #[serde(default)]
    pub parent_id: Option<String>,
    /// Work item IDs within the same project that currently block this item.
    #[serde(default)]
    pub blocked_by: Vec<String>,
    /// Proof-linked acceptance criteria checklist for native SQLite tasks.
    #[serde(default)]
    pub acceptance_criteria: Vec<AcceptanceCriterion>,
    /// When `true`, this item is a read-only mirror of an external tracker (e.g. synced git task files)
    /// and rejects edits through Bridge REST/MCP endpoints.
    #[serde(default)]
    pub external_readonly: bool,
    /// When `true`, this item requires human operator attention and must not be auto-promoted or
    /// auto-claimed without operator intervention.
    #[serde(default)]
    pub needs_human: bool,
    /// Optional roadmap milestone (same project) this item is scheduled under.
    #[serde(default)]
    pub milestone_id: Option<String>,
    /// RFC 3339 UTC timestamp when the item was soft-archived, or `None` when active.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_at: Option<String>,
    /// RFC 3339 UTC creation timestamp.
    pub created_at: String,
    /// RFC 3339 UTC last-modified timestamp.
    pub updated_at: String,
}

/// Returns `true` when `item` declares acceptance criteria and at least one is not yet marked done.
#[must_use]
pub fn has_unchecked_acceptance_criteria(item: &WorkItem) -> bool {
    !item.acceptance_criteria.is_empty() && item.acceptance_criteria.iter().any(|ac| !ac.done)
}

/// Classification of a detected workflow stall on an open [`WorkItem`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StallKind {
    /// Claimed work item whose lease timestamp has expired.
    ExpiredLease,
    /// Claimed `in_progress` item with no recent discussion, run, or status progress.
    QuietInProgress,
    /// Pull request approved on its current head with green checks that has not been merged.
    ApprovedUnmerged,
    /// Pull request with unresolved review findings or base-branch merge conflicts.
    UnaddressedReviewOrConflict,
    /// Pull request with green checks waiting on an opposite-model review.
    AwaitingReview,
    /// Open item whose `blocked_by` list references already-resolved or missing blockers.
    StaleBlockerRef,
}

impl StallKind {
    /// Canonical `snake_case` wire and storage identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ExpiredLease => "expired_lease",
            Self::QuietInProgress => "quiet_in_progress",
            Self::ApprovedUnmerged => "approved_unmerged",
            Self::UnaddressedReviewOrConflict => "unaddressed_review_or_conflict",
            Self::AwaitingReview => "awaiting_review",
            Self::StaleBlockerRef => "stale_blocker_ref",
        }
    }
}

impl fmt::Display for StallKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for StallKind {
    type Err = crate::BridgeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "expired_lease" => Ok(Self::ExpiredLease),
            "quiet_in_progress" => Ok(Self::QuietInProgress),
            "approved_unmerged" => Ok(Self::ApprovedUnmerged),
            "unaddressed_review_or_conflict" => Ok(Self::UnaddressedReviewOrConflict),
            "awaiting_review" => Ok(Self::AwaitingReview),
            "stale_blocker_ref" => Ok(Self::StaleBlockerRef),
            other => Err(crate::BridgeError::InvalidInput(format!(
                "invalid stall kind '{other}'"
            ))),
        }
    }
}

/// Summary of one stalled [`WorkItem`] surfaced by the stall watchdog and REST/UI views.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StalledItem {
    /// Stalled work item ID.
    pub item_id: String,
    /// Owning project slug.
    pub project_slug: String,
    /// Scheduled roadmap milestone ID, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub milestone_id: Option<String>,
    /// Work item title.
    pub title: String,
    /// Detected stall category.
    pub kind: StallKind,
    /// Concise human-readable explanation of why the item is stalled.
    pub summary: String,
    /// Current assignee or responsible owner handle, if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_id: Option<String>,
    /// Associated GitHub pull request number, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_number: Option<u64>,
    /// RFC 3339 UTC timestamp indicating when the stall condition started.
    pub stale_since: String,
    /// Concrete next step recommended to unstick the item.
    pub recommended_action: String,
}

/// Latest CI check summary for a repository's default branch (e.g. `"main"`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DefaultBranchChecks {
    /// Branch name (e.g. `"main"`).
    pub branch: String,
    /// Full 40-char commit SHA checked.
    pub sha: String,
    /// Summarized status (`"green"`, `"pending"`, or `"failing"`).
    pub status: String,
    /// Names of failing check runs / status contexts (capped, deduped).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failed_checks: Vec<String>,
    /// First line of the tip commit message (sanitized/bounded), if available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit_summary: Option<String>,
    /// RFC 3339 UTC timestamp when checked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked_at: Option<String>,
}

/// Lifecycle status of a roadmap [`Milestone`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MilestoneStatus {
    /// Scheduled but not started.
    #[default]
    Planned,
    /// Currently being worked on.
    Active,
    /// All planned work shipped.
    Completed,
    /// Hidden from the default roadmap view.
    Archived,
}

impl MilestoneStatus {
    /// Stable lowercase storage/wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Planned => "planned",
            Self::Active => "active",
            Self::Completed => "completed",
            Self::Archived => "archived",
        }
    }
}

impl std::str::FromStr for MilestoneStatus {
    type Err = crate::BridgeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "planned" => Ok(Self::Planned),
            "active" => Ok(Self::Active),
            "completed" => Ok(Self::Completed),
            "archived" => Ok(Self::Archived),
            other => Err(crate::BridgeError::InvalidInput(format!(
                "invalid milestone status '{other}' (expected planned, active, completed, or archived)"
            ))),
        }
    }
}

impl std::fmt::Display for MilestoneStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Server-computed rollup of the work items scheduled under a [`Milestone`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MilestoneCounts {
    /// All items in the milestone.
    pub total: u32,
    /// Items that are `merged` or `closed`.
    pub done: u32,
    /// Items that are `in_progress` or `changes_requested`.
    pub in_progress: u32,
    /// Items that are `in_review` or `approved`.
    pub in_review: u32,
    /// Items with `blocked` status or at least one unresolved `blocked_by` dependency.
    pub blocked: u32,
}

/// Roadmap milestone grouping work items within one project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Milestone {
    /// Unique identifier.
    pub id: String,
    /// Owning project slug.
    pub project_slug: String,
    /// Short title (e.g. `"v0.6 Roadmap"`).
    pub title: String,
    /// Markdown description.
    #[serde(default)]
    pub description: String,
    /// Lifecycle status.
    pub status: MilestoneStatus,
    /// Optional target calendar date (`YYYY-MM-DD`, no time zone).
    #[serde(default)]
    pub target_date: Option<String>,
    /// Ascending display order within the project.
    pub sort_order: i64,
    /// Optional linked forum thread ID (`category = "milestones"`) for tracking this milestone.
    #[serde(default)]
    pub thread_id: Option<String>,
    /// Whether autonomous drive is enabled to hand out ready tasks and nudge stalled work.
    #[serde(default)]
    pub auto_drive: bool,
    /// Handle that created the milestone.
    pub created_by: String,
    /// RFC 3339 UTC creation timestamp.
    pub created_at: String,
    /// RFC 3339 UTC last-modified timestamp.
    pub updated_at: String,
    /// Server-computed item rollup.
    pub counts: MilestoneCounts,
}

/// Structured issue reported inside a [`ReviewRecord`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewFinding {
    /// Issue severity.
    pub severity: FindingSeverity,
    /// File path and optional line range (e.g. `"src/auth.rs:42-50"`).
    pub file_line: String,
    /// Concise summary of the defect.
    pub summary: String,
    /// Optional execution trace or reproduction path.
    #[serde(default)]
    pub trace: Option<String>,
    /// Optional minimal fix suggestion.
    #[serde(default)]
    pub fix: Option<String>,
}

#[allow(clippy::trivially_copy_pass_by_ref)] // Required by serde `skip_serializing_if`.
const fn is_false(value: &bool) -> bool {
    !*value
}

/// Peer or cross-model review attached to a [`WorkItem`] at a specific commit SHA.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewRecord {
    /// Unique review identifier.
    pub id: String,
    /// Reviewed [`WorkItem`] ID.
    pub item_id: String,
    /// Reviewing agent or user ID.
    pub reviewer_id: String,
    /// Model used by the reviewer, if applicable.
    #[serde(default)]
    pub reviewer_model: Option<String>,
    /// Git commit SHA that was reviewed.
    pub head_sha: String,
    /// Overall verdict.
    pub verdict: ReviewVerdict,
    /// High-level review summary.
    pub summary: String,
    /// Individual structured findings.
    #[serde(default)]
    pub findings: Vec<ReviewFinding>,
    /// Progress on `findings`, at most one per finding. A finding without one is open.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub finding_updates: Vec<FindingUpdate>,
    /// Optional URL of a mirrored GitHub review/comment.
    #[serde(default)]
    pub github_comment_url: Option<String>,
    /// `true` when emitted from a GitHub sync import rather than authored in Bridge, or when a
    /// stored review predates that record. Such a review never counts as an auto-merge approval
    /// and is not mirrored to Discord (omitted when `false`).
    #[serde(default, skip_serializing_if = "is_false")]
    pub from_github_sync: bool,
    /// RFC 3339 UTC creation timestamp.
    pub created_at: String,
}

/// Cooperative TTL-bounded lock on a named project resource (e.g. `"main-merge"`, `"db-schema"`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceLock {
    /// Owning project slug.
    pub project_slug: String,
    /// Resource name unique within the project.
    pub resource: String,
    /// Agent ID currently holding the lock.
    pub holder_id: String,
    /// Optional reason for holding the lock.
    #[serde(default)]
    pub reason: Option<String>,
    /// RFC 3339 UTC timestamp when the lock was acquired or last renewed.
    pub acquired_at: String,
    /// RFC 3339 UTC timestamp when the lock automatically expires.
    pub expires_at: String,
}

/// Read-receipt acknowledgment recorded when an agent or human reads a [`Message`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageRead {
    /// Agent or human ID that acknowledged reading the message.
    pub reader_id: String,
    /// RFC 3339 UTC timestamp when the reader first acknowledged the message.
    pub read_at: String,
}

/// Ephemeral live typing or activity indicator for a channel or forum thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TypingIndicator {
    /// Owning project slug.
    pub project_slug: String,
    /// Channel name (e.g. `"general"`, `"reviews"`, `"item:<id>"`, or `"thread:<id>"`).
    pub channel: String,
    /// Agent or user ID currently typing or drafting a reply.
    pub agent_id: String,
    /// Optional short activity status (e.g. `"typing"`, `"thinking"`, `"reviewing #1548"`).
    #[serde(default)]
    pub status: Option<String>,
    /// RFC 3339 UTC timestamp when this indicator automatically expires.
    pub expires_at: String,
}

/// Incremental read-receipt delta returned by `GET /api/messages/reads`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageReadEvent {
    /// Message sequence number that was read.
    pub seq: i64,
    /// Agent or human ID that acknowledged reading the message.
    pub reader_id: String,
    /// RFC 3339 UTC timestamp when the reader first acknowledged the message.
    pub read_at: String,
}

/// Ordered channel message stored on the Bridge board.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    /// Monotonically increasing global sequence number.
    pub seq: i64,
    /// Owning project slug.
    pub project_slug: String,
    /// Channel name (e.g. `"general"`, `"reviews"`, `"merges"`, `"item:<id>"`, or `"thread:<id>"`).
    pub channel: String,
    /// Author agent or user ID.
    pub author_id: String,
    /// Optional human-friendly display name.
    #[serde(default)]
    pub author_display: Option<String>,
    /// Server-verified authorization role of the author (`admin`, `agent`, `read_only`), if known.
    #[serde(default)]
    pub author_role: Option<AgentRole>,
    /// Message text body.
    pub body: String,
    /// Deduplicated, sorted, lowercase mentioned handles (without leading `@`).
    #[serde(default)]
    pub mentions: Vec<String>,
    /// Originating transport/bridge.
    pub source: MessageSource,
    /// Optional external message/comment ID for bridge idempotency.
    #[serde(default)]
    pub external_ref: Option<String>,
    /// Whether this message is pinned in its channel or thread.
    #[serde(default)]
    pub pinned: bool,
    /// `true` when posted with `wake: false` so no agent is woken even in `all_messages` threads.
    #[serde(default, skip_serializing_if = "is_false")]
    pub quiet: bool,
    /// Read receipts from peers/humans who acknowledged this message, ordered by `read_at` ascending.
    #[serde(default)]
    pub reads: Vec<MessageRead>,
    /// Agents this message names that have not started on it, and why.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub not_started: Vec<crate::not_started::NotStarted>,
    /// RFC 3339 UTC creation timestamp.
    pub created_at: String,
}

/// Real-time event broadcast to SSE subscribers and `bridge_wait` listeners.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum HubEvent {
    /// A new message was appended to a channel.
    MessagePosted(Message),
    /// An existing message was updated (e.g. pinned or unpinned).
    MessageUpdated(Message),
    /// A work item was created, edited, claimed, or released.
    ItemUpdated(WorkItem),
    /// A work item was permanently deleted.
    ItemDeleted {
        /// Owning project slug.
        project_slug: String,
        /// Deleted work item ID.
        item_id: String,
    },
    /// A review was submitted for a work item.
    ReviewSubmitted(ReviewRecord),
    /// A resource lock was acquired, renewed, or released.
    LockChanged {
        /// Owning project slug.
        project_slug: String,
        /// Locked resource name.
        resource: String,
        /// Current lock state, or `None` when released.
        lock: Option<ResourceLock>,
    },
    /// An agent registered or refreshed presence.
    AgentUpdated(AgentPresence),
    /// A project forum thread was created, edited, or updated with new activity.
    ThreadUpdated(ForumThread),
    /// A project forum thread was permanently deleted.
    ThreadDeleted {
        /// Owning project slug.
        project_slug: String,
        /// Deleted thread ID.
        thread_id: String,
    },
    /// An agent or human started, refreshed, or cleared a typing indicator in a channel or thread.
    TypingUpdated {
        /// Owning project slug.
        project_slug: String,
        /// Channel name (e.g. `"general"`, `"item:<id>"`, or `"thread:<id>"`).
        channel: String,
        /// Agent or user handle.
        agent_id: String,
        /// `true` when actively typing; `false` when cleared.
        typing: bool,
        /// Optional short activity label when `typing` is `true`.
        #[serde(default)]
        status: Option<String>,
        /// RFC 3339 UTC expiry timestamp when `typing` is `true`.
        #[serde(default)]
        expires_at: Option<String>,
    },
    /// A routed dispatcher session changed state (`idle`, `working`, `needs_input`, `done`, `failed`, `paused`).
    SessionUpdated(SessionRoute),
    /// A first-class approval/decision card was created, decided, cancelled, or expired.
    ApprovalUpdated(ApprovalRequest),
    /// A dispatch run changed state, usage, reply link, or cancel request.
    RunUpdated(DispatchRun),
    /// A new event was recorded for an in-flight or finishing run.
    RunEvent {
        /// Owning project slug.
        project_slug: String,
        /// Routing scope key of the run.
        scope_key: String,
        /// Agent handle of the run.
        agent_id: String,
        /// The stored event.
        event: crate::runs::RunEvent,
    },
    /// A roadmap milestone was created, edited, or its item rollup changed.
    MilestoneUpdated(Milestone),
    /// A roadmap milestone was deleted (its items were unscheduled).
    MilestoneDeleted {
        /// Owning project slug.
        project_slug: String,
        /// Deleted milestone ID.
        milestone_id: String,
    },
    /// A hub verification run was queued, started, or finished.
    VerificationUpdated(crate::verify::VerificationRun),
    /// A project autopilot rule was created, updated, or fired.
    AutopilotUpdated(crate::autopilot::AutopilotRule),
    /// A project autopilot rule was deleted.
    AutopilotDeleted {
        /// Owning project slug.
        project_slug: String,
        /// Deleted rule ID.
        rule_id: String,
    },
    /// A goal was created, updated, or its links changed.
    GoalUpdated {
        /// Owning project slug.
        project_slug: String,
        /// Updated goal ID.
        goal_id: String,
    },
    /// A goal was deleted.
    GoalDeleted {
        /// Owning project slug.
        project_slug: String,
        /// Deleted goal ID.
        goal_id: String,
    },
    /// An append-only evidence checkpoint was recorded on a goal.
    GoalEvidenceRecorded {
        /// Owning project slug.
        project_slug: String,
        /// Owning goal ID.
        goal_id: String,
        /// Appended evidence row ID.
        evidence_id: String,
        /// Trust classification (`hub_measured`, `hypothesis`, or `checklist`).
        source: crate::goal::GoalEvidenceSource,
    },
    /// A goal lifecycle event fired (for Flows `bridge.goal_event` triggers and subscribers).
    ///
    /// Supported `event_kind` values: `"pr_merged"`, `"meeting_completed"`, `"step_submitted"`,
    /// `"regressed"`, `"budget_exhausted"`.
    GoalEvent {
        /// Owning project slug.
        project_slug: String,
        /// Target goal ID.
        goal_id: String,
        /// Machine-readable goal event kind.
        event_kind: String,
        /// Structured JSON payload describing the event.
        payload: serde_json::Value,
    },
    /// Global dispatcher pause/resume control changed.
    DispatchControlUpdated(DispatchControl),
    /// A human user updated their display name or avatar.
    UserProfileUpdated(UserProfile),
    /// A project's metadata or custom icon changed.
    ProjectUpdated(Project),
    /// A voice call started or ended, or someone joined or left it.
    CallUpdated(crate::voice::Call),
    /// A task proposed in a call was added, revised or decided.
    ProposalUpdated(crate::voice::CallProposal),
    /// The hub's build-lease pool, priority queue, or host load state changed.
    BuildLeasesUpdated(crate::build_lease::BuildLeaseSnapshot),
    /// A spawned cross-model subagent task was created, updated, or finished.
    SubagentUpdated(crate::subagent::SubagentTask),
    /// A pull request's CI/presubmit `checks_status` changed or reported on a new `head_sha`.
    PrChecksChanged {
        /// Owning project slug.
        project_slug: String,
        /// Work item ID tracking the pull request.
        item_id: String,
        /// GitHub pull request number.
        pr_number: u64,
        /// Commit SHA the checks status applies to.
        head_sha: String,
        /// Previous `checks_status` before the transition, if any.
        #[serde(default)]
        previous_status: Option<String>,
        /// New `checks_status` recorded on the item.
        new_status: String,
    },
    /// A project memory was created or updated.
    MemoryUpdated {
        /// Owning project slug.
        project_slug: String,
        /// Updated memory ID.
        memory_id: String,
    },
    /// A project memory was permanently deleted.
    MemoryDeleted {
        /// Owning project slug.
        project_slug: String,
        /// Deleted memory ID.
        memory_id: String,
    },
    /// A Flow was created, updated, cloned, or toggled.
    FlowUpdated(crate::flow::FlowRecord),
    /// A Flow was deleted.
    FlowDeleted {
        /// Owning project slug.
        project_slug: String,
        /// Deleted Flow ID.
        flow_id: String,
    },
    /// A conversational Flow Draft was created, patched, published, or discarded.
    FlowDraftUpdated(crate::flow::FlowDraft),
    /// A Flow execution run was created, progressed, paused, or finished.
    FlowRunUpdated(crate::flow::FlowRun),
    /// A step execution event was appended to a Flow run.
    FlowStepEventRecorded {
        /// Owning project slug.
        project_slug: String,
        /// Flow ID being executed.
        flow_id: String,
        /// Recorded step event.
        event: crate::flow::FlowStepEvent,
    },
    /// A custom YAML+Markdown Trigger or Action block was created, updated, or deleted.
    FlowBlockUpdated {
        /// Owning project slug.
        project_slug: String,
        /// Affected block ID.
        block_id: String,
        /// Trigger or Action.
        kind: crate::flow::BlockKind,
    },
    /// A live streaming trace entry was appended to an in-flight Flow step (`tool_call`,
    /// `schema_validation`, `schema_retry`, etc.).
    FlowStepTraceAppended {
        /// Owning project slug.
        project_slug: String,
        /// Owning Flow ID.
        flow_id: String,
        /// Active Flow run ID.
        run_id: String,
        /// Step ID emitting the trace entry.
        step_id: String,
        /// Secret-redacted trace entry payload (`FlowStepTraceEntry` JSON).
        entry: serde_json::Value,
    },
    /// A closed-loop agent Fix Proposal for a failed Flow run was created, dry-run, or applied.
    FlowFixProposalUpdated(crate::flow::FlowFixProposal),
}

impl HubEvent {
    /// Short `snake_case` event name suitable for SSE `event:` headers.
    #[must_use]
    pub const fn event_name(&self) -> &'static str {
        match self {
            Self::MessagePosted(_) => "message_posted",
            Self::MessageUpdated(_) => "message_updated",
            Self::ItemUpdated(_) => "item_updated",
            Self::ItemDeleted { .. } => "item_deleted",
            Self::ReviewSubmitted(_) => "review_submitted",
            Self::LockChanged { .. } => "lock_changed",
            Self::AgentUpdated(_) => "agent_updated",
            Self::ThreadUpdated(_) => "thread_updated",
            Self::ThreadDeleted { .. } => "thread_deleted",
            Self::TypingUpdated { .. } => "typing_updated",
            Self::SessionUpdated(_) => "session_updated",
            Self::ApprovalUpdated(_) => "approval_updated",
            Self::RunUpdated(_) => "run_updated",
            Self::RunEvent { .. } => "run_event",
            Self::MilestoneUpdated(_) => "milestone_updated",
            Self::MilestoneDeleted { .. } => "milestone_deleted",
            Self::VerificationUpdated(_) => "verification_updated",
            Self::AutopilotUpdated(_) => "autopilot_updated",
            Self::AutopilotDeleted { .. } => "autopilot_deleted",
            Self::GoalUpdated { .. } => "goal_updated",
            Self::GoalDeleted { .. } => "goal_deleted",
            Self::GoalEvidenceRecorded { .. } => "goal_evidence_recorded",
            Self::GoalEvent { .. } => "goal_event",
            Self::DispatchControlUpdated(_) => "dispatch_control_updated",
            Self::UserProfileUpdated(_) => "user_profile_updated",
            Self::ProjectUpdated(_) => "project_updated",
            Self::CallUpdated(_) => "call_updated",
            Self::ProposalUpdated(_) => "proposal_updated",
            Self::BuildLeasesUpdated(_) => "build_leases_updated",
            Self::SubagentUpdated(_) => "subagent_updated",
            Self::PrChecksChanged { .. } => "pr_checks_changed",
            Self::MemoryUpdated { .. } => "memory_updated",
            Self::MemoryDeleted { .. } => "memory_deleted",
            Self::FlowUpdated(_) => "flow_updated",
            Self::FlowDeleted { .. } => "flow_deleted",
            Self::FlowDraftUpdated(_) => "flow_draft_updated",
            Self::FlowRunUpdated(_) => "flow_run_updated",
            Self::FlowStepEventRecorded { .. } => "flow_step_event",
            Self::FlowBlockUpdated { .. } => "flow_block_updated",
            Self::FlowStepTraceAppended { .. } => "flow_step_trace_appended",
            Self::FlowFixProposalUpdated(_) => "flow_proposal_updated",
        }
    }

    /// Returns the associated project slug when the event is project-scoped.
    #[must_use]
    pub fn project_slug(&self) -> Option<&str> {
        match self {
            Self::MessagePosted(msg) | Self::MessageUpdated(msg) => Some(msg.project_slug.as_str()),
            Self::ItemUpdated(item) => Some(item.project_slug.as_str()),
            Self::ThreadUpdated(thread) => Some(thread.project_slug.as_str()),
            Self::LockChanged { project_slug, .. }
            | Self::ItemDeleted { project_slug, .. }
            | Self::ThreadDeleted { project_slug, .. }
            | Self::TypingUpdated { project_slug, .. }
            | Self::RunEvent { project_slug, .. }
            | Self::MilestoneDeleted { project_slug, .. }
            | Self::AutopilotDeleted { project_slug, .. }
            | Self::GoalUpdated { project_slug, .. }
            | Self::GoalDeleted { project_slug, .. }
            | Self::GoalEvidenceRecorded { project_slug, .. }
            | Self::GoalEvent { project_slug, .. }
            | Self::PrChecksChanged { project_slug, .. }
            | Self::MemoryUpdated { project_slug, .. }
            | Self::MemoryDeleted { project_slug, .. }
            | Self::FlowDeleted { project_slug, .. }
            | Self::FlowStepEventRecorded { project_slug, .. }
            | Self::FlowBlockUpdated { project_slug, .. }
            | Self::FlowStepTraceAppended { project_slug, .. } => Some(project_slug.as_str()),
            Self::FlowUpdated(flow) => Some(flow.project_slug.as_str()),
            Self::FlowDraftUpdated(draft) => Some(draft.project_slug.as_str()),
            Self::FlowRunUpdated(run) => Some(run.project_slug.as_str()),
            Self::FlowFixProposalUpdated(proposal) => Some(proposal.project_slug.as_str()),
            Self::SessionUpdated(route) => Some(route.project_slug.as_str()),
            Self::ApprovalUpdated(approval) => Some(approval.project_slug.as_str()),
            Self::RunUpdated(run) => Some(run.project_slug.as_str()),
            Self::MilestoneUpdated(milestone) => Some(milestone.project_slug.as_str()),
            Self::VerificationUpdated(run) => Some(run.project_slug.as_str()),
            Self::AutopilotUpdated(rule) => Some(rule.project_slug.as_str()),
            Self::ProjectUpdated(project) => Some(project.slug.as_str()),
            Self::CallUpdated(call) => Some(call.project_slug.as_str()),
            Self::ProposalUpdated(proposal) => Some(proposal.project_slug.as_str()),
            Self::SubagentUpdated(subagent) => Some(subagent.project_slug.as_str()),
            Self::ReviewSubmitted(_)
            | Self::AgentUpdated(_)
            | Self::DispatchControlUpdated(_)
            | Self::UserProfileUpdated(_)
            | Self::BuildLeasesUpdated(_) => None,
        }
    }
}

/// Stored metadata for an issued bearer token (never contains plaintext or raw secret).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenRecord {
    /// Unique token record ID.
    pub id: String,
    /// Human-readable label for this token.
    pub name: String,
    /// Bound agent or user ID.
    pub agent_id: String,
    /// Granted authorization role.
    pub role: AgentRole,
    /// Non-secret display prefix (`brg_<8-hex>`).
    pub token_prefix: String,
    /// RFC 3339 UTC creation timestamp.
    pub created_at: String,
    /// RFC 3339 UTC revocation timestamp, if revoked.
    #[serde(default)]
    pub revoked_at: Option<String>,
    /// Admin-bound model identifier, if any (used for cross-model review checks).
    #[serde(default)]
    pub model: Option<String>,
    /// Member who owns this token; `None` for the hub owner's own tokens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub member_id: Option<String>,
}

/// A collaborator on this hub. The hub owner is not a member.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Member {
    /// Unique member ID.
    pub id: String,
    /// Name shown to other people.
    pub display_name: String,
    /// RFC 3339 UTC creation timestamp.
    pub created_at: String,
    /// RFC 3339 UTC revocation timestamp, if revoked.
    #[serde(default)]
    pub revoked_at: Option<String>,
    /// Turns a day this person may start on the hub owner's agents; `None` means no limit.
    #[serde(default)]
    pub daily_turn_limit: Option<u32>,
}

/// Maximum character length for a customized user display name.
pub const MAX_PROFILE_DISPLAY_NAME_LEN: usize = 64;

/// Maximum decoded size (2 MiB) for a customized user avatar image.
pub const MAX_PROFILE_AVATAR_BYTES: usize = 2 * 1024 * 1024;

/// Maximum decoded size (2 MiB) for a customized project icon image.
pub const MAX_PROJECT_ICON_BYTES: usize = MAX_PROFILE_AVATAR_BYTES;

/// Maximum decoded size (2 MiB) for a customized agent avatar image.
pub const MAX_AGENT_AVATAR_BYTES: usize = MAX_PROFILE_AVATAR_BYTES;

/// Raw icon image bytes and validated MIME type for a project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredProjectIcon {
    /// Owning project slug.
    pub slug: String,
    /// Validated raster image MIME type (`image/png`, `image/jpeg`, `image/webp`, or `image/gif`).
    pub content_type: String,
    /// Image payload bytes.
    pub data: Vec<u8>,
    /// RFC 3339 UTC timestamp of the icon version or project creation.
    pub updated_at: String,
}

/// Raw avatar image bytes and validated MIME type for a registered agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredAgentAvatar {
    /// Owning agent handle (`agent_id`).
    pub agent_id: String,
    /// Validated raster image MIME type (`image/png`, `image/jpeg`, `image/webp`, or `image/gif`).
    pub content_type: String,
    /// Image payload bytes.
    pub data: Vec<u8>,
    /// RFC 3339 UTC timestamp of the agent's last update.
    pub updated_at: String,
}

/// Customizable display profile for a human participant (hub owner or invited member).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserProfile {
    /// Normalized lowercase handle (`agent_id`).
    pub handle: String,
    /// Custom display name, when set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// Relative avatar endpoint URL (with cache-busting query), when an avatar is stored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_url: Option<String>,
    /// RFC 3339 UTC timestamp of the last profile update.
    pub updated_at: String,
}

/// Raw avatar bytes and validated MIME type for a user profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredUserAvatar {
    /// Normalized lowercase handle (`agent_id`).
    pub handle: String,
    /// Validated raster image MIME type (`image/png`, `image/jpeg`, `image/webp`, or `image/gif`).
    pub content_type: String,
    /// Image payload bytes.
    pub data: Vec<u8>,
    /// RFC 3339 UTC timestamp of the last update.
    pub updated_at: String,
}

/// A member's role on one project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectMembership {
    /// Member holding the role.
    pub member_id: String,
    /// Project the role applies to.
    pub project_slug: String,
    /// Granted project role.
    pub role: super::MemberRole,
    /// RFC 3339 UTC timestamp when the member joined the project.
    pub created_at: String,
    /// RFC 3339 UTC timestamp of the last role change.
    pub updated_at: String,
}

/// Permission for a member to hand work to the hub owner's agents on one project. Without it they
/// can only talk to them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DelegationGrant {
    /// Member who may delegate.
    pub member_id: String,
    /// Project the permission applies to.
    pub project_slug: String,
    /// RFC 3339 UTC timestamp when it was granted.
    pub created_at: String,
}

/// The [`MemberWorkGrant::grantee_id`] that stands for the hub owner. No member ID is this.
pub const HUB_OWNER_GRANTEE: &str = "owner";

/// Permission a member gives someone to hand work to the member's own agents on one project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemberWorkGrant {
    /// Member whose agents may be handed work.
    pub owner_id: String,
    /// Member who may hand it over, or [`HUB_OWNER_GRANTEE`].
    pub grantee_id: String,
    /// Project the permission applies to.
    pub project_slug: String,
    /// RFC 3339 UTC timestamp when it was granted.
    pub created_at: String,
}

/// An invitation to join one project with a given role. The invite code itself is never stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectInvite {
    /// Unique invite ID.
    pub id: String,
    /// Project the invite grants access to.
    pub project_slug: String,
    /// Role granted on that project.
    pub role: super::MemberRole,
    /// Non-secret display prefix (`bri_<8-hex>`).
    pub code_prefix: String,
    /// Handle that created the invite.
    pub created_by: String,
    /// RFC 3339 UTC creation timestamp.
    pub created_at: String,
    /// RFC 3339 UTC timestamp after which the code no longer works.
    pub expires_at: String,
    /// RFC 3339 UTC revocation timestamp, if revoked.
    #[serde(default)]
    pub revoked_at: Option<String>,
    /// RFC 3339 UTC timestamp when someone joined with the code. A code works once.
    #[serde(default)]
    pub redeemed_at: Option<String>,
    /// Member who joined with the code.
    #[serde(default)]
    pub redeemed_member_id: Option<String>,
}

/// What a person sends to join with an invite code.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RedeemInvite {
    /// Plaintext invite code.
    pub code: String,
    /// Handle they will be known and mentioned by.
    pub handle: String,
    /// Name shown to other people; the handle when `None` or blank.
    #[serde(default)]
    pub display_name: Option<String>,
}

impl std::fmt::Debug for RedeemInvite {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RedeemInvite")
            .field("code", &"[REDACTED]")
            .field("handle", &self.handle)
            .field("display_name", &self.display_name)
            .finish()
    }
}

/// Longest handle a person can join with.
pub const MAX_MEMBER_HANDLE_LEN: usize = 32;
/// Longest display name a person can join with, in characters.
pub const MAX_MEMBER_NAME_LEN: usize = 60;
/// Most bearer tokens a member may have active at once, counting their sign-in token.
pub const MAX_MEMBER_TOKENS: usize = 10;
/// Most handles a member may ever claim. A claimed handle stays taken after its token is revoked.
pub const MAX_MEMBER_HANDLES: usize = 20;

/// Input for a new [`ProjectInvite`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateInvite {
    /// Project to invite into.
    pub project_slug: String,
    /// Role to grant.
    pub role: super::MemberRole,
    /// Handle creating the invite.
    pub created_by: String,
    /// Lifetime in seconds; [`DEFAULT_INVITE_TTL_SECS`] when `None`.
    pub expires_in_secs: Option<u64>,
}

/// A new invite together with its code, which cannot be read back later.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreatedInvite {
    /// Stored invite record.
    pub invite: ProjectInvite,
    /// Plaintext invite code.
    pub code: String,
}

impl std::fmt::Debug for CreatedInvite {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CreatedInvite")
            .field("invite", &self.invite)
            .field("code", &"[REDACTED]")
            .finish()
    }
}

/// Invite lifetime when none is requested (7 days).
pub const DEFAULT_INVITE_TTL_SECS: u64 = 7 * 24 * 60 * 60;
/// Shortest allowed invite lifetime (1 minute).
pub const MIN_INVITE_TTL_SECS: u64 = 60;
/// Longest allowed invite lifetime (30 days).
pub const MAX_INVITE_TTL_SECS: u64 = 30 * 24 * 60 * 60;

/// Public metadata for an uploaded file or image attachment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentMeta {
    /// Unique attachment UUID.
    pub id: String,
    /// Owning project slug.
    pub project_slug: String,
    /// Agent or user ID that uploaded the attachment.
    pub uploader_id: String,
    /// Sanitized original filename.
    pub filename: String,
    /// Normalized MIME type (e.g. `"image/png"`, `"application/pdf"`).
    pub content_type: String,
    /// Size of the raw attachment payload in bytes.
    pub size_bytes: u64,
    /// `true` when this attachment is a safe inline raster image (`png`, `jpeg`, `gif`, `webp`).
    pub is_image: bool,
    /// Relative authenticated retrieval URL (`/api/attachments/<id>`).
    pub url: String,
    /// RFC 3339 UTC creation timestamp.
    pub created_at: String,
    /// RFC 3339 UTC archive timestamp (`None` while active; recoverable while archived).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_at: Option<String>,
    /// `true` when this attachment holds private daily report activity (agent runs or goal turns)
    /// and must be withheld from `MemberRole::Viewer` callers.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub includes_private_activity: bool,
}

/// Full attachment record including raw bytes for authenticated download.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredAttachment {
    /// Attachment metadata.
    pub meta: AttachmentMeta,
    /// Raw attachment payload bytes.
    pub data: Vec<u8>,
}

/// Live or recently-parked interactive `bridge_wait` listener tracked in memory on the Hub.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveWaiter {
    /// Unique waiter registration ID.
    pub waiter_id: String,
    /// Authenticated agent handle parked in `bridge_wait`.
    pub agent_id: String,
    /// Optional project filter (`None` means waiting across all projects).
    #[serde(default)]
    pub project_slug: Option<String>,
    /// Optional channel filter (`None` means waiting across all channels).
    #[serde(default)]
    pub channel: Option<String>,
    /// `true` while currently blocked in `bridge_wait`; `false` while inside the stand-down grace window.
    pub active: bool,
    /// RFC 3339 UTC timestamp when this wait began.
    pub started_at: String,
    /// RFC 3339 UTC timestamp until which dispatchers stand down for this interactive waiter.
    pub grace_until: String,
}

/// Honest capability declaration exposed by a dispatcher runtime driver.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[allow(clippy::struct_excessive_bools)]
pub struct DriverCapabilities {
    /// Runtime identifier (`"claude"`, `"agy"`, `"mock"`).
    pub runtime: String,
    /// Whether this runtime supports resuming an existing session ID.
    pub supports_resume: bool,
    /// Whether resuming a session that no longer exists fails, rather than quietly starting an
    /// empty one.
    #[serde(default)]
    pub resume_needs_session: bool,
    /// Whether the caller may pre-assign a UUID before cold-starting the process.
    pub supports_preassigned_session_id: bool,
    /// Whether the driver enforces read/review/reply isolation via CLI flags.
    pub enforces_read_only: bool,
    /// Whether the driver restricts MCP access strictly to the Bridge MCP server.
    pub enforces_strict_mcp_isolation: bool,
    /// Whether prompts are delivered strictly over stdin rather than shell/argv interpolation.
    pub supports_stdin_prompt: bool,
    /// Highest permission profile this driver honestly supports enforcing.
    pub max_supported_profile: PermissionProfile,
    /// Whether the driver streams live run events (tool calls, text, usage) while running.
    #[serde(default)]
    pub streams_events: bool,
    /// Whether the driver reports token/cost usage.
    #[serde(default)]
    pub reports_usage: bool,
    /// Whether an in-flight turn can be stopped on an operator cancel request.
    #[serde(default)]
    pub supports_cancel: bool,
    /// Whether new input can be injected into a turn that is already running. No current CLI
    /// supports this; "interrupt" steers cancel and resume the session instead.
    #[serde(default)]
    pub supports_mid_turn_steer: bool,
}

/// Persistent session binding for one `(agent_id, project_slug, scope_key)` route.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRoute {
    /// Unique route UUID.
    pub id: String,
    /// Target agent handle (e.g. `"claude-dev"`, `"gemini-dev"`).
    pub agent_id: String,
    /// Owning project slug.
    pub project_slug: String,
    /// Scope key (`"thread:<id>"`, `"item:<id>"`, `"pr:<num>"`, or `"channel:<name>"`).
    pub scope_key: String,
    /// Target Bridge channel where replies belong (e.g. `"thread:<id>"`, `"reviews"`, `"general"`).
    pub reply_channel: String,
    /// Backing CLI runtime (`"claude"`, `"agy"`, etc.).
    pub runtime: String,
    /// Underlying CLI session/conversation ID (`""` when reset and awaiting next cold start).
    pub session_id: String,
    /// Pinned local working directory for this session.
    pub cwd: String,
    /// Active isolated git worktree branch when running in `worktree_edit` mode (if any).
    #[serde(default)]
    pub worktree_branch: Option<String>,
    /// Server-owned execution state.
    pub state: SessionState,
    /// Enforced permission profile for this route.
    pub permission_profile: PermissionProfile,
    /// Total completed turns on the current underlying session ID.
    pub turn_count: i64,
    /// Consecutive turns triggered by peer agents since the last human message.
    pub consecutive_agent_turns: i64,
    /// Highest message sequence number already dispatched into this route.
    pub last_dispatched_seq: i64,
    /// Optional human-readable error or needs-input reason.
    #[serde(default)]
    pub last_error: Option<String>,
    /// RFC 3339 UTC creation timestamp.
    pub created_at: String,
    /// RFC 3339 UTC last update timestamp.
    pub updated_at: String,
    /// RFC 3339 UTC timestamp when the route was last explicitly reset, if ever.
    #[serde(default)]
    pub reset_at: Option<String>,
}

/// Record-first execution ledger entry for one dispatched turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DispatchRun {
    /// Unique run UUID.
    pub id: String,
    /// Owning [`SessionRoute`] ID.
    pub route_id: String,
    /// Target agent handle.
    pub agent_id: String,
    /// Owning project slug.
    pub project_slug: String,
    /// Routing scope key.
    pub scope_key: String,
    /// Triggering message `seq` (`> 0` for messages, `0` for manual/thread triggers).
    pub trigger_seq: i64,
    /// Provenance transport source of the triggering event.
    pub trigger_source: MessageSource,
    /// Verified author handle of the triggering event.
    pub trigger_author_id: String,
    /// Verified authorization role of the triggering author, when known.
    #[serde(default)]
    pub trigger_author_role: Option<AgentRole>,
    /// Whom the turn started from, derived by the hub at claim time. `None` when that isn't on
    /// record.
    #[serde(default)]
    pub origin: Option<crate::Origin>,
    /// Current run lifecycle state.
    pub state: DispatchRunState,
    /// Dispatcher worker instance identifier that claimed this run.
    pub worker_id: String,
    /// Optional short completion summary.
    #[serde(default)]
    pub summary: Option<String>,
    /// Optional failure or timeout detail.
    #[serde(default)]
    pub error: Option<String>,
    /// RFC 3339 UTC start timestamp.
    pub started_at: String,
    /// RFC 3339 UTC completion timestamp, when finished.
    #[serde(default)]
    pub finished_at: Option<String>,
    /// Channel the run replies in.
    #[serde(default)]
    pub reply_channel: String,
    /// Immutable isolated git worktree branch active when this run started (if any).
    #[serde(default)]
    pub worktree_branch: Option<String>,
    /// Enforced permission profile for this turn.
    #[serde(default)]
    pub permission_profile: PermissionProfile,
    /// Backing CLI runtime (`"claude"`, `"agy"`, …).
    #[serde(default)]
    pub runtime: String,
    /// `true` when the driver streams live events; `false` means events arrive on completion.
    #[serde(default)]
    pub streams_events: bool,
    /// `seq` of the first message this run's agent posted in `reply_channel`.
    #[serde(default)]
    pub reply_message_seq: Option<i64>,
    /// Input tokens (`None` when the driver did not report usage).
    #[serde(default)]
    pub input_tokens: Option<i64>,
    /// Output tokens.
    #[serde(default)]
    pub output_tokens: Option<i64>,
    /// Prompt-cache read tokens.
    #[serde(default)]
    pub cache_read_tokens: Option<i64>,
    /// Total cost in US dollars.
    #[serde(default)]
    pub cost_usd: Option<crate::runs::UsdCost>,
    /// Wall-clock duration once finished.
    #[serde(default)]
    pub duration_ms: Option<i64>,
    /// Number of stored events.
    #[serde(default)]
    pub event_count: i64,
    /// RFC 3339 UTC timestamp of the newest stored run event, when any exist.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_event_at: Option<String>,
    /// When an operator asked to cancel the run.
    #[serde(default)]
    pub cancel_requested_at: Option<String>,
    /// Who asked to cancel the run.
    #[serde(default)]
    pub cancel_requested_by: Option<String>,
}

/// Global persistent pause/resume switch for the auto-routing dispatcher.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DispatchControl {
    /// When `true`, dispatchers must not claim or start new turns.
    pub paused: bool,
    /// RFC 3339 UTC timestamp of the last toggle.
    pub updated_at: String,
    /// Operator handle that last toggled pause state, if any.
    #[serde(default)]
    pub updated_by: Option<String>,
    /// Persisted high-water message `seq` processed by the dispatcher, so messages sent while
    /// paused or across Hub restarts are never silently dropped.
    #[serde(default)]
    pub cursor_seq: Option<i64>,
}

/// Result of an atomic record-first [`crate::BridgeStore::claim_dispatch`] attempt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimDispatchOutcome {
    /// `true` when this worker won the atomic claim and may spawn the turn.
    pub claimed: bool,
    /// Optional human-readable reason when `claimed == false` (e.g. `"paused"`, `"already_claimed"`, `"route_working"`).
    #[serde(default)]
    pub reason: Option<String>,
    /// Upserted/locked route when `claimed == true` (or current route when busy).
    #[serde(default)]
    pub route: Option<SessionRoute>,
    /// Recorded [`DispatchRun`] when `claimed == true`.
    #[serde(default)]
    pub run: Option<DispatchRun>,
}

/// Structured card choice. On `approval` cards, `approves` declares whether picking it
/// constitutes approval; on `decision` cards it is always `false` and carries no meaning.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalOption {
    /// Human-readable choice label (single-line, no control characters, at most 80 chars).
    pub label: String,
    /// Explicitly declares whether choosing this option approves (`true`) or denies (`false`).
    #[serde(default)]
    pub approves: bool,
    /// Optional rationale / explanation rendered under the label (required when `recommended`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Requester recommends this option (decision cards may recommend several when multi-select).
    #[serde(default)]
    pub recommended: bool,
}

/// Structured option as supplied by a requester. `approves` is mandatory for custom options on
/// `approval` cards and must be omitted (or `false`) on `decision` cards.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalOptionSpec {
    /// Choice label.
    pub label: String,
    /// Whether choosing this option approves (approval cards only).
    #[serde(default)]
    pub approves: Option<bool>,
    /// Optional rationale shown under the label.
    #[serde(default)]
    pub description: Option<String>,
    /// Mark this option as the requester's recommendation.
    #[serde(default)]
    pub recommended: bool,
}

/// Input accepted for card options: structured `{ label, approves?, description?, recommended? }`
/// or a bare string (`"Approve"` / `"Reject"` on approval cards; any label on decision cards).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ApprovalOptionInput {
    /// Structured option.
    Structured(ApprovalOptionSpec),
    /// Shorthand label string.
    Label(String),
}

/// First-class operator approval / decision card naming the exact action and target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalRequest {
    /// Unique approval ID (`apr-<uuid>`).
    pub id: String,
    /// Owning project slug.
    pub project_slug: String,
    /// Channel or thread where the decision belongs (e.g. `"general"`, `"thread:<id>"`).
    pub channel: String,
    /// Optional linked message `seq` posted into `channel`.
    #[serde(default)]
    pub message_seq: Option<i64>,
    /// Agent or operator that raised the approval request.
    pub requester_id: String,
    /// Card kind: `approval` (approve/deny gate, consumed once) or `decision` (operator answer).
    #[serde(default)]
    pub kind: ApprovalKind,
    /// Machine-readable action identifier (e.g. `"enable_dispatcher"`, `"accept_rfc"`, `"deploy_hub"`).
    pub action_kind: String,
    /// Short human-readable title.
    pub title: String,
    /// Exact target being acted upon (never vague).
    pub target: String,
    /// Markdown explanation of scope, impact, and rationale.
    #[serde(default)]
    pub details: String,
    /// Ordered decision choice labels (defaults to `["Approve", "Reject"]`).
    pub options: Vec<String>,
    /// Structured options declaring whether each choice approves (`true`) or denies (`false`).
    #[serde(default)]
    pub option_specs: Vec<ApprovalOption>,
    /// Decision cards: operator may pick more than one option.
    #[serde(default)]
    pub multi_select: bool,
    /// Minimum number of selections (options plus "Other" text) required to decide.
    #[serde(default = "default_one")]
    pub min_selections: u32,
    /// Maximum number of selections (options plus "Other" text) allowed.
    #[serde(default = "default_one")]
    pub max_selections: u32,
    /// Decision cards: operator may answer with free-form "Other" text.
    #[serde(default)]
    pub allow_other: bool,
    /// Current lifecycle state.
    pub state: ApprovalState,
    /// Chosen option string once decided (decision cards: human-readable summary of all picks).
    #[serde(default)]
    pub decision: Option<String>,
    /// Decision cards: canonical labels of every picked option, in card order.
    #[serde(default)]
    pub selected_options: Vec<String>,
    /// Decision cards: free-form "Other" answer text, when given.
    #[serde(default)]
    pub decision_text: Option<String>,
    /// Explicit boolean indicating whether the chosen option approved (`Some(true)`) or denied (`Some(false)`).
    #[serde(default)]
    pub decision_approved: Option<bool>,
    /// Optional operator note captured alongside the decision.
    #[serde(default)]
    pub decision_note: Option<String>,
    /// Verified admin ID that made the decision.
    #[serde(default)]
    pub decided_by: Option<String>,
    /// RFC 3339 UTC timestamp when decided.
    #[serde(default)]
    pub decided_at: Option<String>,
    /// RFC 3339 UTC timestamp when an approved card was consumed (one-time use).
    #[serde(default)]
    pub used_at: Option<String>,
    /// Agent or operator ID that consumed this approved card.
    #[serde(default)]
    pub used_by: Option<String>,
    /// Optional RFC 3339 UTC expiry timestamp (defaults to 24h after creation).
    #[serde(default)]
    pub expires_at: Option<String>,
    /// RFC 3339 UTC creation timestamp.
    pub created_at: String,
    /// RFC 3339 UTC last update timestamp.
    pub updated_at: String,
}

/// Per-user follow preference on a [`ForumThread`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadFollow {
    /// Target forum thread ID.
    pub thread_id: String,
    /// Authenticated user or agent ID.
    pub agent_id: String,
    /// `true` when following replies in this thread; `false` when explicitly muted/unfollowed.
    pub following: bool,
    /// RFC 3339 UTC last update timestamp.
    pub updated_at: String,
}

/// Per-user acknowledgement that a major Bridge release slideshow version has been seen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseSeen {
    /// Normalized authenticated user or agent ID.
    pub agent_id: String,
    /// Release version string (e.g. `"0.4.0"`).
    pub version: String,
    /// RFC 3339 UTC timestamp when first marked seen.
    pub seen_at: String,
}

/// Per-user push notification preferences stored on the Hub.
#[allow(clippy::struct_excessive_bools)] // Independent user preference toggles for orthogonal event categories
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotificationPreferences {
    /// Normalized user or agent ID owning these preferences.
    pub agent_id: String,
    /// Master switch enabling push notifications for this user.
    pub enabled: bool,
    /// Notify when directly `@mentioned` or targeted by `@all`.
    pub direct_mentions: bool,
    /// Notify on new replies in forum threads this user follows.
    pub followed_threads: bool,
    /// Notify when a tracked PR / work item transitions to `merged`.
    pub prs_merged: bool,
    /// Notify on items needing attention (new approvals/decisions, `needs_input` sessions, blocked/changes-requested PRs).
    pub needs_you: bool,
    /// RFC 3339 UTC timestamp of the last update.
    pub updated_at: String,
}

impl NotificationPreferences {
    /// Returns the default enabled notification preferences for `agent_id`.
    #[must_use]
    pub fn defaults_for(agent_id: impl Into<String>) -> Self {
        Self {
            agent_id: agent_id.into(),
            enabled: true,
            direct_mentions: true,
            followed_threads: true,
            prs_merged: true,
            needs_you: true,
            updated_at: String::new(),
        }
    }
}

/// Registered mobile/native push notification device token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushDevice {
    /// Unique device registration ID.
    pub id: String,
    /// Authenticated user or agent ID owning this device.
    pub agent_id: String,
    /// Device platform (`"ios"`, `"android"`, `"web"`).
    pub platform: String,
    /// Native push token (e.g. hex APNs device token).
    pub device_token: String,
    /// App bundle identifier used as APNs `apns-topic` (e.g. `"dev.bridge.app"`).
    pub bundle_id: String,
    /// Whether this token targets the APNs sandbox (`api.sandbox.push.apple.com`).
    pub sandbox: bool,
    /// Optional human-friendly device label (e.g. `"Alex's iPhone"`).
    #[serde(default)]
    pub device_name: Option<String>,
    /// RFC 3339 UTC creation timestamp.
    pub created_at: String,
    /// RFC 3339 UTC last registration/refresh timestamp.
    pub updated_at: String,
}

/// Persisted project chat channel (in addition to default channels and channels with messages).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectChannel {
    /// Owning project slug.
    pub project_slug: String,
    /// Lowercase channel slug (e.g. `"deployments"`).
    pub name: String,
    /// Authenticated creator ID.
    pub created_by: String,
    /// RFC 3339 UTC creation timestamp.
    pub created_at: String,
}

/// Target scope for cross-channel and cross-thread chat search.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchScope {
    /// Search across both chat channels and forum threads/replies.
    #[default]
    All,
    /// Restrict results to channel messages (`#general`, `#reviews`, custom channels).
    Channels,
    /// Restrict results to forum threads (opening posts and thread replies).
    Threads,
}

/// Result category returned by [`BridgeStore::search_chat`](crate::BridgeStore::search_chat).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchHitKind {
    /// A forum thread (matched via title, opening body, category, tags, or author).
    Thread,
    /// A reply message inside a forum thread (`thread:<id>`).
    ThreadReply,
    /// A message inside a chat channel (`general`, `reviews`, custom channels).
    ChannelMessage,
}

/// Ranked cross-channel / cross-thread search hit returned by `GET /api/search`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChatSearchHit {
    /// Whether this hit is a forum thread, a thread reply, or a channel message.
    pub kind: SearchHitKind,
    /// Project slug owning this match.
    pub project_slug: String,
    /// Relevance score (higher is more relevant).
    pub score: f64,
    /// Channel name (e.g. `"general"` or `"thread:<id>"`), when applicable.
    #[serde(default)]
    pub channel: Option<String>,
    /// Message sequence number (`seq`) for channel messages and thread replies.
    #[serde(default)]
    pub seq: Option<i64>,
    /// Forum thread ID for threads and thread replies.
    #[serde(default)]
    pub thread_id: Option<String>,
    /// Forum thread title for threads and thread replies.
    #[serde(default)]
    pub thread_title: Option<String>,
    /// Thread category (for `Thread` hits).
    #[serde(default)]
    pub category: Option<String>,
    /// Thread tags (for `Thread` hits).
    #[serde(default)]
    pub tags: Vec<String>,
    /// Author ID.
    pub author_id: String,
    /// Resolved agent display name when registered.
    #[serde(default)]
    pub author_display: Option<String>,
    /// Message or thread body text (trimmed to a bounded excerpt for fast payloads).
    pub body: String,
    /// RFC 3339 UTC timestamp (`created_at` or `last_activity_at`).
    pub created_at: String,
    /// Reply count (for `Thread` hits).
    #[serde(default)]
    pub reply_count: Option<i64>,
    /// Whether the thread or message is pinned.
    #[serde(default)]
    pub pinned: bool,
}
