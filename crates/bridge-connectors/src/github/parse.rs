//! Parsing and formatting helpers for GitHub PR metadata and `CROSS-REVIEW:` comments.

use std::fmt::Write as _;

use bridge_core::{
    FailedCheck, FindingSeverity, ReviewRecord, ReviewVerdict, checks::MAX_CHECK_LOG_BYTES,
    redact_secrets,
};
use serde::{Deserialize, Deserializer};

/// Maximum length of the abbreviated commit SHA shown in cross-review headers.
const SHORT_SHA_LEN: usize = 7;

/// Deserializes a JSON `null` value as `T::default()`.
pub(super) fn deserialize_null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    T: Default + Deserialize<'de>,
    D: Deserializer<'de>,
{
    let opt = Option::<T>::deserialize(deserializer)?;
    Ok(opt.unwrap_or_default())
}

/// Actor metadata returned by `gh` JSON commands.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub(super) struct GhActor {
    #[serde(default)]
    pub(super) login: String,
}

/// Single entry in `gh`'s `statusCheckRollup` array (`CheckRun` or `StatusContext`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct GhStatusCheck {
    /// GraphQL node type (`"CheckRun"` or `"StatusContext"`), when provided.
    #[serde(default, rename = "__typename")]
    pub typename: Option<String>,
    /// `CheckRun` name (e.g. `"ci / test"`).
    #[serde(default)]
    pub name: Option<String>,
    /// `StatusContext` name (e.g. `"presubmit/local"`).
    #[serde(default)]
    pub context: Option<String>,
    /// `StatusContext` state (`"SUCCESS"`, `"PENDING"`, `"FAILURE"`, `"ERROR"`).
    #[serde(default)]
    pub state: Option<String>,
    /// `CheckRun` lifecycle status (`"QUEUED"`, `"IN_PROGRESS"`, `"COMPLETED"`).
    #[serde(default)]
    pub status: Option<String>,
    /// `CheckRun` final conclusion (`"SUCCESS"`, `"FAILURE"`, `"SKIPPED"`, etc.).
    #[serde(default)]
    pub conclusion: Option<String>,
    /// `CheckRun` page.
    #[serde(default, rename = "detailsUrl")]
    pub details_url: Option<String>,
    /// `StatusContext` page.
    #[serde(default, rename = "targetUrl")]
    pub target_url: Option<String>,
}

/// Pull request comment returned by `gh pr list/view --json comments`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub(super) struct GhComment {
    #[serde(default)]
    pub(super) author: Option<GhActor>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) body: String,
    #[serde(default)]
    pub(super) url: Option<String>,
    #[serde(default, rename = "createdAt")]
    pub(super) created_at: Option<String>,
    #[serde(default, rename = "authorAssociation")]
    pub(super) author_association: Option<String>,
}

/// Whether GitHub vouches that the comment's author belongs to the repository. Anyone can comment
/// on a public pull request, so a verdict from anyone else, or with no association, is not one.
pub(super) fn is_trusted_association(association: Option<&str>) -> bool {
    matches!(
        association.map(str::trim),
        Some("OWNER" | "MEMBER" | "COLLABORATOR")
    )
}

/// Pull request review returned by `gh pr list/view --json reviews`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub(super) struct GhReview {
    #[serde(default)]
    pub(super) author: Option<GhActor>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) body: String,
    #[serde(default)]
    pub(super) state: Option<String>,
    #[serde(default, rename = "submittedAt")]
    pub(super) submitted_at: Option<String>,
    #[serde(default, rename = "authorAssociation")]
    pub(super) author_association: Option<String>,
    #[serde(default)]
    pub(super) url: Option<String>,
}

/// Lightweight PR lifecycle record returned by `gh pr list --state merged` or `gh pr view`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub(super) struct GhPrLifecycle {
    pub(super) number: u64,
    #[serde(default)]
    pub(super) state: Option<String>,
    #[serde(default, rename = "mergedAt")]
    pub(super) merged_at: Option<String>,
    #[serde(
        default,
        rename = "headRefOid",
        deserialize_with = "deserialize_null_default"
    )]
    pub(super) head_ref_oid: String,
    #[serde(default, rename = "isDraft")]
    pub(super) is_draft: bool,
    #[serde(
        default,
        rename = "headRefName",
        deserialize_with = "deserialize_null_default"
    )]
    pub(super) head_ref_name: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) body: String,
    #[serde(
        default,
        rename = "statusCheckRollup",
        deserialize_with = "deserialize_null_default"
    )]
    pub(super) status_check_rollup: Vec<GhStatusCheck>,
    #[serde(default, rename = "isCrossRepository")]
    pub(super) is_cross_repository: Option<bool>,
}

impl GhPrLifecycle {
    pub(super) fn is_merged(&self) -> bool {
        self.merged_at
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
            || self
                .state
                .as_deref()
                .is_some_and(|s| s.trim().eq_ignore_ascii_case("MERGED"))
    }

    pub(super) fn is_closed_unmerged(&self) -> bool {
        !self.is_merged()
            && self
                .state
                .as_deref()
                .is_some_and(|s| s.trim().eq_ignore_ascii_case("CLOSED"))
    }
}

/// Pull request metadata returned by `gh pr list` / `gh pr view`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub(super) struct GhPullRequest {
    pub(super) number: u64,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) title: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) url: String,
    #[serde(
        default,
        rename = "headRefName",
        deserialize_with = "deserialize_null_default"
    )]
    pub(super) head_ref_name: String,
    #[serde(
        default,
        rename = "headRefOid",
        deserialize_with = "deserialize_null_default"
    )]
    pub(super) head_ref_oid: String,
    #[serde(default, rename = "isDraft")]
    pub(super) is_draft: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) body: String,
    #[serde(
        default,
        rename = "statusCheckRollup",
        deserialize_with = "deserialize_null_default"
    )]
    pub(super) status_check_rollup: Vec<GhStatusCheck>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) comments: Vec<GhComment>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) reviews: Vec<GhReview>,
    /// `MERGEABLE`, `CONFLICTING`, or `UNKNOWN` while GitHub is still working it out.
    #[serde(default)]
    pub(super) mergeable: Option<String>,
    /// Whether the PR comes from a fork.
    #[serde(default, rename = "isCrossRepository")]
    pub(super) is_cross_repository: Option<bool>,
    #[serde(default)]
    pub(super) author: Option<GhActor>,
    #[serde(default)]
    pub(super) state: Option<String>,
    #[serde(default, rename = "mergedAt")]
    pub(super) merged_at: Option<String>,
}

