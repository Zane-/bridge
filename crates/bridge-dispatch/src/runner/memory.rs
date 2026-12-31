//! Per-session Project Memory recall query building, touched-path extraction, and resume
//! deduplication state for [`crate::runner::DispatcherRunner`].

use std::collections::{BTreeSet, VecDeque};
use std::fmt::Write as _;
use std::path::Path;
use std::process::Command;

use bridge_core::{
    ForumThread, Message, PostTurnContext, PreTurnContext, PreTurnHookResponse,
    SessionLifecycleEvent, SessionLifecycleKind, SubagentTask,
};
use tracing::debug;

use crate::hub_client::{
    DispatchedHeaders, HubClient, PreTurnContextOutcome, RecallProjectMemoriesRequest,
};

/// Canonical hook ID of the built-in Project Memory Recall hook (`memory.recall`).
pub const MEMORY_RECALL_HOOK_ID: &str = "memory.recall";

/// Hard Unicode character cap for the query string sent to pre-turn context / memory recall.
pub const MAX_MEMORY_RECALL_QUERY_CHARS: usize = 1_500;

/// Hard Unicode character cap for `trigger_summary` and `response_summary` in [`PostTurnContext`].
pub const MAX_POST_TURN_SUMMARY_CHARS: usize = 1_000;

/// Maximum number of recently injected ambient memory IDs tracked per resumed session.
pub const MAX_RECENTLY_INJECTED_MEMORY_IDS: usize = 24;

/// Maximum number of repo-relative touched paths forwarded per recall request.
pub const MAX_TOUCHED_PATHS: usize = 32;

/// Maximum number of recent prior-context messages considered for recall query enrichment.
const MAX_PRIOR_CONTEXT_MESSAGES: usize = 3;

/// Well-known root repository filenames recognized as path hints even without a `/` separator.
const ROOT_PATH_FILENAMES: &[&str] = &[
    "AGENTS.md",
    "CLAUDE.md",
    "Cargo.lock",
    "Cargo.toml",
    "Dockerfile",
    "Makefile",
    "Podfile",
    "README.md",
    "dispatch.toml",
    "hub.toml",
    "package.json",
    "pnpm-lock.yaml",
    "pyproject.toml",
    "tsconfig.json",
];

/// Per-scope memory deduplication state retained across resumed turns of the same CLI session.
///
/// Tracks the last `pinned_revision` hash and a bounded FIFO sliding window of recently injected
/// ambient memory IDs for a specific underlying CLI `session_id`. Automatically resets on fresh
/// sessions, session rotations, or session-ID mismatches so a cold session never misses pinned
/// rules or relevant ambient memories.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionMemoryState {
    session_id: Option<String>,
    last_pinned_revision: Option<String>,
    recently_injected_memory_ids: VecDeque<String>,
}

