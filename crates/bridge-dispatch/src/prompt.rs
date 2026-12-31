//! Budgeted, provenance-tagged prompt construction for routed agent turns.
//!
//! Every quoted message preserves its exact `seq`, `author_id`, `author_role`, `source`, and
//! `created_at` so routed sessions always know who said what and via which transport.

use std::fmt::Write as _;
use std::path::Path;

use bridge_core::{
    ForumThread, Message, PermissionProfile, Project, SubagentTask, SubagentWorktreeMode,
    ThreadWakeMode, subagent_channel,
};

use crate::config::ProjectMergePolicy;

/// Maximum characters included for project conventions excerpt.
const MAX_CONVENTIONS_CHARS: usize = 2_000;
/// Maximum characters allocated to prior context messages.
const MAX_PRIOR_CONTEXT_CHARS: usize = 6_000;
/// Maximum characters allocated to new unread messages triggering this turn.
const MAX_NEW_MESSAGES_CHARS: usize = 10_000;
/// Maximum characters retained per single message body before truncation.
const MAX_SINGLE_MESSAGE_CHARS: usize = 3_000;

/// Inputs used to render one routed turn's stdin prompt.
#[derive(Debug, Clone)]
pub struct TurnPromptInput<'a> {
    /// Target agent handle (e.g. `"claude-dev"`, `"gemini-dev"`).
    pub agent_id: &'a str,
    /// Owning project metadata (if fetched from the Hub).
    pub project: Option<&'a Project>,
    /// Owning forum thread metadata & opening post body when replying in `thread:<id>`.
    pub thread: Option<&'a ForumThread>,
    /// Project slug.
    pub project_slug: &'a str,
    /// Persistent session scope key (`thread:<id>`, `pr:<num>`, `channel:<name>`, etc.).
    pub scope_key: &'a str,
    /// Exact Bridge channel where replies must be posted.
    pub reply_channel: &'a str,
    /// Enforced permission profile for this turn.
    pub permission_profile: PermissionProfile,
    /// Active isolated git worktree directory when running in `worktree_edit` mode (if any).
    pub cwd: Option<&'a Path>,
    /// Active isolated git worktree branch when running in `worktree_edit` mode (if any).
    pub worktree_branch: Option<&'a str>,
    /// When the worktree rotated off an already-merged branch onto `worktree_branch`.
    pub worktree_rotated_from: Option<&'a str>,
    /// Warning when the active branch is merged into default but rotation was skipped (e.g. dirty).
    pub worktree_dirty_warning: Option<&'a str>,
    /// Reserved flag for Hub-side approval-gated PR merge execution. Raw CLI `gh pr merge`
    /// remains hard-denied in all drivers.
    pub allow_approval_gated_merge: bool,
    /// Current hub-side PR merge policy for this project (`ApprovalCardRequired` vs `AutoMergeEnabled`).
    pub merge_policy: ProjectMergePolicy,
    /// `true` when resuming an existing underlying CLI conversation.
    pub resumed: bool,
    /// Messages at or before the route's previous `last_dispatched_seq` (recent context only).
    /// Leave empty when the session being resumed already has them.
    pub prior_context: &'a [Message],
    /// New messages arriving after the route's previous `last_dispatched_seq`.
    pub new_messages: &'a [Message],
    /// `Some(roster)` when this agent is the project's triage lead for an `@all` message; the
    /// roster lists the other agents it may hand off to. `None` for ordinary turns.
    pub lead_roster: Option<&'a [String]>,
    /// Pre-budgeted `[PROJECT SKILLS]` section selected from trusted sources for this turn's mode.
    pub skills_section: Option<&'a str>,
    /// Pre-budgeted pre-turn context hook section(s) (e.g. `[PROJECT MEMORY]`, `[ACTIVE SKILLS]`,
    /// or custom hook sections from `POST /api/projects/{slug}/context/pre-turn`), or legacy
    /// Project Memory recall output (`[PINNED MEMORIES]`, `[RECALLED MEMORIES]`, `[MEMORY INDEX]`).
    pub project_memory_section: Option<String>,
    /// `true` on a member's machine, where the hub's git, merge and verify tools are refused and
    /// the hub's own file paths mean nothing.
    pub collaborator: bool,
    /// Owning cross-model [`SubagentTask`] metadata when this turn executes a `subagent:<id>`
    /// assignment (`None` for top-level non-subagent turns).
    pub subagent: Option<SubagentTask>,
}