impl GhPullRequest {
    /// Whether the PR conflicts with its base branch, or `None` if GitHub doesn't say.
    pub(super) fn has_conflicts(&self) -> Option<bool> {
        match self.mergeable.as_deref()?.trim() {
            "CONFLICTING" => Some(true),
            "MERGEABLE" => Some(false),
            _ => None,
        }
    }

    pub(super) fn is_merged(&self) -> bool {
        self.merged_at
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
            || self
                .state
                .as_deref()
                .is_some_and(|s| s.trim().eq_ignore_ascii_case("MERGED"))
    }

    pub(super) fn is_closed_unmerged(&self) -> bool {
        !self.is_merged()
            && self
                .state
                .as_deref()
                .is_some_and(|s| s.trim().eq_ignore_ascii_case("CLOSED"))
    }
}

/// Structured fields parsed from an existing `CROSS-REVIEW:` GitHub comment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedCrossReview {
    /// Parsed verdict (`Approved`, `ChangesRequested`, or `Commented`).
    pub verdict: ReviewVerdict,
    /// Reviewer handle from `(reviewer: <id>, ...)`, if present.
    pub reviewer_id: Option<String>,
    /// Commit SHA or short SHA from `(..., head: <sha>)`, if present.
    pub head_sha: Option<String>,
    /// Summary body following the protocol header line.
    pub summary: String,
}

/// Returns an abbreviated commit SHA (up to 7 characters), or `"unknown"` if empty.
#[must_use]
pub(crate) fn short_sha(sha: &str) -> String {
    let trimmed = sha.trim();
    if trimmed.is_empty() {
        return "unknown".to_string();
    }
    trimmed.chars().take(SHORT_SHA_LEN).collect()
}

/// Extracts `<agent_id>` from a Bridge-managed branch name (`bridge/<agent_id>/<slug>`).
#[must_use]
pub fn parse_bridge_branch_agent(branch: &str) -> Option<&str> {
    let trimmed = branch.trim();
    let rest = trimmed.strip_prefix("bridge/")?;
    let (agent, slug) = rest.split_once('/')?;
    let agent = agent.trim();
    if agent.is_empty() || slug.trim().is_empty() {
        return None;
    }
    Some(agent)
}

/// Detects the author model family (`"Claude"`, `"Antigravity"`, or `"Unknown"`)
/// from the PR body (`Author: ...` lines, `claude-projects-attribution` markers)
/// or branch naming conventions (`bridge/<agent>/*`, `claude/*`, `neon/*`, `opus/*`).
#[must_use]
pub fn detect_author_model(body: &str, branch: &str) -> &'static str {
    // 1. Explicit `Author:` metadata line in the PR body takes precedence.
    for line in body.lines() {
        let cleaned = line
            .trim()
            .trim_start_matches(['-', '*', '>', '#', ' '])
            .trim();
        let lower = cleaned.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("author:") {
            let value = rest.trim_matches(|ch: char| ch.is_whitespace() || ch == '*' || ch == '`');
            if let Some(model) = classify_model_hint(value) {
                return model;
            }
        }
    }

    // 2. Attribution markers embedded in PR body.
    let lower_body = body.to_ascii_lowercase();
    if lower_body.contains("claude-projects-attribution")
        || lower_body.contains("generated with [claude code]")
        || lower_body.contains("co-authored-by: claude")
    {
        return "Claude";
    }
    if lower_body.contains("antigravity-attribution")
        || lower_body.contains("generated with antigravity")
        || lower_body.contains("co-authored-by: antigravity")
    {
        return "Antigravity";
    }

    // 3. Branch prefix heuristic (including `bridge/<agent_id>/<slug>` branches).
    if let Some(agent) = parse_bridge_branch_agent(branch)
        && let Some(model) = classify_model_hint(&agent.to_ascii_lowercase())
    {
        return model;
    }
    let lower_branch = branch.trim().to_ascii_lowercase();
    if lower_branch.starts_with("claude/")
        || lower_branch.starts_with("claude-")
        || lower_branch.starts_with("opus/")
        || lower_branch.starts_with("opus-")
    {
        return "Claude";
    }
    if lower_branch.starts_with("task/")
        || lower_branch.starts_with("chore/")
        || lower_branch.starts_with("antigravity/")
        || lower_branch.starts_with("agy/")
        || lower_branch.starts_with("neon/")
        || lower_branch.starts_with("neon-")
    {
        return "Antigravity";
    }

    "Unknown"
}

fn classify_model_hint(lower_value: &str) -> Option<&'static str> {
    if lower_value.contains("claude")
        || lower_value.contains("opus")
        || lower_value.contains("sonnet")
        || lower_value.contains("haiku")
        || lower_value.contains("anthropic")
    {
        return Some("Claude");
    }
    if lower_value.contains("antigravity")
        || lower_value.contains("gemini")
        || lower_value.contains("neon")
        || lower_value.contains("agy")
    {
        return Some("Antigravity");
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CheckOutcome {
    Success,
    Pending,
    Failed,
    Neutral,
}

fn classify_check(check: &GhStatusCheck) -> CheckOutcome {
    if let Some(state) = check
        .state
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return match state.to_ascii_uppercase().as_str() {
            "SUCCESS" => CheckOutcome::Success,
            "FAILURE" | "ERROR" | "TIMED_OUT" | "CANCELLED" => CheckOutcome::Failed,
            // Pending states (`PENDING`, `EXPECTED`, `QUEUED`, `IN_PROGRESS`) and any
            // unrecognized/malformed `StatusContext` states fail closed as `Pending`.
            _ => CheckOutcome::Pending,
        };
    }

    // For CheckRun entries, any non-COMPLETED status must fail closed as Pending BEFORE inspecting
    // `conclusion` so a stale `conclusion: "SUCCESS"` on a re-running check never looks green.
    if let Some(status) = check
        .status
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && !status.eq_ignore_ascii_case("COMPLETED")
    {
        return CheckOutcome::Pending;
    }

    if let Some(conclusion) = check
        .conclusion
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return match conclusion.to_ascii_uppercase().as_str() {
            "SUCCESS" => CheckOutcome::Success,
            "SKIPPED" | "NEUTRAL" => CheckOutcome::Neutral,
            "FAILURE" | "TIMED_OUT" | "CANCELLED" | "ACTION_REQUIRED" | "STARTUP_FAILURE"
            | "STALE" | "ERROR" => CheckOutcome::Failed,
            _ => CheckOutcome::Pending,
        };
    }

    // A CheckRun with missing/blank conclusion (even when status == "COMPLETED") must fail closed.
    CheckOutcome::Pending
}