impl SessionMemoryState {
    /// Creates an empty session memory state.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            session_id: None,
            last_pinned_revision: None,
            recently_injected_memory_ids: VecDeque::new(),
        }
    }

    /// Clears all tracked revision and recently-injected memory state.
    pub fn reset(&mut self) {
        self.session_id = None;
        self.last_pinned_revision = None;
        self.recently_injected_memory_ids.clear();
    }

    /// Underlying CLI session ID currently tracked, if any.
    #[must_use]
    pub fn session_id(&self) -> Option<&str> {
        self.session_id.as_deref()
    }

    /// Last `pinned_revision` hash delivered to the active session, if any.
    #[must_use]
    pub fn last_pinned_revision(&self) -> Option<&str> {
        self.last_pinned_revision.as_deref()
    }

    /// Ordered sliding window (oldest -> newest) of recently injected ambient memory IDs.
    #[must_use]
    pub const fn recently_injected_memory_ids(&self) -> &VecDeque<String> {
        &self.recently_injected_memory_ids
    }

    /// Returns `(known_pinned_revision, recently_injected_ids)` to send on a recall request.
    ///
    /// Returns `(None, [])` whenever the turn is starting a fresh session (`!resume_existing`) or
    /// when `session_id` does not match the session that received the previously tracked state.
    #[must_use]
    pub fn dedup_inputs(
        &self,
        resume_existing: bool,
        session_id: &str,
    ) -> (Option<String>, Vec<String>) {
        if !resume_existing {
            return (None, Vec::new());
        }
        let trimmed = session_id.trim();
        if trimmed.is_empty() || self.session_id.as_deref() != Some(trimmed) {
            return (None, Vec::new());
        }
        (
            self.last_pinned_revision.clone(),
            self.recently_injected_memory_ids.iter().cloned().collect(),
        )
    }

    /// Records the `pinned_revision` and ambient memory IDs delivered to `session_id` after a turn
    /// completes.
    ///
    /// When `resumed` is `false` or `session_id` differs from the previously tracked session, all
    /// prior state is cleared first before storing the new session's revision and ambient IDs.
    pub fn record_injection(
        &mut self,
        session_id: &str,
        resumed: bool,
        pinned_revision: &str,
        injected_ambient_ids: &[String],
    ) {
        let trimmed_sid = session_id.trim();
        if trimmed_sid.is_empty() {
            self.reset();
            return;
        }
        if !resumed || self.session_id.as_deref() != Some(trimmed_sid) {
            self.reset();
            self.session_id = Some(trimmed_sid.to_string());
        }
        let rev = pinned_revision.trim();
        if !rev.is_empty() {
            self.last_pinned_revision = Some(rev.to_string());
        }
        for raw_id in injected_ambient_ids {
            let id = raw_id.trim();
            if id.is_empty() {
                continue;
            }
            if let Some(pos) = self
                .recently_injected_memory_ids
                .iter()
                .position(|existing| existing == id)
            {
                self.recently_injected_memory_ids.remove(pos);
            }
            self.recently_injected_memory_ids.push_back(id.to_string());
            while self.recently_injected_memory_ids.len() > MAX_RECENTLY_INJECTED_MEMORY_IDS {
                self.recently_injected_memory_ids.pop_front();
            }
        }
    }
}

fn push_truncated_part(out: &mut String, used_chars: &mut usize, text: &str, max_chars: usize) {
    let trimmed = text.trim();
    if trimmed.is_empty() || *used_chars >= max_chars {
        return;
    }
    let sep_chars = usize::from(!out.is_empty()) * 2; // "\n\n"
    if *used_chars + sep_chars >= max_chars {
        return;
    }
    if !out.is_empty() {
        out.push_str("\n\n");
        *used_chars += sep_chars;
    }
    let remaining = max_chars.saturating_sub(*used_chars);
    let mut added = 0_usize;
    for ch in trimmed.chars().take(remaining) {
        out.push(ch);
        added += 1;
    }
    *used_chars += added;
}

/// Builds a bounded, UTF-8-safe recall query from the turn's triggering message(s), optional forum
/// thread title, subagent assignment prompt, and recent prior context.
///
/// Prioritizes the thread title and newest triggering message(s) so truncation at
/// [`MAX_MEMORY_RECALL_QUERY_CHARS`] never drops the user's immediate request.
#[must_use]
pub fn build_memory_recall_query(
    thread: Option<&ForumThread>,
    scope_key: &str,
    subagent: Option<&SubagentTask>,
    new_messages: &[Message],
    prior_context: &[Message],
) -> String {
    let mut out = String::new();
    let mut used = 0_usize;

    if let Some(t) = thread {
        let title = t.title.trim();
        if !title.is_empty() {
            let mut header = String::new();
            let _ = write!(header, "Thread: {title}");
            push_truncated_part(&mut out, &mut used, &header, MAX_MEMORY_RECALL_QUERY_CHARS);
        }
    }

    // Prioritize the newest triggering message(s) first so long coalesced bursts never push the
    // latest user request past the character budget.
    for msg in new_messages.iter().rev() {
        push_truncated_part(
            &mut out,
            &mut used,
            &msg.body,
            MAX_MEMORY_RECALL_QUERY_CHARS,
        );
        if used >= MAX_MEMORY_RECALL_QUERY_CHARS {
            break;
        }
    }

    if let Some(sub) = subagent
        && used < MAX_MEMORY_RECALL_QUERY_CHARS
    {
        push_truncated_part(
            &mut out,
            &mut used,
            &sub.prompt,
            MAX_MEMORY_RECALL_QUERY_CHARS,
        );
    }

    for msg in prior_context.iter().rev().take(MAX_PRIOR_CONTEXT_MESSAGES) {
        if used >= MAX_MEMORY_RECALL_QUERY_CHARS {
            break;
        }
        push_truncated_part(
            &mut out,
            &mut used,
            &msg.body,
            MAX_MEMORY_RECALL_QUERY_CHARS,
        );
    }

    if out.is_empty() {
        push_truncated_part(
            &mut out,
            &mut used,
            scope_key,
            MAX_MEMORY_RECALL_QUERY_CHARS,
        );
    }

    out
}

