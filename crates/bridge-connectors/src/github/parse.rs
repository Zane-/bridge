//! Parsing and formatting helpers for GitHub PR metadata and `CROSS-REVIEW:` comments.

use std::fmt::Write as _;

use bridge_core::{FindingSeverity, ReviewRecord, ReviewVerdict};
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
    #[serde(default)]
    pub(super) author: Option<GhActor>,
    #[serde(default)]
    pub(super) state: Option<String>,
    #[serde(default, rename = "mergedAt")]
    pub(super) merged_at: Option<String>,
}

impl GhPullRequest {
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
            "PENDING" | "EXPECTED" | "QUEUED" | "IN_PROGRESS" => CheckOutcome::Pending,
            "FAILURE" | "ERROR" | "TIMED_OUT" | "CANCELLED" => CheckOutcome::Failed,
            _ => CheckOutcome::Neutral,
        };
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

    match check
        .status
        .as_deref()
        .map(|s| s.trim().to_ascii_uppercase())
        .as_deref()
    {
        Some("COMPLETED") => CheckOutcome::Neutral,
        _ => CheckOutcome::Pending,
    }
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

#[cfg(test)]
mod tests {
    use super::{detect_author_model, parse_bridge_branch_agent};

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
}