/// The failed entries of a `statusCheckRollup`, without logs, each with the ID of its GitHub
/// Actions job in `repo` if it is one.
///
/// Only a check run's own link names a job; a commit status can point anywhere its poster likes.
pub(super) fn failed_checks(
    repo: &str,
    checks: &[GhStatusCheck],
) -> Vec<(FailedCheck, Option<u64>)> {
    let text = |value: &Option<String>| {
        value
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    checks
        .iter()
        .filter(|check| matches!(classify_check(check), CheckOutcome::Failed))
        .map(|check| {
            let job = text(&check.details_url).and_then(|url| actions_job_id(repo, &url));
            let failed = FailedCheck {
                name: text(&check.name)
                    .or_else(|| text(&check.context))
                    .unwrap_or_else(|| "unnamed check".to_string()),
                conclusion: text(&check.conclusion)
                    .or_else(|| text(&check.state))
                    .unwrap_or_default(),
                url: text(&check.details_url)
                    .or_else(|| text(&check.target_url))
                    .filter(|url| url.starts_with("https://") || url.starts_with("http://")),
                ..FailedCheck::default()
            };
            (failed, job)
        })
        .collect()
}

/// The job ID in a GitHub Actions job link of `repo`, and nothing for any other link, so a
/// check can't point log reads at another repository.
fn actions_job_id(repo: &str, url: &str) -> Option<u64> {
    let path = url.strip_prefix("https://github.com/")?;
    // A query or fragment is not part of the path, whatever it looks like.
    let mut parts = path.split(['?', '#']).next()?.split('/');
    let (owner, name) = (parts.next()?, parts.next()?);
    if !format!("{owner}/{name}").eq_ignore_ascii_case(repo)
        || parts.next()? != "actions"
        || parts.next()? != "runs"
    {
        return None;
    }
    parts.next()?.parse::<u64>().ok()?;
    if parts.next()? != "job" {
        return None;
    }
    parts.next()?.parse().ok()
}

/// Summarizes GitHub's `statusCheckRollup` entries into `"green"`, `"pending"`, or `"failed"`.
///
/// Returns `None` when no checks are attached to the pull request.
#[must_use]
pub fn summarize_checks_status(checks: &[GhStatusCheck]) -> Option<String> {
    if checks.is_empty() {
        return None;
    }

    let mut has_pending = false;
    for check in checks {
        match classify_check(check) {
            CheckOutcome::Failed => return Some("failed".to_string()),
            CheckOutcome::Pending => has_pending = true,
            CheckOutcome::Success | CheckOutcome::Neutral => {}
        }
    }

    if has_pending {
        Some("pending".to_string())
    } else {
        Some("green".to_string())
    }
}

/// Maximum number of failing check names included in [`bridge_core::DefaultBranchChecks`].
pub(super) const MAX_DEFAULT_BRANCH_FAILED_CHECKS: usize = 12;
const MAX_COMMIT_SUMMARY_CHARS: usize = 140;
const MAX_FALLBACK_STEPS: usize = 20;
const MAX_FALLBACK_ANNOTATIONS: usize = 30;
const MAX_ANNOTATION_MESSAGE_CHARS: usize = 300;

/// Tip commit metadata returned by `GET /repos/{owner}/{repo}/commits/{branch}`.
#[derive(Debug, Clone, Default, Deserialize)]
pub(super) struct GhRestCommit {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) sha: String,
    #[serde(default)]
    pub(super) commit: Option<GhRestCommitDetails>,
}

/// Nested `commit` object inside [`GhRestCommit`].
#[derive(Debug, Clone, Default, Deserialize)]
pub(super) struct GhRestCommitDetails {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) message: String,
}

/// Response from `GET /repos/{owner}/{repo}/commits/{sha}/check-runs`.
#[derive(Debug, Clone, Default, Deserialize)]
pub(super) struct GhRestCheckRunsResponse {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) check_runs: Vec<GhRestCheckRun>,
}

/// Single REST API check run entry.
#[derive(Debug, Clone, Default, Deserialize)]
pub(super) struct GhRestCheckRun {
    #[serde(default)]
    pub(super) name: Option<String>,
    #[serde(default)]
    pub(super) status: Option<String>,
    #[serde(default)]
    pub(super) conclusion: Option<String>,
    #[serde(default)]
    pub(super) html_url: Option<String>,
    #[serde(default)]
    pub(super) details_url: Option<String>,
}

/// Response from `GET /repos/{owner}/{repo}/commits/{sha}/status`.
#[derive(Debug, Clone, Default, Deserialize)]
pub(super) struct GhRestCombinedStatus {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) statuses: Vec<GhRestCommitStatus>,
}

/// Single REST API commit status entry.
#[derive(Debug, Clone, Default, Deserialize)]
pub(super) struct GhRestCommitStatus {
    #[serde(default)]
    pub(super) context: Option<String>,
    #[serde(default)]
    pub(super) state: Option<String>,
    #[serde(default)]
    pub(super) target_url: Option<String>,
}

/// Single annotation returned by `GET /repos/{owner}/{repo}/check-runs/{job}/annotations`.
#[derive(Debug, Clone, Default, Deserialize)]
pub(super) struct GhCheckAnnotation {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) path: String,
    #[serde(default)]
    pub(super) start_line: Option<u64>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) annotation_level: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) title: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) message: String,
}

/// Job details returned by `GET /repos/{owner}/{repo}/actions/jobs/{job}`.
#[derive(Debug, Clone, Default, Deserialize)]
pub(super) struct GhJobDetails {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) steps: Vec<GhJobStep>,
}

/// Single step inside [`GhJobDetails`].
#[derive(Debug, Clone, Default, Deserialize)]
pub(super) struct GhJobStep {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) name: String,
    #[serde(default)]
    pub(super) conclusion: Option<String>,
}