fn strip_line_col_suffix(token: &str) -> &str {
    // Strip trailing `:123` or `:123:45` (common in compiler/editor path references).
    let mut candidate = token;
    for _ in 0..2 {
        let Some((prefix, suffix)) = candidate.rsplit_once(':') else {
            break;
        };
        if !prefix.is_empty() && !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()) {
            candidate = prefix;
        } else {
            break;
        }
    }
    candidate
}

fn normalize_path_candidate(raw: &str) -> Option<String> {
    let trimmed = raw.trim_matches(|c: char| {
        matches!(
            c,
            '`' | '\''
                | '"'
                | '('
                | ')'
                | '['
                | ']'
                | '{'
                | '}'
                | '<'
                | '>'
                | ','
                | ';'
                | '!'
                | '?'
        )
    });
    let trimmed = trimmed.trim_end_matches(['.', ':']);
    let cleaned = strip_line_col_suffix(trimmed)
        .trim_start_matches("./")
        .trim_end_matches('/');

    if cleaned.is_empty()
        || cleaned.len() > 240
        || cleaned.starts_with('/')
        || cleaned.starts_with('@')
        || cleaned.contains("://")
        || cleaned.contains('\\')
        || cleaned.contains("..")
    {
        return None;
    }

    if ROOT_PATH_FILENAMES.contains(&cleaned) {
        return Some(cleaned.to_string());
    }

    if !cleaned.contains('/') {
        return None;
    }

    let segments: Vec<&str> = cleaned.split('/').collect();
    if segments.len() < 2 || segments.iter().any(|seg| seg.is_empty() || *seg == ".") {
        return None;
    }
    if segments[0].eq_ignore_ascii_case("http:") || segments[0].eq_ignore_ascii_case("https:") {
        return None;
    }
    if !cleaned
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'-' | b'_' | b'+'))
    {
        return None;
    }
    // Require at least one alphabetic segment character so bare dates like `2026/12/31` aren't
    // misclassified as repo paths.
    if !cleaned.bytes().any(|b| b.is_ascii_alphabetic()) {
        return None;
    }

    Some(cleaned.to_string())
}

fn extract_paths_from_str(text: &str, seen: &mut BTreeSet<String>, out: &mut Vec<String>) {
    for raw in text.split_whitespace() {
        if out.len() >= MAX_TOUCHED_PATHS {
            return;
        }
        if let Some(path) = normalize_path_candidate(raw)
            && seen.insert(path.clone())
        {
            out.push(path);
        }
    }
}

/// Extracts deduplicated, repo-relative file path hints from the turn's messages and thread
/// metadata (capped at [`MAX_TOUCHED_PATHS`]).
#[must_use]
pub fn extract_touched_paths_from_turn(
    thread: Option<&ForumThread>,
    new_messages: &[Message],
    prior_context: &[Message],
) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();

    for msg in new_messages.iter().rev() {
        extract_paths_from_str(&msg.body, &mut seen, &mut out);
        if out.len() >= MAX_TOUCHED_PATHS {
            return out;
        }
    }
    if let Some(t) = thread {
        extract_paths_from_str(&t.title, &mut seen, &mut out);
        extract_paths_from_str(&t.body, &mut seen, &mut out);
        if out.len() >= MAX_TOUCHED_PATHS {
            return out;
        }
    }
    for msg in prior_context.iter().rev().take(MAX_PRIOR_CONTEXT_MESSAGES) {
        extract_paths_from_str(&msg.body, &mut seen, &mut out);
        if out.len() >= MAX_TOUCHED_PATHS {
            break;
        }
    }
    out
}

/// Merges two touched-path lists in order, deduplicating and capping at [`MAX_TOUCHED_PATHS`].
#[must_use]
pub(crate) fn merge_touched_paths(primary: Vec<String>, extra: Vec<String>) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for path in primary.into_iter().chain(extra) {
        if out.len() >= MAX_TOUCHED_PATHS {
            break;
        }
        let trimmed = path.trim();
        if !trimmed.is_empty() && seen.insert(trimmed.to_string()) {
            out.push(trimmed.to_string());
        }
    }
    out
}

