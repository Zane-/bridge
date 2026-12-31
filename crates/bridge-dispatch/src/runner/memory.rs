//! Per-session Project Memory recall query building, touched-path extraction, and resume
//! deduplication state for [`crate::runner::DispatcherRunner`].

use std::collections::{BTreeSet, VecDeque};
use std::fmt::Write as _;
use std::path::Path;
use std::process::Command;

use bridge_core::{ForumThread, Message, SubagentTask};

/// Hard Unicode character cap for the query string sent to `POST /api/projects/{slug}/memories/recall`.
pub const MAX_MEMORY_RECALL_QUERY_CHARS: usize = 1_500;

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
}