fn non_empty_trimmed(value: Option<String>) -> Option<String> {
    value
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn non_empty_upper(value: Option<String>) -> Option<String> {
    value
        .map(|s| s.trim().to_ascii_uppercase())
        .filter(|s| !s.is_empty())
}

impl From<GhRestCheckRun> for GhStatusCheck {
    fn from(run: GhRestCheckRun) -> Self {
        Self {
            typename: Some("CheckRun".to_string()),
            name: non_empty_trimmed(run.name),
            context: None,
            state: None,
            status: non_empty_upper(run.status),
            conclusion: non_empty_upper(run.conclusion),
            details_url: non_empty_trimmed(run.html_url)
                .or_else(|| non_empty_trimmed(run.details_url)),
            target_url: None,
        }
    }
}

impl From<GhRestCommitStatus> for GhStatusCheck {
    fn from(status: GhRestCommitStatus) -> Self {
        Self {
            typename: Some("StatusContext".to_string()),
            name: None,
            context: non_empty_trimmed(status.context),
            state: non_empty_upper(status.state),
            status: None,
            conclusion: None,
            details_url: None,
            target_url: non_empty_trimmed(status.target_url),
        }
    }
}

fn strip_control_and_collapse_spaces(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    let mut prev_space = true;
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            match chars.next() {
                Some('[') => {
                    let _ = chars.find(|ch| ('@'..='~').contains(ch));
                }
                Some(']') => {
                    let end = chars.find(|ch| matches!(ch, '\u{7}' | '\u{1b}'));
                    if end == Some('\u{1b}') {
                        let _ = chars.next();
                    }
                }
                _ => {}
            }
            continue;
        }
        if c.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else if !c.is_control() {
            out.push(c);
            prev_space = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

fn sanitize_single_line(raw: &str, max_chars: usize) -> Option<String> {
    if max_chars == 0 {
        return None;
    }
    let cleaned = strip_control_and_collapse_spaces(raw);
    if cleaned.is_empty() {
        return None;
    }
    let redacted = redact_secrets(&cleaned);
    let trimmed = redacted.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut chars = trimmed.chars();
    let bounded: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        let keep: String = bounded.chars().take(max_chars.saturating_sub(1)).collect();
        Some(format!("{}…", keep.trim_end()))
    } else {
        Some(bounded)
    }
}

/// Extracts and sanitizes the first non-empty line of a commit message, bounded to 140 chars.
pub(super) fn sanitize_commit_summary(message: &str) -> Option<String> {
    let first_line = message
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())?;
    sanitize_single_line(first_line, MAX_COMMIT_SUMMARY_CHARS)
}

/// Collects failing check names in stable order, deduplicated and capped at `limit`.
pub(super) fn collect_failed_check_names(checks: &[GhStatusCheck], limit: usize) -> Vec<String> {
    let mut out = Vec::new();
    for check in checks {
        if !matches!(classify_check(check), CheckOutcome::Failed) {
            continue;
        }
        let raw_name = check
            .name
            .as_deref()
            .or(check.context.as_deref())
            .unwrap_or("unnamed check");
        let name = sanitize_single_line(raw_name, MAX_COMMIT_SUMMARY_CHARS)
            .unwrap_or_else(|| "unnamed check".to_string());
        if !out.iter().any(|existing: &String| existing == &name) {
            out.push(name);
            if out.len() >= limit {
                break;
            }
        }
    }
    out
}

fn is_failed_step_conclusion(conclusion: Option<&str>) -> bool {
    let Some(c) = conclusion.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    matches!(
        c.to_ascii_lowercase().as_str(),
        "failure" | "cancelled" | "timed_out" | "action_required" | "startup_failure" | "error"
    )
}

fn truncate_head_utf8(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    let marker = "\n…[truncated]";
    let budget = max_bytes.saturating_sub(marker.len());
    let mut cut = budget.min(text.len());
    while cut > 0 && !text.is_char_boundary(cut) {
        cut -= 1;
    }
    let slice = &text[..cut];
    let clean = slice
        .rfind('\n')
        .filter(|&idx| idx > 0)
        .map_or(slice, |idx| &slice[..idx]);
    format!("{clean}{marker}")
}

/// Assembles a bounded, redacted summary of failed Actions steps and check-run annotations
/// for when raw job logs cannot be retrieved.
pub(super) fn format_job_fallback_summary(
    steps: &[GhJobStep],
    annotations: &[GhCheckAnnotation],
) -> Option<String> {
    let failed_steps: Vec<String> = steps
        .iter()
        .filter(|step| is_failed_step_conclusion(step.conclusion.as_deref()))
        .take(MAX_FALLBACK_STEPS)
        .map(|step| {
            let name =
                sanitize_single_line(&step.name, 160).unwrap_or_else(|| "unnamed step".to_string());
            let conclusion = step
                .conclusion
                .as_deref()
                .and_then(|c| sanitize_single_line(&c.to_ascii_lowercase(), 32))
                .unwrap_or_else(|| "failure".to_string());
            format!("- {name} ({conclusion})")
        })
        .collect();

    let formatted_annotations: Vec<String> = annotations
        .iter()
        .filter_map(|ann| {
            let raw_msg = if ann.message.trim().is_empty() {
                ann.title.as_str()
            } else {
                ann.message.as_str()
            };
            let msg = sanitize_single_line(raw_msg, MAX_ANNOTATION_MESSAGE_CHARS)?;
            let path = sanitize_single_line(&ann.path, 200);
            let level = sanitize_single_line(&ann.annotation_level.to_ascii_lowercase(), 32);
            let loc = match (path, ann.start_line.filter(|&line| line > 0)) {
                (Some(p), Some(line)) => format!("{p}:{line}"),
                (Some(p), None) => p,
                (None, _) => String::new(),
            };
            let line = match (loc.is_empty(), level) {
                (false, Some(lvl)) => format!("- {loc} [{lvl}] {msg}"),
                (false, None) => format!("- {loc} {msg}"),
                (true, Some(lvl)) => format!("- [{lvl}] {msg}"),
                (true, None) => format!("- {msg}"),
            };
            Some(line)
        })
        .take(MAX_FALLBACK_ANNOTATIONS)
        .collect();

    if failed_steps.is_empty() && formatted_annotations.is_empty() {
        return None;
    }

    let mut out = String::new();
    if !failed_steps.is_empty() {
        out.push_str("Failed steps:\n");
        out.push_str(&failed_steps.join("\n"));
    }
    if !formatted_annotations.is_empty() {
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str("Annotations:\n");
        out.push_str(&formatted_annotations.join("\n"));
    }

    let redacted = redact_secrets(&out);
    Some(truncate_head_utf8(&redacted, MAX_CHECK_LOG_BYTES))
}