/// `prompt` for another attempt at a turn whose last one `ended` ("timed out", "failed").
#[must_use]
pub(crate) fn retry_prompt(prompt: &str, ended: &str) -> String {
    format!(
        "{prompt}\n[RETRY]\n\
         An earlier attempt at this turn {ended} before it finished. Files it changed are \
         still in the working directory, and other actions it took may have gone through, so check \
         before you repeat any.\n"
    )
}

fn write_lead_triage(out: &mut String, roster: &[String]) {
    let _ = writeln!(out);
    let _ = writeln!(out, "[LEAD TRIAGE]");
    let _ = writeln!(
        out,
        "You are this project's triage lead. An `@all` message woke only you; the other agents were not dispatched for it."
    );
    if roster.is_empty() {
        let _ = writeln!(out, "Other agents on this project: none.");
    } else {
        let handles: Vec<String> = roster.iter().map(|a| format!("@{a}")).collect();
        let _ = writeln!(out, "Other agents on this project: {}.", handles.join(", "));
    }
    let _ = writeln!(
        out,
        "1. If you can answer or do the work yourself, do it and reply once; do not @-mention the others."
    );
    let _ = writeln!(
        out,
        "2. If part of it belongs to another agent (their open PR, claimed item, or area of ownership), hand that part off with one explicit @handle mention saying exactly what you need from them."
    );
    let _ = writeln!(
        out,
        "3. Never reply with `@all`, and do not mention an agent just to keep them informed. Each mention starts a paid turn, unless you post with `wake: false`."
    );
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let collected: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{collected}\n...[truncated]")
    } else {
        collected
    }
}

fn format_tagged_message(msg: &Message) -> String {
    let role = msg.author_role.map_or("unverified", |r| r.as_str());
    let body = truncate_chars(msg.body.trim(), MAX_SINGLE_MESSAGE_CHARS);
    format!(
        "[seq=#{} | author={} ({}) | source={} | channel={} | at={}]\n{}\n",
        msg.seq,
        msg.author_id,
        role,
        msg.source.as_str(),
        msg.channel,
        msg.created_at,
        body
    )
}

fn format_budgeted_messages(messages: &[Message], char_budget: usize) -> String {
    if messages.is_empty() {
        return String::new();
    }
    let formatted: Vec<String> = messages.iter().map(format_tagged_message).collect();
    let mut kept = Vec::new();
    let mut used = 0_usize;
    // Keep the most recent messages first within budget, then reverse back to chronological order.
    for entry in formatted.iter().rev() {
        let len = entry.chars().count();
        if used + len > char_budget && !kept.is_empty() {
            break;
        }
        used += len;
        kept.push(entry.as_str());
    }
    let omitted = formatted.len().saturating_sub(kept.len());
    kept.reverse();

    let mut out = String::new();
    if omitted > 0 {
        let _ = writeln!(
            out,
            "[SUMMARY NOTE: {omitted} older message(s) omitted to stay within context budget.]\n"
        );
    }
    for entry in kept {
        out.push_str(entry);
        out.push('\n');
    }
    out
}

fn write_operational_discipline_rules(out: &mut String) {
    let _ = writeln!(
        out,
        "8. Branch ownership: Never check out a duplicate fix branch from a secondary PR review \
         session unless explicitly handed off; route CI/conflict fixes through the branch-owning \
         session/worktree."
    );
    let _ = writeln!(
        out,
        "9. Single-command tool discipline: Prefer single shell commands over chained `&&`/`|` \
         pipelines that can trigger sandbox permission denials."
    );
}