fn git_diff_name_only(cwd: &Path, args: &[&str]) -> Vec<String> {
    let Ok(output) = Command::new("git").args(args).current_dir(cwd).output() else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('/') && !line.contains(".."))
        .take(MAX_TOUCHED_PATHS)
        .map(ToString::to_string)
        .collect()
}

/// Best-effort read-only collection of changed repo-relative file paths in a worktree (branch
/// commits ahead of `origin/<default_branch>` / `<default_branch>` plus dirty working-tree files).
///
/// Never fails a turn: returns an empty list if `cwd` is not a git worktree or `git` fails.
#[must_use]
pub(crate) fn collect_worktree_changed_paths(cwd: &Path, default_branch: &str) -> Vec<String> {
    if !cwd.exists() {
        return Vec::new();
    }
    let branch = default_branch.trim();
    let mut paths = Vec::new();
    if !branch.is_empty()
        && !branch.starts_with('-')
        && !branch.contains("..")
        && !branch.contains(char::is_whitespace)
    {
        let origin_range = format!("origin/{branch}...HEAD");
        let branch_paths = git_diff_name_only(cwd, &["diff", "--name-only", &origin_range]);
        if branch_paths.is_empty() {
            let local_range = format!("{branch}...HEAD");
            paths.extend(git_diff_name_only(
                cwd,
                &["diff", "--name-only", &local_range],
            ));
        } else {
            paths.extend(branch_paths);
        }
    }
    let working_tree = git_diff_name_only(cwd, &["diff", "--name-only"]);
    merge_touched_paths(paths, working_tree)
}

/// Memory deduplication metadata extracted from either an M2 [`PreTurnHookResponse`] (from the
/// `memory.recall` injection's `meta` JSON) or a legacy `MemoryRecallResponse`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MemoryInjectionMeta {
    /// Latest pinned-memory revision hash reported by the Hub.
    pub pinned_revision: String,
    /// Ambient memory IDs injected during this turn.
    pub injected_memory_ids: Vec<String>,
}

/// Combined pre-turn prompt context and memory deduplication metadata fetched from the Hub.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TurnContextOutcome {
    /// Assembled pre-turn prompt section(s) ready for `TurnPromptInput.project_memory_section`.
    pub prompt_section: Option<String>,
    /// Extracted `memory.recall` revision and ambient memory IDs when memory recall participated.
    pub memory_meta: Option<MemoryInjectionMeta>,
    /// `true` when the Hub returned `404` on `/context/pre-turn` and legacy `/memories/recall` ran.
    pub used_legacy_fallback: bool,
}