/// Formats a [`ReviewRecord`] into the canonical `CROSS-REVIEW:` GitHub comment body.
#[must_use]
pub fn format_cross_review_comment(review: &ReviewRecord) -> String {
    let verdict_label = match review.verdict {
        ReviewVerdict::Approved => "APPROVED",
        ReviewVerdict::ChangesRequested => "CHANGES REQUESTED",
        ReviewVerdict::Commented => "COMMENTED",
    };
    let head = short_sha(&review.head_sha);

    let mut out = format!(
        "CROSS-REVIEW: {verdict_label} (reviewer: {}, head: {head})",
        review.reviewer_id
    );

    let summary = review.summary.trim();
    if !summary.is_empty() {
        out.push_str("\n\n");
        out.push_str(summary);
    }

    if !review.findings.is_empty() {
        out.push_str("\n\n### Findings\n");
        for (idx, finding) in review.findings.iter().enumerate() {
            let sev = severity_label(finding.severity);
            let _ = write!(
                out,
                "\n{}. **[{sev}]** `{}` — {}",
                idx + 1,
                finding.file_line,
                finding.summary
            );
            if let Some(trace) = finding
                .trace
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let _ = write!(out, "\n   - **Trace:** {trace}");
            }
            if let Some(fix) = finding
                .fix
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let _ = write!(out, "\n   - **Fix:** {fix}");
            }
        }
    }

    out
}

const fn severity_label(severity: FindingSeverity) -> &'static str {
    match severity {
        FindingSeverity::Critical => "CRITICAL",
        FindingSeverity::High => "HIGH",
        FindingSeverity::Medium => "MEDIUM",
        FindingSeverity::Low => "LOW",
    }
}

/// Normalizes a raw reviewer identity (from a `CROSS-REVIEW:` header or GitHub login)
/// into Bridge's canonical `(reviewer_id, reviewer_model)` pair.
///
/// - `Antigravity` / `Gemini` / `Neon` -> `("neon-mac", Some("Gemini Neon"))`
/// - `Claude` / `Opus` / `Tuppence` -> `("opus-mac", Some("Claude Opus"))`
/// - Any other non-empty name is preserved as `(trimmed, None)`.
#[must_use]
pub fn normalize_reviewer_identity(raw: &str) -> (String, Option<String>) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return ("github-reviewer".to_string(), None);
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("antigravity") || lower.contains("gemini") || lower.contains("neon") {
        return ("neon-mac".to_string(), Some("Gemini Neon".to_string()));
    }
    if lower.contains("claude") || lower.contains("opus") || lower.contains("tuppence") {
        return ("opus-mac".to_string(), Some("Claude Opus".to_string()));
    }
    (trimmed.to_string(), None)
}

/// Parses a `CROSS-REVIEW:` protocol header and summary from a GitHub comment or review body.
///
/// Matches ONLY the **first non-empty line** of `body` (so quoted `>` lines, inline backticks,
/// fenced code blocks, and mid-body mentions never false-match) and supports both protocol formats:
/// - Canonical: `CROSS-REVIEW: <VERDICT> (reviewer: <name>, head: <sha>)`
/// - Shorthand: `CROSS-REVIEW: <VERDICT> @ <sha> by <name>`
#[must_use]
pub fn parse_cross_review_comment(body: &str) -> Option<ParsedCrossReview> {
    let mut lines = body.lines().peekable();
    let header_line = loop {
        let line = lines.next()?;
        let trimmed = line.trim();
        if !trimmed.is_empty() {
            break trimmed;
        }
    };

    let prefix_len = "CROSS-REVIEW:".len();
    let prefix = header_line.get(..prefix_len)?;
    if !prefix.eq_ignore_ascii_case("CROSS-REVIEW:") {
        return None;
    }

    let rest = header_line.get(prefix_len..)?.trim();
    let (verdict, meta) = parse_verdict_prefix(rest)?;
    let (reviewer_id, head_sha) = if meta.is_empty() {
        (None, None)
    } else if meta.starts_with('(') {
        parse_canonical_meta(meta)?
    } else {
        let after_at = meta.strip_prefix('@')?;
        parse_shorthand_meta(after_at)?
    };

    let remaining: Vec<&str> = lines.collect();
    let summary_block = remaining.join("\n");
    let summary = summary_block
        .split("\n### Findings")
        .next()
        .unwrap_or("")
        .trim()
        .to_string();

    Some(ParsedCrossReview {
        verdict,
        reviewer_id,
        head_sha,
        summary,
    })
}

fn parse_verdict_prefix(rest: &str) -> Option<(ReviewVerdict, &str)> {
    const CANDIDATES: [(&str, ReviewVerdict); 4] = [
        ("CHANGES REQUESTED", ReviewVerdict::ChangesRequested),
        ("CHANGES_REQUESTED", ReviewVerdict::ChangesRequested),
        ("APPROVED", ReviewVerdict::Approved),
        ("COMMENTED", ReviewVerdict::Commented),
    ];

    for (label, verdict) in CANDIDATES {
        if let Some(head) = rest.get(..label.len())
            && head.eq_ignore_ascii_case(label)
        {
            let tail = rest.get(label.len()..)?;
            let valid_boundary = tail.is_empty()
                || tail.starts_with(char::is_whitespace)
                || tail.starts_with('(')
                || tail.starts_with('@');
            if valid_boundary {
                return Some((verdict, tail.trim()));
            }
        }
    }

    None
}

fn parse_canonical_meta(meta: &str) -> Option<(Option<String>, Option<String>)> {
    let inner = extract_balanced_parens(meta)?;

    let mut reviewer_id = None;
    let mut head_sha = None;

    for part in split_top_level_commas(inner) {
        let trimmed = part.trim();
        if let Some((key, val)) = trimmed.split_once(':') {
            let value = val.trim();
            if value.is_empty() {
                continue;
            }
            if key.trim().eq_ignore_ascii_case("reviewer") {
                reviewer_id = Some(value.to_string());
            } else if key.trim().eq_ignore_ascii_case("head") {
                head_sha = Some(value.to_string());
            }
        }
    }

    Some((reviewer_id, head_sha))
}

fn extract_balanced_parens(input: &str) -> Option<&str> {
    if !input.starts_with('(') {
        return None;
    }
    let mut depth = 0usize;
    let mut close_idx = None;
    for (idx, ch) in input.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    close_idx = Some(idx);
                    break;
                }
            }
            _ => {}
        }
    }
    let close = close_idx?;
    if !input.get(close + 1..)?.trim().is_empty() {
        return None;
    }
    input.get(1..close)
}