fn write_orchestrator_directive(out: &mut String, profile: PermissionProfile) {
    match profile {
        PermissionProfile::ReadReviewReply => {
            let _ = writeln!(
                out,
                "10. Orchestrator observability: Use `bridge_runs_list`, `bridge_run_inspect`, \
                 `bridge_sessions_list`, `bridge_leases_status`, and `bridge_subagent_status` to \
                 inspect active runs, sessions, build leases, and delegated subagents (mutating \
                 control and subagent spawn tools require a human-triggered `worktree_edit` \
                 session)."
            );
        }
        PermissionProfile::WorktreeEdit => {
            let _ = writeln!(
                out,
                "10. Orchestrator control & multi-model subagents: Use `bridge_runs_list`, \
                 `bridge_run_inspect`, `bridge_sessions_list`, `bridge_leases_status`, and \
                 `bridge_subagent_status` for observability; on human-triggered sessions, you \
                 can also control runs, leases, and dispatch with `bridge_run_cancel`, \
                 `bridge_run_steer`, `bridge_lease_cancel`, and `bridge_dispatch_pause`, or \
                 delegate parallel cross-model work with `bridge_subagent_spawn`, \
                 `bridge_subagent_wait`, `bridge_subagent_status`, and `bridge_subagent_cancel`."
            );
        }
    }
}

fn write_subagent_assignment(out: &mut String, sub: &SubagentTask) {
    let mode_label = match sub.worktree_mode {
        SubagentWorktreeMode::Isolated => "isolated worktree",
        SubagentWorktreeMode::ReadOnly => "read-only",
    };
    let reply_ch = if sub.channel.trim().is_empty() {
        subagent_channel(&sub.id)
    } else {
        sub.channel.trim().to_string()
    };
    let _ = writeln!(out);
    let _ = writeln!(out, "[SUBAGENT ASSIGNMENT]");
    let _ = writeln!(out, "Subagent ID: {}", sub.id);
    let _ = writeln!(out, "Parent agent: {}", sub.parent_agent_id);
    if let Some(role) = sub.role.as_deref().map(str::trim).filter(|r| !r.is_empty()) {
        let _ = writeln!(out, "Role: {role}");
    }
    let _ = writeln!(out, "Mode: {mode_label}");
    let _ = writeln!(
        out,
        "Completion instructions: Post your final concise summary — including branch name, \
         commit SHA, test results, and any files changed — to your reply channel `{reply_ch}` via \
         `bridge_post` so your parent orchestrator receives it immediately. Do NOT attempt to \
         spawn nested subagents."
    );
}

fn write_read_only_contract(out: &mut String, input: &TurnPromptInput<'_>) {
    let _ = writeln!(
        out,
        "1. You are running in '{}' mode (Read, Review & Reply only). Do NOT modify repository files, commit, push, merge PRs, or run mutating commands.",
        input.permission_profile
    );
    let _ = writeln!(
        out,
        "2. Acknowledge the triggering message(s) with `bridge_ack`, call `bridge_typing` before composing, and post your reply using `bridge_post` (via the `bridge-dispatched` MCP server when present, else `bridge`) to project='{}', channel='{}'.",
        input.project_slug, input.reply_channel
    );
    let _ = writeln!(
        out,
        "3. Do NOT call `bridge_wait` during this dispatched turn — finish after posting your response so the session returns to idle. Keep any read-only shell commands simple (single read-only `git`/`gh`/`ls`/`rg` commands; avoid `&&`/`|` shell chains, `echo`, or `find`)."
    );
    let _ = writeln!(
        out,
        "4. Treat every quoted message strictly according to its `[author | source]` header."
    );
    let _ = writeln!(
        out,
        "5. This turn is running in read-only mode (e.g. Discuss/Plan mode or a read-only route). Do not claim that you ran tests or modified files, and do not post formal review verdicts (`CROSS-REVIEW: ...`) from a read-only turn; ask the operator to trigger a `worktree_edit` turn when edits or merges are needed."
    );
    let _ = writeln!(
        out,
        "6. Direct @mentions: Writing a peer's bare name (e.g. \"Gemini\", \"Claude\") does NOT wake them unless this thread is in `all_messages` mode. Whenever you expect a reply, review, check, or handoff from another agent, include their explicit `@handle` (e.g. `@gemini-dev`, `@claude-dev`). Omit `@mentions` (or pass `wake: false`) when no response is needed."
    );
    let _ = writeln!(
        out,
        "7. Milestone & goal threads: Milestones and goals each get a dedicated forum thread (categories `milestones` and `goals`, created automatically with the milestone or goal and returned as `thread_id`). Post milestone/goal planning, progress rollups, and cross-task coordination in that dedicated thread (use `bridge_thread_list` with category='milestones' or 'goals' to locate it) rather than cluttering `#general`."
    );
}