/// Extracts `pinned_revision` and `injected_memory_ids` from the `memory.recall` injection's
/// `meta` JSON inside a [`PreTurnHookResponse`].
///
/// Returns `None` when no `memory.recall` injection is present (e.g. disabled, skipped, or
/// timed-out hook).
#[must_use]
pub fn extract_memory_injection_meta(resp: &PreTurnHookResponse) -> Option<MemoryInjectionMeta> {
    let injection = resp
        .injections
        .iter()
        .find(|inj| inj.hook_id.eq_ignore_ascii_case(MEMORY_RECALL_HOOK_ID))?;
    let pinned_revision = injection
        .meta
        .get("pinned_revision")
        .and_then(serde_json::Value::as_str)
        .map_or_default(str::trim)
        .to_string();
    let injected_memory_ids = injection
        .meta
        .get("injected_memory_ids")
        .and_then(serde_json::Value::as_array)
        .map_or_default(|arr| {
            arr.iter()
                .filter_map(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .collect()
        });
    Some(MemoryInjectionMeta {
        pinned_revision,
        injected_memory_ids,
    })
}

/// Converts an M2 [`PreTurnContext`] into a legacy [`RecallProjectMemoriesRequest`] for
/// transparent `404 Not Found` fallback against older Hubs predating Milestone M2.
#[must_use]
pub fn legacy_recall_request_from_pre_turn(req: &PreTurnContext) -> RecallProjectMemoriesRequest {
    RecallProjectMemoriesRequest {
        query: req.query.clone(),
        agent_id: req.agent_id.clone(),
        mode: req.mode,
        touched_paths: req.touched_paths.clone(),
        known_pinned_revision: req.known_pinned_revision.clone(),
        recently_injected_ids: req.recently_injected_ids.clone(),
        run_id: req.run_id.clone(),
        record_telemetry: req.record_telemetry,
    }
}

/// Fetches pre-turn hook context via `POST /api/projects/{slug}/context/pre-turn`, falling back
/// transparently to legacy `POST /api/projects/{slug}/memories/recall` when the Hub responds
/// `404 Not Found`. Always fails open on transient errors or timeouts.
pub(crate) async fn fetch_pre_turn_context(
    client: &HubClient,
    project_slug: &str,
    request: &PreTurnContext,
) -> TurnContextOutcome {
    match client
        .run_pre_turn_context_outcome(project_slug, request)
        .await
    {
        PreTurnContextOutcome::Resolved(resp) => {
            let trimmed = resp.prompt_section.trim();
            let prompt_section = (!trimmed.is_empty()).then(|| trimmed.to_string());
            let memory_meta = extract_memory_injection_meta(&resp);
            TurnContextOutcome {
                prompt_section,
                memory_meta,
                used_legacy_fallback: false,
            }
        }
        PreTurnContextOutcome::NotFound => {
            debug!(
                project = %project_slug,
                "pre-turn context endpoint returned 404 Not Found; falling back to legacy /memories/recall"
            );
            let legacy_req = legacy_recall_request_from_pre_turn(request);
            let recalled = client
                .recall_project_memories(project_slug, &legacy_req)
                .await
                .ok()
                .flatten();
            let Some(recalled) = recalled else {
                return TurnContextOutcome {
                    prompt_section: None,
                    memory_meta: None,
                    used_legacy_fallback: true,
                };
            };
            let trimmed = recalled.prompt_section.trim();
            let prompt_section = (!trimmed.is_empty()).then(|| trimmed.to_string());
            let injected_memory_ids = recalled
                .ambient
                .into_iter()
                .map(|hit| hit.memory.id)
                .collect();
            TurnContextOutcome {
                prompt_section,
                memory_meta: Some(MemoryInjectionMeta {
                    pinned_revision: recalled.pinned_revision,
                    injected_memory_ids,
                }),
                used_legacy_fallback: true,
            }
        }
        PreTurnContextOutcome::FailedOpen => TurnContextOutcome {
            prompt_section: None,
            memory_meta: None,
            used_legacy_fallback: false,
        },
    }
}

/// Truncates `text` to at most `max_chars` Unicode scalar values without ever splitting a UTF-8
/// codepoint boundary. Appends `'…'` when truncated and `max_chars > 1`.
#[must_use]
pub fn truncate_utf8_summary(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() || max_chars == 0 {
        return String::new();
    }
    let mut chars = trimmed.chars();
    let mut collected: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() && max_chars > 1 {
        collected.pop();
        collected.push('…');
    }
    collected
}

/// Builds a concise, UTF-8-safe trigger summary for [`PostTurnContext`] from the turn's optional
/// forum thread title, triggering messages, subagent prompt, and scope fallback.
#[must_use]
pub fn build_post_turn_trigger_summary(
    thread: Option<&ForumThread>,
    scope_key: &str,
    subagent: Option<&SubagentTask>,
    new_messages: &[Message],
) -> String {
    let mut out = String::new();
    let mut used = 0_usize;

    if let Some(t) = thread {
        let title = t.title.trim();
        if !title.is_empty() {
            let mut header = String::new();
            let _ = write!(header, "Thread: {title}");
            push_truncated_part(&mut out, &mut used, &header, MAX_POST_TURN_SUMMARY_CHARS);
        }
    }
    for msg in new_messages.iter().rev() {
        push_truncated_part(&mut out, &mut used, &msg.body, MAX_POST_TURN_SUMMARY_CHARS);
        if used >= MAX_POST_TURN_SUMMARY_CHARS {
            break;
        }
    }
    if let Some(sub) = subagent
        && used < MAX_POST_TURN_SUMMARY_CHARS
    {
        push_truncated_part(
            &mut out,
            &mut used,
            &sub.prompt,
            MAX_POST_TURN_SUMMARY_CHARS,
        );
    }
    if out.is_empty() {
        push_truncated_part(&mut out, &mut used, scope_key, MAX_POST_TURN_SUMMARY_CHARS);
    }
    out
}

pub(crate) fn non_empty_trimmed(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// Inputs describing a route's session transition at the start of a claimed turn.
pub(crate) struct TurnStartSessionTransition<'a> {
    pub project_slug: &'a str,
    pub agent_id: &'a str,
    pub run_id: &'a str,
    pub resume_existing: bool,
    pub current_session_id: &'a str,
    pub prior_session_id: Option<&'a str>,
    pub policy_force_rotate: bool,
    pub workspace_changed: bool,
}

/// Classifies the initial [`SessionLifecycleEvent`] to emit at turn start:
/// - `Resumed` when resuming an existing CLI session,
/// - `Rotated` when starting fresh on a route that previously carried a session (idle/turn policy,
///   workspace change, or hub-side rotation),
/// - `Started` when starting a brand-new session with no prior session on the route.
#[must_use]
pub(crate) fn build_turn_start_session_event(
    info: &TurnStartSessionTransition<'_>,
) -> SessionLifecycleEvent {
    let current_sid = non_empty_trimmed(info.current_session_id);
    let prior_sid = info.prior_session_id.and_then(non_empty_trimmed);

    if info.resume_existing {
        return SessionLifecycleEvent {
            kind: SessionLifecycleKind::Resumed,
            project_slug: info.project_slug.to_string(),
            session_id: current_sid,
            agent_id: Some(info.agent_id.to_string()),
            run_id: Some(info.run_id.to_string()),
            reason: None,
        };
    }

    if let Some(old_sid) = prior_sid {
        let base_reason = if info.policy_force_rotate {
            "idle_or_turn_rotation"
        } else if info.workspace_changed {
            "workspace_changed"
        } else {
            "session_rotated"
        };
        return SessionLifecycleEvent {
            kind: SessionLifecycleKind::Rotated,
            project_slug: info.project_slug.to_string(),
            session_id: current_sid.or_else(|| Some(old_sid.clone())),
            agent_id: Some(info.agent_id.to_string()),
            run_id: Some(info.run_id.to_string()),
            reason: Some(format!("{base_reason} (previous_session={old_sid})")),
        };
    }

    SessionLifecycleEvent {
        kind: SessionLifecycleKind::Started,
        project_slug: info.project_slug.to_string(),
        session_id: current_sid,
        agent_id: Some(info.agent_id.to_string()),
        run_id: Some(info.run_id.to_string()),
        reason: None,
    }
}

/// Awaits a fast, fail-open async-accept `POST /api/projects/{slug}/context/post-turn` call.
///
/// Invoked **before** `report_completion` transitions the run out of `Claimed | Running` so the
/// Hub validates the active run and derives `trusted_origin` server-side using the attached
/// [`DispatchedHeaders`]. Always forces `trusted_origin = false` on the wire and fails open so a
/// slow, 404, or unavailable Hub never delays or breaks completion.
pub(crate) async fn notify_post_turn_context(
    client: &HubClient,
    project_slug: &str,
    mut ctx: PostTurnContext,
    dispatched: Option<DispatchedHeaders<'_>>,
) {
    ctx.project_slug = project_slug.to_string();
    ctx.trusted_origin = false;
    let _ = client
        .run_post_turn_context(project_slug, &ctx, dispatched)
        .await;
}

/// Spawns a best-effort, non-blocking `POST /api/projects/{slug}/context/session-event` call.
pub(crate) fn spawn_session_lifecycle_event(
    client: HubClient,
    project_slug: String,
    mut event: SessionLifecycleEvent,
) {
    event.project_slug.clone_from(&project_slug);
    tokio::spawn(async move {
        let _ = client
            .emit_session_lifecycle_event(&project_slug, &event)
            .await;
    });
}

#[cfg(test)]
mod tests {
    use bridge_core::{AgentRole, MessageSource, ThreadWakeMode};

    use super::*;

    fn msg(seq: i64, body: &str) -> Message {
        Message {
            seq,
            project_slug: "demo".to_string(),
            channel: "thread:t1".to_string(),
            author_id: "user".to_string(),
            author_display: None,
            author_role: Some(AgentRole::Admin),
            source: MessageSource::Web,
            body: body.to_string(),
            mentions: Vec::new(),
            external_ref: None,
            pinned: false,
            quiet: false,
            created_at: "2026-12-30T17:00:00Z".to_string(),
            reads: Vec::new(),
            not_started: Vec::new(),
        }
    }

    fn thread(title: &str, body: &str) -> ForumThread {
        ForumThread {
            id: "t1".to_string(),
            project_slug: "demo".to_string(),
            title: title.to_string(),
            body: body.to_string(),
            category: "general".to_string(),
            author_id: "user".to_string(),
            author_model: None,
            pinned: false,
            locked: false,
            archived_at: None,
            wake_mode: ThreadWakeMode::DirectMentions,
            tags: Vec::new(),
            reply_count: 0,
            last_activity_at: "2026-12-30T17:00:00Z".to_string(),
            created_at: "2026-12-30T17:00:00Z".to_string(),
        }
    }

    #[test]
    fn session_memory_state_tracks_resume_and_resets_on_fresh_session() {
        let mut state = SessionMemoryState::new();
        assert_eq!(state.dedup_inputs(false, "sess-1"), (None, Vec::new()));
        assert_eq!(state.dedup_inputs(true, "sess-1"), (None, Vec::new()));

        state.record_injection(
            "sess-1",
            false,
            "sha256-rev-1",
            &["mem-1".to_string(), "mem-2".to_string()],
        );
        assert_eq!(
            state.dedup_inputs(true, "sess-1"),
            (
                Some("sha256-rev-1".to_string()),
                vec!["mem-1".to_string(), "mem-2".to_string()],
            )
        );
        // Fresh turn or mismatched session ID must never pass prior dedup state.
        assert_eq!(state.dedup_inputs(false, "sess-1"), (None, Vec::new()));
        assert_eq!(state.dedup_inputs(true, "sess-2"), (None, Vec::new()));

        // Resumed turn updates revision and appends new ambient IDs with deduplication.
        state.record_injection(
            "sess-1",
            true,
            "sha256-rev-2",
            &["mem-2".to_string(), "mem-3".to_string()],
        );
        assert_eq!(
            state.dedup_inputs(true, "sess-1"),
            (
                Some("sha256-rev-2".to_string()),
                vec![
                    "mem-1".to_string(),
                    "mem-2".to_string(),
                    "mem-3".to_string(),
                ],
            )
        );

        // Fresh session resets previous pinned revision and sliding window completely.
        state.record_injection("sess-2", false, "sha256-rev-3", &["mem-9".to_string()]);
        assert_eq!(state.session_id(), Some("sess-2"));
        assert_eq!(
            state.dedup_inputs(true, "sess-2"),
            (Some("sha256-rev-3".to_string()), vec!["mem-9".to_string()])
        );
        assert_eq!(state.dedup_inputs(true, "sess-1"), (None, Vec::new()));
    }

    #[test]
    fn session_memory_state_caps_sliding_window_at_max_ids() {
        let mut state = SessionMemoryState::new();
        let ids: Vec<String> = (1..=30).map(|i| format!("mem-{i}")).collect();
        state.record_injection("sess-cap", false, "rev-a", &ids);
        let (_, recent) = state.dedup_inputs(true, "sess-cap");
        assert_eq!(recent.len(), MAX_RECENTLY_INJECTED_MEMORY_IDS);
        assert_eq!(recent.first().map(String::as_str), Some("mem-7"));
        assert_eq!(recent.last().map(String::as_str), Some("mem-30"));
    }

    #[test]
    fn recall_query_truncates_utf8_safely_and_prioritizes_trigger() {
        let t = thread("Release build hygiene", "Opening body");
        let trigger = msg(2, &"🚀日本語test ".repeat(200));
        let prior = msg(1, "Older background context");
        let query = build_memory_recall_query(Some(&t), "thread:t1", None, &[trigger], &[prior]);
        assert!(query.starts_with("Thread: Release build hygiene\n\n🚀日本語test"));
        assert_eq!(query.chars().count(), MAX_MEMORY_RECALL_QUERY_CHARS);
    }

    #[test]
    fn extract_touched_paths_filters_urls_traversal_and_strips_line_numbers() {
        let t = thread(
            "Fix `crates/bridge-dispatch/src/runner.rs:2804`",
            "Also check https://example.com/foo/bar.rs, ../secret/path.rs, /etc/passwd, 2026/12/31, and Cargo.toml.",
        );
        let m = msg(
            1,
            "Please update (`app/ios/App/Info.plist:12:4`) and crates/bridge-dispatch/src/prompt.rs.",
        );
        let paths = extract_touched_paths_from_turn(Some(&t), &[m], &[]);
        assert_eq!(
            paths,
            vec![
                "app/ios/App/Info.plist".to_string(),
                "crates/bridge-dispatch/src/prompt.rs".to_string(),
                "crates/bridge-dispatch/src/runner.rs".to_string(),
                "Cargo.toml".to_string(),
            ]
        );
    }

    #[test]
    fn extract_memory_injection_meta_parses_memory_recall_and_ignores_other_hooks() {
        use bridge_core::ContextInjection;
        use serde_json::json;

        let resp = PreTurnHookResponse {
            project_slug: "demo".to_string(),
            prompt_section: "[ACTIVE SKILLS]\nSkill body\n\n[PROJECT MEMORY]\nMem body".to_string(),
            total_chars: 56,
            total_char_budget: 16_000,
            truncated: false,
            injections: vec![
                ContextInjection {
                    hook_id: "skills.trigger".to_string(),
                    section_tag: "ACTIVE SKILLS".to_string(),
                    priority: 50,
                    char_budget: 4_000,
                    content: "Skill body".to_string(),
                    trace_items: Vec::new(),
                    cache_hit: false,
                    meta: json!({ "pinned_revision": "wrong-hook" }),
                },
                ContextInjection {
                    hook_id: "memory.recall".to_string(),
                    section_tag: "PROJECT MEMORY".to_string(),
                    priority: 100,
                    char_budget: 8_000,
                    content: "Mem body".to_string(),
                    trace_items: Vec::new(),
                    cache_hit: true,
                    meta: json!({
                        "pinned_revision": "sha256-xyz",
                        "injected_memory_ids": ["mem-1", "  mem-2  ", ""],
                        "pinned_count": 2,
                        "ambient_count": 2
                    }),
                },
            ],
            traces: Vec::new(),
        };

        let meta = extract_memory_injection_meta(&resp).expect("memory.recall meta");
        assert_eq!(meta.pinned_revision, "sha256-xyz");
        assert_eq!(
            meta.injected_memory_ids,
            vec!["mem-1".to_string(), "mem-2".to_string()]
        );

        let no_mem_resp = PreTurnHookResponse {
            injections: vec![resp.injections[0].clone()],
            ..resp
        };
        assert_eq!(extract_memory_injection_meta(&no_mem_resp), None);
    }

    #[test]
    fn truncate_utf8_summary_preserves_multibyte_boundaries() {
        let input = "🚀日本語テスト summary line with emoji 🎉✨";
        let truncated = truncate_utf8_summary(input, 8);
        assert_eq!(truncated.chars().count(), 8);
        assert!(truncated.ends_with('…'));
        assert!(truncated.starts_with("🚀日本語テスト"));

        assert_eq!(truncate_utf8_summary("  short  ", 20), "short");
        assert_eq!(truncate_utf8_summary("abcdef", 1), "a");
        assert_eq!(truncate_utf8_summary("abcdef", 0), "");
    }

    #[test]
    fn turn_start_session_event_classifies_started_resumed_and_rotated() {
        let started = build_turn_start_session_event(&TurnStartSessionTransition {
            project_slug: "demo",
            agent_id: "worker-1",
            run_id: "run-1",
            resume_existing: false,
            current_session_id: "sid-1",
            prior_session_id: None,
            policy_force_rotate: false,
            workspace_changed: false,
        });
        assert_eq!(started.kind, SessionLifecycleKind::Started);
        assert_eq!(started.session_id.as_deref(), Some("sid-1"));

        let resumed = build_turn_start_session_event(&TurnStartSessionTransition {
            project_slug: "demo",
            agent_id: "worker-1",
            run_id: "run-2",
            resume_existing: true,
            current_session_id: "sid-1",
            prior_session_id: Some("sid-1"),
            policy_force_rotate: false,
            workspace_changed: false,
        });
        assert_eq!(resumed.kind, SessionLifecycleKind::Resumed);
        assert_eq!(resumed.session_id.as_deref(), Some("sid-1"));

        let rotated = build_turn_start_session_event(&TurnStartSessionTransition {
            project_slug: "demo",
            agent_id: "worker-1",
            run_id: "run-3",
            resume_existing: false,
            current_session_id: "sid-2",
            prior_session_id: Some("sid-1"),
            policy_force_rotate: true,
            workspace_changed: false,
        });
        assert_eq!(rotated.kind, SessionLifecycleKind::Rotated);
        assert_eq!(rotated.session_id.as_deref(), Some("sid-2"));
        assert!(
            rotated
                .reason
                .as_deref()
                .is_some_and(|r| r.contains("idle_or_turn_rotation") && r.contains("sid-1"))
        );
    }
}