fn split_top_level_commas(input: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;

    for (idx, ch) in input.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                if let Some(slice) = input.get(start..idx) {
                    parts.push(slice);
                }
                start = idx + 1;
            }
            _ => {}
        }
    }
    if let Some(tail) = input.get(start..) {
        parts.push(tail);
    }
    parts
}

fn parse_shorthand_meta(after_at: &str) -> Option<(Option<String>, Option<String>)> {
    let trimmed = after_at.trim();
    if trimmed.is_empty() {
        return None;
    }

    let (sha_raw, remainder) = match trimmed.find(char::is_whitespace) {
        Some(idx) => (trimmed.get(..idx)?.trim(), trimmed.get(idx..)?.trim()),
        None => (trimmed, ""),
    };
    if sha_raw.is_empty() {
        return None;
    }

    if remainder.is_empty() {
        return Some((None, Some(sha_raw.to_string())));
    }

    let by_prefix = remainder.get(..2)?;
    let after_by = remainder.get(2..)?;
    if !by_prefix.eq_ignore_ascii_case("by") || !after_by.starts_with(char::is_whitespace) {
        return None;
    }

    let reviewer = after_by.trim();
    if reviewer.is_empty() {
        return None;
    }

    Some((Some(reviewer.to_string()), Some(sha_raw.to_string())))
}

/// Returns `true` if `s` is a canonical 36-char lowercase/uppercase UUID (`8-4-4-4-12` hex).
fn is_canonical_uuid(s: &str) -> bool {
    if s.len() != 36 {
        return false;
    }
    let bytes = s.as_bytes();
    for (idx, &b) in bytes.iter().enumerate() {
        if matches!(idx, 8 | 13 | 18 | 23) {
            if b != b'-' {
                return false;
            }
        } else if !b.is_ascii_hexdigit() {
            return false;
        }
    }
    true
}

/// Strips an ASCII `prefix` from `s` in any case. Never slices inside a multi-byte character, so
/// it is safe on arbitrary PR text.
fn strip_prefix_ignore_case<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let (head, rest) = s.split_at_checked(prefix.len())?;
    head.eq_ignore_ascii_case(prefix).then_some(rest)
}

/// Parses a single Bridge work-item ID token (either a full UUID or an exact 8-hex-char prefix,
/// rejecting longer hex strings such as 40-char git SHAs and short numeric GitHub issue IDs).
fn parse_bridge_item_id_token(raw: &str) -> Option<String> {
    let trimmed = raw.trim_matches(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '`' | '"' | '\'' | '(' | ')' | '[' | ']' | ',' | ';' | '.'
            )
    });
    let mut s = trimmed;
    for prefix in [
        "bridge://item/",
        "/item/",
        "item:",
        "task:",
        "parent:",
        "bridge-item:",
        "#",
    ] {
        if let Some(rest) = strip_prefix_ignore_case(s, prefix) {
            s = rest.trim_start_matches(['#', ' ']);
        }
    }
    // Strip trailing punctuation left after URL/path extraction.
    let s = s.trim_end_matches(['/', ')', ']', ',', '.', ';', ':']);
    if is_canonical_uuid(s) {
        return Some(s.to_ascii_lowercase());
    }
    if s.len() == 8 && s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Some(s.to_ascii_lowercase());
    }
    None
}

fn is_closing_keyword(word: &str) -> bool {
    let clean = word
        .trim_matches(|c: char| !c.is_ascii_alphanumeric())
        .to_ascii_lowercase();
    matches!(
        clean.as_str(),
        "close"
            | "closes"
            | "closed"
            | "fix"
            | "fixes"
            | "fixed"
            | "resolve"
            | "resolves"
            | "resolved"
            | "complete"
            | "completes"
            | "completed"
    )
}

fn push_unique(out: &mut Vec<String>, id: String) {
    if !out.contains(&id) {
        out.push(id);
    }
}

/// Extracts Bridge work-item IDs (full UUIDs or exact 8-hex-char prefixes) explicitly referenced
/// by closing directives (`Closes`, `Fixes`, `Resolves`, `Completes`) in a PR body.
///
/// Supports lists such as `Closes b29202c7, 1a78a2a5 and 09b04de0` or
/// `Fixes bridge://item/b29202c7-...` while ignoring GitHub issue numbers (`#123`) and commit SHAs.
pub(crate) fn extract_closing_item_refs(body: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in body.lines() {
        let tokens: Vec<&str> = line.split_whitespace().collect();
        let mut idx = 0;
        while idx < tokens.len() {
            if !is_closing_keyword(tokens[idx]) {
                idx += 1;
                continue;
            }
            let mut cursor = idx + 1;
            let mut matched_any = false;
            while cursor < tokens.len() {
                let tok = tokens[cursor];
                let lower = tok.trim_matches([',', ';', ':']).to_ascii_lowercase();
                if matches!(
                    lower.as_str(),
                    "and" | "&" | "item" | "items" | "task" | "tasks"
                ) {
                    cursor += 1;
                    continue;
                }
                // Split inline comma lists without spaces like `b29202c7,1a78a2a5`.
                let mut sub_matched = false;
                for piece in tok.split(',') {
                    if piece.is_empty() {
                        continue;
                    }
                    if let Some(id) = parse_bridge_item_id_token(piece) {
                        push_unique(&mut out, id);
                        matched_any = true;
                        sub_matched = true;
                    }
                }
                if sub_matched {
                    cursor += 1;
                    // Continue scanning if token ended with comma or next token is `and`/`&`/id.
                    continue;
                }
                break;
            }
            idx = if matched_any { cursor } else { idx + 1 };
        }
    }
    out
}

const ITEM_LINE_LABELS: [&str; 4] = ["parent:", "bridge-item:", "item:", "task:"];
const ITEM_LINK_PREFIX: &str = "bridge://item/";

/// Extracts the item ID from every `item-<uuid-or-8hex>` segment of a branch name.
fn branch_item_refs(branch: &str) -> Vec<String> {
    let mut out = Vec::new();
    for segment in branch.split('/') {
        let Some(rest) = strip_prefix_ignore_case(segment, "item-") else {
            continue;
        };
        for len in [36, 8] {
            let Some((id, trailing)) = rest.split_at_checked(len) else {
                continue;
            };
            let ends_cleanly = trailing.is_empty() || trailing.starts_with(['-', '_']);
            if ends_cleanly && let Some(id) = parse_bridge_item_id_token(id) {
                push_unique(&mut out, id);
                break;
            }
        }
    }
    out
}

fn trim_list_marker(line: &str) -> &str {
    line.trim().trim_start_matches(['-', '*', '>', ' '])
}