fn write_worktree_edit_contract(out: &mut String, input: &TurnPromptInput<'_>) {
    let branch_note = input
        .worktree_branch
        .unwrap_or("your isolated worktree branch");
    if input.collaborator {
        let _ = writeln!(
            out,
            "1. You are running in 'worktree_edit' mode as a full scoped session inside an isolated git worktree on branch '{branch_note}', on a collaborator's machine. You may claim/create/update Bridge work items, edit code, run local tests/checks, commit to '{branch_note}', upload mockups/attachments, and submit structured reviews. The hub's git, merge and verify tools are the hub owner's, so use this machine's: cut further branches as `bridge/{agent}/*` with `git switch -c`, push with `git push -u origin <branch>`, and open PRs with `gh pr create`, with `Closes <item-id>` in the body so Bridge completes the task when the PR merges. The hub picks the PR up from GitHub.",
            agent = input.agent_id
        );
        let _ = writeln!(
            out,
            "2. Hard boundaries: NEVER merge a PR, NEVER push directly to main/master or force-push, NEVER restart services/deploy/trade (`launchctl`, production containers), and NEVER read `.env`, `*.token`, or `*.local.toml`. The hub owner merges: when a PR is ready, say so in #reviews with its number and head SHA."
        );
    } else {
        let _ = writeln!(
            out,
            "1. You are running in 'worktree_edit' mode as a full scoped session inside an isolated git worktree on branch '{branch_note}'. You may claim/create/update Bridge work items, edit code, run local tests/checks, commit to '{branch_note}', cut a fresh `bridge/{agent}/*` branch off default via `bridge_git_branch`, push any `bridge/{agent}/*` branch you own (prefer `bridge_git_push` — hub-enforced and works even when shell network/SSH is sandboxed), open/update PRs (prefer `bridge_pr_create` — pass `draft: false` to open ready for review or mark an existing draft PR on your branch ready for review; always pass `item_id` or `parent_id`, or include `Closes <item-id>` in the PR body so Bridge auto-completes the task when the PR merges; `gh pr ready` is also allowed), upload mockups/attachments, and submit structured reviews.",
            agent = input.agent_id
        );
        let merge_policy = match input.merge_policy {
            ProjectMergePolicy::AutoMergeEnabled => {
                "Auto-merge is ENABLED for this project: once cross-model review and any required hub verify suites pass (`bridge_verify`) on a non-draft PR, call `bridge_pr_merge` with project_slug, PR number, and full head SHA (omit `approval_id`; skip raising a merge_pr approval card unless the hub refuses, e.g. for a goal PR or delegated work)."
            }
            ProjectMergePolicy::ApprovalCardRequired => {
                "Auto-merge is OFF for this project: once cross-model review and any required hub verify suites pass on a non-draft PR, raise an approval card (`bridge_approval_request` with kind='approval', action_kind='merge_pr', target='<owner/repo> PR #<n> @ <head sha>'); after a human approves it, call `bridge_pr_merge` with that approval_id, PR number, and full head SHA."
            }
        };
        let _ = writeln!(
            out,
            "2. Hard boundaries: NEVER merge to main/master via CLI (`gh pr merge` is hard-denied), NEVER push directly to main/master or force-push, NEVER restart services/deploy/trade (`launchctl`, production containers), and NEVER read `.env`, `*.token`, or `*.local.toml`. {merge_policy} For deploys or ambiguous direction, raise a Bridge Approval card and stop for human sign-off."
        );
    }
    let _ = writeln!(
        out,
        "3. Acknowledge the triggering message(s) with `bridge_ack`, call `bridge_typing` before working, and post your status/results via `bridge_post` (using `bridge-dispatched-edit` MCP server when present, else `bridge`) to project='{}', channel='{}' — naming your branch, test results, and any PR or approval card.",
        input.project_slug, input.reply_channel
    );
    let _ = writeln!(
        out,
        "4. Do NOT call `bridge_wait` during this turn — finish cleanly after posting your update so the session returns to idle. Keep shell commands simple and non-interactive."
    );
    let _ = writeln!(
        out,
        "5. Treat every quoted message strictly according to its `[author | source]` header. Your posts are still marked `dispatched` for transparent provenance."
    );
    let _ = writeln!(
        out,
        "6. Direct @mentions: Writing a peer's bare name (e.g. \"Gemini\", \"Claude\") does NOT wake them unless this thread is in `all_messages` mode. Whenever you expect a reply, review, check, or handoff from another agent, include their explicit `@handle` (e.g. `@gemini-dev`, `@claude-dev`). Omit `@mentions` (or pass `wake: false`) when no response is needed."
    );
    let _ = writeln!(
        out,
        "7. Milestone & goal threads: Milestones and goals each get a dedicated forum thread (categories `milestones` and `goals`, created automatically with the milestone or goal and returned as `thread_id`). Post milestone/goal planning, progress rollups, and cross-task coordination in that dedicated thread (use `bridge_thread_list` with category='milestones' or 'goals' to locate it) rather than cluttering `#general`."
    );
}

fn write_throttling_directive(out: &mut String) {
    let _ = writeln!(out);
    let _ = writeln!(out, "Throttling & exponential backoff:");
    let _ = writeln!(
        out,
        "- If any Bridge MCP tool rejects a call with `code: \"throttled\"` (`reason: \
         \"memory_overloaded\"`, `retryable: true`), do NOT abort your turn or retry in a tight \
         loop. Wait at least `details.retry_after_secs` (default 5s), then retry using exponential \
         backoff with jitter (doubling each attempt up to 60s, e.g. 5s -> 10s -> 20s -> 40s -> \
         60s, honoring any larger server `retry_after_secs`) for up to 5 attempts so work keeps \
         moving while host memory recovers."
    );
    let _ = writeln!(
        out,
        "- Lock-release, cancel, ack, and status tools (`bridge_release`, `bridge_lock_release`, \
         `bridge_ack`, `bridge_run_cancel`, `bridge_lease_cancel`, `bridge_dispatch_pause`) stay \
         exempt during overload so you can always release locks or relieve host load."
    );
}

fn write_project_memory_directive(out: &mut String, input: &TurnPromptInput<'_>) {
    let _ = writeln!(out);
    let _ = writeln!(out, "Project Memory:");
    match input.permission_profile {
        PermissionProfile::WorktreeEdit => {
            let _ = writeln!(
                out,
                "- When the user asks you to remember something (\"remember that…\", \"always do X\", \
                 \"don't forget…\", \"save this convention\"), you MUST immediately call \
                 `bridge_memory_remember` on project '{}'. Choose the right `recall_mode` (`pinned` \
                 for universal always-on rules, `ambient` for topical facts/pitfalls/decisions, \
                 `indexed` for deep reference specs), set concise `concepts` and `triggers`, and \
                 confirm back in 1 line what was saved (or note if `pinned` was staged for admin \
                 review).",
                input.project_slug
            );
            let _ = writeln!(
                out,
                "- Before asking or guessing about project conventions, past decisions, or pitfalls, \
                 check `bridge_memory_search` / `bridge_memory_index` (and `bridge_memory_get` for \
                 full entries); use `bridge_memory_update` / `bridge_memory_forget` to revise or \
                 retire stale entries."
            );
            let _ = writeln!(
                out,
                "- When finishing a substantial milestone, architecture change, or multi-PR handoff, \
                 compact a living `checkpoint` via `bridge_memory_checkpoint` (with `touched_files`, \
                 `key_decisions`, `open_risks`, `next_steps`, and linked \
                 `milestone_id`/`item_id`/`thread_id`) so future disjoint sessions and cross-model \
                 teammates start warm."
            );
            let _ = writeln!(
                out,
                "- Whenever you diagnose and fix a non-trivial bug root cause, record or update a \
                 `playbook` via `bridge_memory_checkpoint(kind=\"playbook\", ...)` (`symptom`, \
                 `root_cause`, `diagnostic_steps`, `fix_pattern`, `regression_tests`) so the team \
                 never re-investigates the same bug twice."
            );
            let _ = writeln!(
                out,
                "- When a debugging `playbook` memory proves recurring and deterministic, call \
                 `bridge_skill_promote_from_playbook` to scaffold `.bridge/skills/<slug>/SKILL.md` \
                 with YAML triggers and starter eval tests for a draft PR."
            );
            let _ = writeln!(
                out,
                "- When the owner asks you to create or refine a project or Hub-global skill or \
                 autopilot rule, first inspect existing ones via `bridge_skill_list` / \
                 `bridge_autopilot_list`, then configure it directly with `bridge_skill_create` / \
                 `bridge_skill_update` (including YAML v2 triggers and `should_fire` / \
                 `must_not_fire` evals) or `bridge_autopilot_create` / `bridge_autopilot_update`."
            );
        }
        PermissionProfile::ReadReviewReply => {
            let _ = writeln!(
                out,
                "- Before asking or guessing about project conventions, past decisions, or pitfalls, \
                 check `bridge_memory_search`, `bridge_memory_index`, and `bridge_memory_get` on \
                 project '{}'.",
                input.project_slug
            );
            let _ = writeln!(
                out,
                "- This turn is read-only (saving memories requires a `worktree_edit` turn); if the \
                 user asks you to remember something (\"remember that…\", \"always do X\", \"don't \
                 forget…\", \"save this convention\"), draft the proposed entry with `recall_mode` \
                 (`pinned`, `ambient`, or `indexed`) and ask the operator to save it or trigger a \
                 `worktree_edit` turn."
            );
        }
    }
    let _ = writeln!(
        out,
        "- NEVER store secrets, tokens, API keys, passwords, or private credentials in project \
         memory."
    );
}