/// Removes the markdown that can hide an ID or a label. Emphasis is dropped, so `**Task**:`
/// reads `Task:`, and brackets become spaces, so link text is a word of its own.
fn strip_markdown(body: &str) -> String {
    body.chars()
        .filter(|c| !matches!(c, '*' | '_'))
        .map(|c| match c {
            '<' | '>' | '[' | ']' | '(' | ')' => ' ',
            other => other,
        })
        .collect()
}

/// The IDs listed directly after a label anywhere in a line, as in `Part of Task: 41f46a03`.
/// The list ends at the first other word, so an ID further on in a sentence isn't one.
fn inline_label_refs(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut listing = false;
    for token in line.split_whitespace() {
        let after_label = ITEM_LINE_LABELS
            .iter()
            .find_map(|label| strip_prefix_ignore_case(token, label));
        listing |= after_label.is_some();
        if !listing {
            continue;
        }
        let word = after_label.unwrap_or(token);
        let mut ids = word
            .split(',')
            .filter_map(parse_bridge_item_id_token)
            .peekable();
        let joins = matches!(word, "" | "," | "&") || word.eq_ignore_ascii_case("and");
        listing = ids.peek().is_some() || joins;
        for id in ids {
            push_unique(&mut out, id);
        }
    }
    out
}

/// Extracts every Bridge work item a PR says it is for: branch segments, `Parent:` / `Item:` /
/// `Task:` / `Bridge-Item:` labels, `bridge://item/<id>` links, and closing directives, with or
/// without markdown around them.
///
/// Unlike [`extract_linked_item_ref`], which picks one parent, this feeds the goal merge gate,
/// so it must not drop a reference because the PR names another item first. It reads more
/// formatting than parent linking and auto-close do: here a missed reference lets a PR merge
/// without its approval card.
#[must_use]
pub fn extract_task_refs(branch: &str, body: &str) -> Vec<String> {
    let mut out = branch_item_refs(branch);
    let body = strip_markdown(body);
    for line in body.lines() {
        let trimmed = trim_list_marker(line);
        for label in ITEM_LINE_LABELS {
            if let Some(rest) = strip_prefix_ignore_case(trimmed, label) {
                for id in rest
                    .split(|c: char| c.is_whitespace() || c == ',')
                    .filter_map(parse_bridge_item_id_token)
                {
                    push_unique(&mut out, id);
                }
            }
        }
        for id in inline_label_refs(line) {
            push_unique(&mut out, id);
        }
        // Links can sit inside markdown, e.g. `[task](bridge://item/<id>)`. ASCII lowercasing
        // keeps byte offsets.
        for link in line.to_ascii_lowercase().split(ITEM_LINK_PREFIX).skip(1) {
            let end = link
                .find(|c: char| !c.is_ascii_hexdigit() && c != '-')
                .unwrap_or(link.len());
            if let Some(id) = parse_bridge_item_id_token(&link[..end]) {
                push_unique(&mut out, id);
            }
        }
    }
    for id in extract_closing_item_refs(&body) {
        push_unique(&mut out, id);
    }
    out
}