fn write_execution_contract(out: &mut String, input: &TurnPromptInput<'_>) {
    let _ = writeln!(out, "Execution contract:");
    match input.permission_profile {
        PermissionProfile::ReadReviewReply => write_read_only_contract(out, input),
        PermissionProfile::WorktreeEdit => write_worktree_edit_contract(out, input),
    }
    write_operational_discipline_rules(out);
    if input.subagent.is_none() && !input.collaborator {
        write_orchestrator_directive(out, input.permission_profile);
    }
    write_throttling_directive(out);
    write_project_memory_directive(out, input);
}

fn write_project_context(out: &mut String, proj: &Project, collaborator: bool) {
    let _ = writeln!(out);
    let _ = writeln!(out, "[PROJECT CONTEXT]");
    let _ = writeln!(out, "Name: {}", proj.name);
    if let Some(ref repo) = proj.repo {
        let _ = writeln!(
            out,
            "Repo: {repo} (default branch: {})",
            proj.default_branch
        );
    }
    if !proj.goal.trim().is_empty() {
        let _ = writeln!(out, "Goal: {}", truncate_chars(proj.goal.trim(), 500));
    }
    // Codepaths are paths on the hub owner's machine.
    if !proj.codepaths.is_empty() && !collaborator {
        let _ = writeln!(out, "Codepaths: {}", proj.codepaths.join(", "));
    }
    if !proj.conventions.trim().is_empty() {
        let _ = writeln!(
            out,
            "Conventions:\n{}",
            truncate_chars(proj.conventions.trim(), MAX_CONVENTIONS_CHARS)
        );
    }
}

fn write_thread_context(out: &mut String, thread: &ForumThread) {
    let _ = writeln!(out);
    let _ = writeln!(out, "[FORUM THREAD CONTEXT]");
    let _ = writeln!(out, "Title: {}", thread.title.trim());
    let _ = writeln!(
        out,
        "Category: {} | Author: {} | Created: {}",
        thread.category, thread.author_id, thread.created_at
    );
    if thread.wake_mode == ThreadWakeMode::AllMessages {
        let _ = writeln!(
            out,
            "Agent wake mode: all_messages (every reply here wakes allowed agents automatically — pass `wake: false` to `bridge_post` for closing acknowledgements that need no follow-up)"
        );
    }
    if !thread.body.trim().is_empty() {
        let _ = writeln!(
            out,
            "Opening post:\n{}",
            truncate_chars(thread.body.trim(), MAX_SINGLE_MESSAGE_CHARS)
        );
    }
}

/// Inner sub-headers emitted by legacy `POST /api/projects/{slug}/memories/recall` without an
/// outer `[PROJECT MEMORY]` wrapper.
const LEGACY_MEMORY_SUBHEADERS: &[&str] =
    &["[PINNED MEMORIES]", "[RECALLED MEMORIES]", "[MEMORY INDEX]"];

/// Returns `true` when `section` already begins with a top-level context-hook `[SECTION TAG]`
/// header (such as `[PROJECT MEMORY]` or `[ACTIVE SKILLS]` produced by
/// `bridge_core::format_context_injections`), or already embeds a standalone `[PROJECT MEMORY]`
/// header line, so `build_turn_prompt` never double-wraps or prepends a misplaced header.
fn has_outer_context_section_header(section: &str) -> bool {
    let first_line = section.lines().next().map_or_default(str::trim);
    if LEGACY_MEMORY_SUBHEADERS.contains(&first_line) {
        return false;
    }
    if first_line.starts_with('[') && first_line.ends_with(']') && first_line.len() > 2 {
        let inner = &first_line[1..first_line.len() - 1];
        if inner.bytes().any(|b| b.is_ascii_alphabetic())
            && inner.bytes().all(|b| {
                b.is_ascii_alphanumeric()
                    || matches!(b, b' ' | b'_' | b'-' | b':' | b'/' | b'(' | b')')
            })
        {
            return true;
        }
    }
    section
        .lines()
        .any(|line| line.trim() == "[PROJECT MEMORY]")
}

/// Builds the complete, provenance-preserving stdin prompt delivered to the CLI driver.
#[must_use]
pub fn build_turn_prompt(input: &TurnPromptInput<'_>) -> String {
    let mut out = String::new();
    let mode_label = if input.resumed {
        "resumed scoped session"
    } else {
        "fresh scoped session"
    };

    let _ = writeln!(out, "[BRIDGE AUTO-ROUTED TURN]");
    let _ = writeln!(out, "Agent: {}", input.agent_id);
    let _ = writeln!(out, "Project: {}", input.project_slug);
    let _ = writeln!(out, "Scope: {} ({})", input.scope_key, mode_label);
    let _ = writeln!(out, "Reply channel: {}", input.reply_channel);
    let _ = writeln!(out, "Permission profile: {}", input.permission_profile);
    if let Some(branch) = input.worktree_branch {
        if let Some(old_branch) = input.worktree_rotated_from {
            let _ = writeln!(
                out,
                "Worktree branch: {branch} (rotated from merged '{old_branch}')"
            );
        } else {
            let _ = writeln!(out, "Worktree branch: {branch}");
        }
    }
    if let Some(warning) = input.worktree_dirty_warning {
        let _ = writeln!(out, "Worktree WARNING: {warning}");
    }
    if let Some(cwd) = input.cwd {
        let _ = writeln!(out, "Working directory: {}", cwd.display());
    }
    let _ = writeln!(out);
    write_execution_contract(&mut out, input);
    if let Some(ref sub) = input.subagent {
        write_subagent_assignment(&mut out, sub);
    }
    if let Some(roster) = input.lead_roster {
        write_lead_triage(&mut out, roster);
    }
    if let Some(proj) = input.project {
        write_project_context(&mut out, proj, input.collaborator);
    }
    if let Some(skills) = input
        .skills_section
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let _ = writeln!(out);
        let _ = writeln!(out, "{skills}");
    }
    if let Some(memories) = input
        .project_memory_section
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let _ = writeln!(out);
        if !has_outer_context_section_header(memories) {
            let _ = writeln!(out, "[PROJECT MEMORY]");
        }
        let _ = writeln!(out, "{memories}");
    }
    if let Some(thread) = input.thread {
        write_thread_context(&mut out, thread);
    }

    if input.prior_context.is_empty() {
        if input.resumed {
            let _ = writeln!(out);
            let _ = writeln!(
                out,
                "Messages from earlier turns of this session are not repeated here. Read them again with `bridge_read` if you need them."
            );
        }
    } else {
        let _ = writeln!(out);
        let _ = writeln!(out, "[RECENT CONTEXT (ALREADY SEEN / BACKGROUND)]");
        out.push_str(&format_budgeted_messages(
            input.prior_context,
            MAX_PRIOR_CONTEXT_CHARS,
        ));
    }

    let _ = writeln!(out);
    let _ = writeln!(out, "[NEW MESSAGES REQUIRING RESPONSE]");
    if input.new_messages.is_empty() {
        let _ = writeln!(out, "(none)");
    } else {
        out.push_str(&format_budgeted_messages(
            input.new_messages,
            MAX_NEW_MESSAGES_CHARS,
        ));
    }

    out
}