/// Extracts a single Bridge parent work-item reference from a PR's branch name or body:
/// 1. Branch segment `item-<uuid-or-8hex>` (e.g. `bridge/neon-mac/item-621755a7`),
/// 2. Explicit `Parent:` / `Item:` / `Task:` / `Bridge-Item:` line or `bridge://item/<id>` link,
/// 3. Unambiguous single closing reference (`Closes <id>` when exactly one ref is listed).
pub(crate) fn extract_linked_item_ref(branch: &str, body: &str) -> Option<String> {
    if let Some(id) = branch_item_refs(branch).into_iter().next() {
        return Some(id);
    }

    for line in body.lines() {
        let trimmed = trim_list_marker(line);
        for label in ITEM_LINE_LABELS {
            if let Some(rest) = strip_prefix_ignore_case(trimmed, label)
                && let Some(first) = rest.split_whitespace().next()
                && let Some(id) = parse_bridge_item_id_token(first)
            {
                return Some(id);
            }
        }
        for tok in trimmed.split_whitespace() {
            if tok.to_ascii_lowercase().contains(ITEM_LINK_PREFIX)
                && let Some(id) = parse_bridge_item_id_token(tok)
            {
                return Some(id);
            }
        }
    }

    let closing = extract_closing_item_refs(body);
    if closing.len() == 1 {
        return closing.into_iter().next();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{
        GhStatusCheck, detect_author_model, extract_closing_item_refs, extract_linked_item_ref,
        extract_task_refs, parse_bridge_branch_agent, summarize_checks_status,
    };

    #[test]
    fn summarize_checks_status_fails_closed_on_malformed_or_running_checks() {
        // Unrecognized StatusContext.state must fail closed as pending, never green.
        for bad_state in ["ACTION_REQUIRED", "UNKNOWN", "MALFORMED"] {
            let check = GhStatusCheck {
                typename: Some("StatusContext".to_string()),
                context: Some("external/check".to_string()),
                state: Some(bad_state.to_string()),
                ..GhStatusCheck::default()
            };
            assert_eq!(
                summarize_checks_status(&[check]).as_deref(),
                Some("pending"),
                "expected unrecognized StatusContext.state {bad_state:?} to be pending"
            );
        }

        // Re-running CheckRun with non-COMPLETED status + stale conclusion: "SUCCESS" -> pending.
        for status in [
            "IN_PROGRESS",
            "QUEUED",
            "WAITING",
            "PENDING",
            "REQUESTED",
            "UNRECOGNIZED",
        ] {
            let check = GhStatusCheck {
                typename: Some("CheckRun".to_string()),
                name: Some("ci / test".to_string()),
                status: Some(status.to_string()),
                conclusion: Some("SUCCESS".to_string()),
                ..GhStatusCheck::default()
            };
            assert_eq!(
                summarize_checks_status(&[check]).as_deref(),
                Some("pending"),
                "expected non-completed CheckRun status {status:?} with stale SUCCESS to be pending"
            );
        }

        // COMPLETED CheckRun with missing, blank, or unknown conclusion -> pending (fail closed).
        for conclusion in [None, Some(""), Some("   "), Some("UNKNOWN_CONCLUSION")] {
            let check = GhStatusCheck {
                typename: Some("CheckRun".to_string()),
                name: Some("ci / test".to_string()),
                status: Some("COMPLETED".to_string()),
                conclusion: conclusion.map(str::to_string),
                ..GhStatusCheck::default()
            };
            assert_eq!(
                summarize_checks_status(&[check]).as_deref(),
                Some("pending"),
                "expected COMPLETED CheckRun with conclusion {conclusion:?} to be pending"
            );
        }

        // COMPLETED CheckRun with explicit SKIPPED / NEUTRAL remains green.
        for neutral in ["SKIPPED", "NEUTRAL"] {
            let check = GhStatusCheck {
                typename: Some("CheckRun".to_string()),
                name: Some("ci / docs-only".to_string()),
                status: Some("COMPLETED".to_string()),
                conclusion: Some(neutral.to_string()),
                ..GhStatusCheck::default()
            };
            assert_eq!(
                summarize_checks_status(&[check]).as_deref(),
                Some("green"),
                "expected COMPLETED CheckRun with conclusion {neutral:?} to be green"
            );
        }
    }

    #[test]
    fn task_refs_include_every_named_item_and_survive_multibyte_text() {
        let body = "\
Closes 11111111, 22222222
- Task: 33333333, 44444444
Parent: `55555555`
See [the task](bridge://item/77d682cd-d9af-47a9-89b0-f0aa5f1f0b78).
Mentions 99999999 in passing; fixed #12.
……… Fixes “quoted” text
";
        assert_eq!(
            extract_task_refs("bridge/opus-mac/item-66666666-fix", body),
            [
                "66666666",
                "33333333",
                "44444444",
                "55555555",
                "77d682cd-d9af-47a9-89b0-f0aa5f1f0b78",
                "11111111",
                "22222222",
            ]
        );
        assert_eq!(
            extract_task_refs("feature/é-item", ""),
            Vec::<String>::new()
        );
        assert_eq!(extract_linked_item_ref("item-é1234567", "………"), None);
    }

    #[test]
    fn task_refs_see_through_markdown_and_labels_mid_line() {
        let body = "\
Closes **11111111** and _22222222_
**Task**: 33333333
Task: [44444444](https://example.com/t/1)
Part of Task: 55555555, 66666666 and aaaaaaaa
Fixes <77777777>
";
        assert_eq!(
            extract_task_refs("", body),
            [
                "33333333", "44444444", "55555555", "66666666", "aaaaaaaa", "11111111", "22222222",
                "77777777",
            ]
        );

        let prose = "\
Reverts 88888888 from the **last** run.
This is part of the task: see 99999999.
Fixes **#123** and commit _49c2530f8a1234567890abcdef1234567890abcd_
";
        assert_eq!(extract_task_refs("", prose), Vec::<String>::new());
    }

    #[test]
    fn markdown_does_not_widen_auto_close() {
        assert_eq!(
            extract_closing_item_refs("Closes **11111111**"),
            Vec::<String>::new()
        );
        assert_eq!(extract_linked_item_ref("", "Part of Task: 11111111"), None);
    }

    #[test]
    fn bridge_branch_agent_and_model_detection() {
        assert_eq!(
            parse_bridge_branch_agent("bridge/neon-mac/project-skills-v2"),
            Some("neon-mac")
        );
        assert_eq!(
            parse_bridge_branch_agent("bridge/opus-mac/item-diff"),
            Some("opus-mac")
        );
        assert_eq!(parse_bridge_branch_agent("main"), None);
        assert_eq!(parse_bridge_branch_agent("bridge/neon-mac/"), None);

        assert_eq!(
            detect_author_model(
                "Plain PR body without author header",
                "bridge/neon-mac/skills"
            ),
            "Antigravity"
        );
        assert_eq!(
            detect_author_model(
                "Plain PR body without author header",
                "bridge/opus-mac/item-diff"
            ),
            "Claude"
        );
        assert_eq!(
            detect_author_model("", "neon/tabbed-item-review"),
            "Antigravity"
        );
    }

    #[test]
    fn closing_and_linked_item_ref_extraction_handles_uuids_prefixes_and_rejects_shas() {
        let body = "\
Summary of changes.
Closes b29202c7, `1a78a2a5` and item:09b04de0
Fixes bridge://item/77d682cd-d9af-47a9-89b0-f0aa5f1f0b78
Fixes #123
Fixed commit 49c2530f8a1234567890abcdef1234567890abcd
";
        assert_eq!(
            extract_closing_item_refs(body),
            vec![
                "b29202c7".to_string(),
                "1a78a2a5".to_string(),
                "09b04de0".to_string(),
                "77d682cd-d9af-47a9-89b0-f0aa5f1f0b78".to_string(),
            ]
        );

        assert_eq!(
            extract_linked_item_ref("bridge/neon-mac/item-621755a7", ""),
            Some("621755a7".to_string())
        );
        assert_eq!(
            extract_linked_item_ref("bridge/neon-mac/item-621755a7-followup", ""),
            Some("621755a7".to_string())
        );
        assert_eq!(
            extract_linked_item_ref("bridge/neon-mac/feature", "Parent: `0d9b23ef`"),
            Some("0d9b23ef".to_string())
        );
        // Single closing ref links parent; multi-task closing body does not guess one parent.
        assert_eq!(
            extract_linked_item_ref("bridge/neon-mac/feature", "Closes 0d9b23ef"),
            Some("0d9b23ef".to_string())
        );
        assert_eq!(
            extract_linked_item_ref("bridge/neon-mac/stack", body),
            Some("77d682cd-d9af-47a9-89b0-f0aa5f1f0b78".to_string())
        );
        assert_eq!(
            extract_linked_item_ref("bridge/neon-mac/stack", "Closes b29202c7, 1a78a2a5"),
            None
        );
    }

    #[test]
    fn closing_item_refs_ignore_bare_ids_and_non_closing_references() {
        let non_closing = "\
b29202c7
Task: 1a78a2a5
Parent: 09b04de0
Item: 77d682cd-d9af-47a9-89b0-f0aa5f1f0b78
Part of item 11111111 and related to 22222222.
See bridge://item/33333333 for context.
Ref: 44444444
";
        assert_eq!(extract_closing_item_refs(non_closing), Vec::<String>::new());

        let explicit = "\
Closes a1b2c3d4
Fixes e5f60718
Resolves 77d682cd-d9af-47a9-89b0-f0aa5f1f0b78
Also mentions 99999999 in prose.
";
        assert_eq!(
            extract_closing_item_refs(explicit),
            vec![
                "a1b2c3d4".to_string(),
                "e5f60718".to_string(),
                "77d682cd-d9af-47a9-89b0-f0aa5f1f0b78".to_string(),
            ]
        );
    }
}
