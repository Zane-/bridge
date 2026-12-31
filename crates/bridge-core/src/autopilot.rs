//! Project Autopilots (`0d9b23ef`): admin-defined event-driven and scheduled rules executed by
//! the Bridge hub (never bypassing cross-model review, verification suites, or live CI gates).
//!
//! Supported triggers:
//! - `pr_head_updated`: non-draft open PR created or its `head_sha` advances.
//! - `verification_failed`: a hub verification suite finishes in `failed`, `timed_out`, or `error`.
//! - `verification_passed`: every required hub verification suite passes at a PR's exact head
//!   with the currently configured command argv.
//! - `checks_failed`: a PR's GitHub/CI `checks_status` transitions into a failed state.
//! - `checks_passed`: a PR's GitHub/CI `checks_status` transitions into a green/passing state.
//! - `changes_requested`: a review with `changes_requested` is submitted.
//! - `schedule`: fixed-interval recurring wakeup (`schedule_interval_mins`).
//!
//! Supported actions:
//! - `run_verify`: queues hub verification suites on the PR's exact `head_sha`.
//! - `post_wakeup`: posts a transparent `[Autopilot: <name>]` system wakeup message authored by
//!   `bridge` (`SYSTEM_AUTHOR_ID`) so standard dispatcher read-only & bounce-cap guardrails apply.
//! - `health_check`: runs a deterministic hub audit over open PRs, review buckets, blocked tasks,
//!   expired claim leases, and pending approvals, posting a structured report that `@mentions`
//!   only the responsible authors/reviewers (and staying quiet on scheduled ticks when all clear).
//! - `auto_merge`: attempts a hub-gated merge for eligible open non-draft PRs when the project
//!   enables `auto_merge` and all cross-model, verification, and live CI gates pass.
//! - `cleanup_worktrees`: deterministically removes clean, idle merged/closed Bridge ephemeral
//!   worktrees and clean detached `.claude/worktrees/review-*` / `sync-*` checkouts, then prunes
//!   git worktree metadata.
//! - `cleanup_caches`: deterministically sweeps idle language-specific build, test, and bundler
//!   caches (`Rust`, `Node`, `Python`, `Swift/iOS`, `Go`) for the project's detected toolchains
//!   without touching active runs or source files.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::{BridgeError, BridgeResult, VerificationRun, VerifySuite};

/// Maximum autopilot rules allowed per project.
pub const MAX_AUTOPILOT_RULES_PER_PROJECT: usize = 24;
/// Default cooldown between consecutive fires of the same rule (seconds).
pub const DEFAULT_AUTOPILOT_COOLDOWN_SECS: u64 = 300;
/// Minimum allowed cooldown (seconds).
pub const MIN_AUTOPILOT_COOLDOWN_SECS: u64 = 30;
/// Maximum allowed cooldown (seconds, 24 hours).
pub const MAX_AUTOPILOT_COOLDOWN_SECS: u64 = 86_400;
/// Minimum schedule interval (minutes).
pub const MIN_SCHEDULE_INTERVAL_MINS: u32 = 5;
/// Maximum schedule interval (minutes, 7 days).
pub const MAX_SCHEDULE_INTERVAL_MINS: u32 = 10_080;
/// Maximum length of an autopilot rule name.
pub const MAX_AUTOPILOT_NAME_CHARS: usize = 80;
/// Maximum length of an autopilot rule description.
pub const MAX_AUTOPILOT_DESCRIPTION_CHARS: usize = 400;
/// Maximum length of an autopilot prompt template.
pub const MAX_AUTOPILOT_PROMPT_CHARS: usize = 1000;
/// Maximum audit run entries retained per autopilot rule.
pub const MAX_AUTOPILOT_RUNS_PER_RULE: usize = 200;
/// Hub-controlled `external_ref` prefix attached to read-only autopilot wakeup messages.
pub const AUTOPILOT_EXTERNAL_REF_PREFIX: &str = "autopilot:";
/// Hub-controlled `external_ref` prefix attached to internal autopilot **work** wakeups
/// (authenticated Bridge `changes_requested` reviews and hub `verification_failed` runs) that may
/// escalate to `worktree_edit` when the project enables `allow_agent_worktree_edit`.
pub const AUTOPILOT_WORK_EXTERNAL_REF_PREFIX: &str = "autopilot-work:";
/// Hub-controlled `external_ref` prefix attached to messages posted by
/// [`AutopilotAction::HealthCheck`] so the dispatcher can reliably select
/// [`crate::SkillMode::HealthCheck`] without scanning untrusted message body text.
pub const AUTOPILOT_HEALTH_EXTERNAL_REF_PREFIX: &str = "autopilot-health:";

/// Event or schedule condition that activates an [`AutopilotRule`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutopilotTrigger {
    /// Fires when an open, non-draft PR is created or its 40-char `head_sha` advances.
    PrHeadUpdated,
    /// Fires when a hub verification run finishes in `failed`, `timed_out`, or `error`.
    VerificationFailed,
    /// Fires when every required verification suite has passed at a PR's exact head with the
    /// currently configured argv.
    VerificationPassed,
    /// Fires when a PR's CI/presubmit checks transition to a failed state.
    ChecksFailed,
    /// Fires when a PR's CI/presubmit checks transition to a green/passing state.
    ChecksPassed,
    /// Fires when a review with `verdict == changes_requested` is submitted.
    ChangesRequested,
    /// Fires periodically every `schedule_interval_mins` minutes.
    Schedule,
}

impl AutopilotTrigger {
    /// Stable lowercase wire/storage string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PrHeadUpdated => "pr_head_updated",
            Self::VerificationFailed => "verification_failed",
            Self::VerificationPassed => "verification_passed",
            Self::ChecksFailed => "checks_failed",
            Self::ChecksPassed => "checks_passed",
            Self::ChangesRequested => "changes_requested",
            Self::Schedule => "schedule",
        }
    }
}

impl FromStr for AutopilotTrigger {
    type Err = BridgeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "pr_head_updated" => Ok(Self::PrHeadUpdated),
            "verification_failed" => Ok(Self::VerificationFailed),
            "verification_passed" => Ok(Self::VerificationPassed),
            "checks_failed" => Ok(Self::ChecksFailed),
            "checks_passed" => Ok(Self::ChecksPassed),
            "changes_requested" => Ok(Self::ChangesRequested),
            "schedule" => Ok(Self::Schedule),
            other => Err(BridgeError::InvalidInput(format!(
                "invalid autopilot trigger '{other}'"
            ))),
        }
    }
}

impl fmt::Display for AutopilotTrigger {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Safe, hub-enforced action executed when an [`AutopilotRule`] triggers.
///
/// [`AutopilotAction::AutoMerge`] always delegates to the hub's gated auto-merge policy (requiring
/// project `auto_merge` opt-in, cross-model approval at the exact head, required verification
/// suites, and green live CI checks).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutopilotAction {
    /// Queues hub verification suites (`start_verifications`) on the PR's exact `head_sha`.
    RunVerify,
    /// Posts a transparent `[Autopilot: <name>]` system wakeup message authored by `bridge`.
    PostWakeup,
    /// Runs a deterministic hub audit over open PRs, blockers, expired leases, and pending cards.
    HealthCheck,
    /// Attempts a gated hub auto-merge when all cross-model, verification, and CI checks pass.
    AutoMerge,
    /// Deterministically removes clean, idle merged/closed ephemeral and detached review worktrees.
    CleanupWorktrees,
    /// Deterministically sweeps idle build/test/bundler caches for the project's detected toolchains.
    CleanupCaches,
}

impl AutopilotAction {
    /// Stable lowercase wire/storage string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::RunVerify => "run_verify",
            Self::PostWakeup => "post_wakeup",
            Self::HealthCheck => "health_check",
            Self::AutoMerge => "auto_merge",
            Self::CleanupWorktrees => "cleanup_worktrees",
            Self::CleanupCaches => "cleanup_caches",
        }
    }
}

impl FromStr for AutopilotAction {
    type Err = BridgeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "run_verify" => Ok(Self::RunVerify),
            "post_wakeup" => Ok(Self::PostWakeup),
            "health_check" => Ok(Self::HealthCheck),
            "auto_merge" => Ok(Self::AutoMerge),
            "cleanup_worktrees" => Ok(Self::CleanupWorktrees),
            "cleanup_caches" => Ok(Self::CleanupCaches),
            other => Err(BridgeError::InvalidInput(format!(
                "invalid autopilot action '{other}'"
            ))),
        }
    }
}

impl fmt::Display for AutopilotAction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Canonical classification of a pull request's `checks_status` summary string.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChecksStatusClass {
    /// All reported checks passed (`passing`, `passed`, `green`, `success`, `succeeded`).
    Green,
    /// One or more checks are still pending, running, queued, or in progress.
    Pending,
    /// One or more checks failed, errored, timed out, or were cancelled.
    Failed,
    /// Status is absent, blank, or unrecognized.
    Unknown,
}

/// Classifies an optional `checks_status` string into a canonical [`ChecksStatusClass`].
#[must_use]
pub fn classify_checks_status(status: Option<&str>) -> ChecksStatusClass {
    let Some(trimmed) = status.map(str::trim).filter(|s| !s.is_empty()) else {
        return ChecksStatusClass::Unknown;
    };
    let lower = trimmed.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "passing" | "passed" | "green" | "success" | "succeeded"
    ) {
        return ChecksStatusClass::Green;
    }
    if lower.contains("fail")
        || lower.contains("error")
        || lower.contains("cancel")
        || lower.contains("timed_out")
        || lower.contains("timeout")
    {
        return ChecksStatusClass::Failed;
    }
    if lower.contains("pending")
        || lower.contains("running")
        || lower.contains("queued")
        || lower.contains("in_progress")
    {
        return ChecksStatusClass::Pending;
    }
    ChecksStatusClass::Unknown
}

/// Recorded outcome of one [`AutopilotRun`] evaluation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutopilotRunOutcome {
    /// Rule executed its action.
    Fired,
    /// Skipped because the rule fired within its cooldown window.
    SkippedCooldown,
    /// Skipped because global dispatcher pause is enabled.
    SkippedPaused,
    /// Skipped cleanly because prerequisites (e.g. project `verify_suites` or target handle) were absent.
    SkippedUnconfigured,
    /// Execution failed with an error (recorded in `summary`).
    Error,
}

impl AutopilotRunOutcome {
    /// Stable lowercase wire/storage string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Fired => "fired",
            Self::SkippedCooldown => "skipped_cooldown",
            Self::SkippedPaused => "skipped_paused",
            Self::SkippedUnconfigured => "skipped_unconfigured",
            Self::Error => "error",
        }
    }
}

impl FromStr for AutopilotRunOutcome {
    type Err = BridgeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "fired" => Ok(Self::Fired),
            "skipped_cooldown" => Ok(Self::SkippedCooldown),
            "skipped_paused" => Ok(Self::SkippedPaused),
            "skipped_unconfigured" => Ok(Self::SkippedUnconfigured),
            "error" => Ok(Self::Error),
            other => Err(BridgeError::InvalidInput(format!(
                "invalid autopilot run outcome '{other}'"
            ))),
        }
    }
}

impl fmt::Display for AutopilotRunOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Persisted project autopilot rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutopilotRule {
    /// Unique rule UUID.
    pub id: String,
    /// Owning project slug.
    pub project_slug: String,
    /// Human-friendly rule name.
    pub name: String,
    /// Optional concise explanation of what this rule automates.
    #[serde(default)]
    pub description: String,
    /// When `false`, the rule is paused and never fires automatically.
    pub enabled: bool,
    /// Trigger condition.
    pub trigger: AutopilotTrigger,
    /// Recurrence interval in minutes (required when `trigger == Schedule`).
    #[serde(default)]
    pub schedule_interval_mins: Option<u32>,
    /// Action performed when triggered.
    pub action: AutopilotAction,
    /// Target recipient for `PostWakeup`: `"author"`, `"opposite_reviewer"`, or an explicit agent handle.
    #[serde(default)]
    pub target_agent: Option<String>,
    /// Target channel for `PostWakeup` (`"reviews"`, `"general"`, `"item"`, or custom channel name).
    pub channel: String,
    /// Prompt template for `PostWakeup` (supports `{pr}`, `{title}`, `{sha}`, `{suite}`, `{agent}`, `{project}`).
    #[serde(default)]
    pub prompt_template: String,
    /// Minimum seconds between consecutive automatic fires of this rule.
    pub cooldown_secs: u64,
    /// Admin handle that created the rule.
    pub created_by: String,
    /// RFC 3339 UTC timestamp of the last successful `Fired` run.
    #[serde(default)]
    pub last_fired_at: Option<String>,
    /// Concise summary of the last recorded run.
    #[serde(default)]
    pub last_fire_summary: Option<String>,
    /// Total number of `Fired` executions.
    pub fire_count: u64,
    /// RFC 3339 UTC creation timestamp.
    pub created_at: String,
    /// RFC 3339 UTC last update timestamp.
    pub updated_at: String,
}

/// Input for creating a new [`AutopilotRule`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateAutopilotRule {
    /// Owning project slug.
    #[serde(alias = "project")]
    pub project_slug: String,
    /// Rule name.
    pub name: String,
    /// Optional description.
    #[serde(default)]
    pub description: String,
    /// Enabled state (defaults to `true`).
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Trigger condition.
    pub trigger: AutopilotTrigger,
    /// Recurrence interval in minutes (only for `Schedule`).
    #[serde(default)]
    pub schedule_interval_mins: Option<u32>,
    /// Action to execute.
    pub action: AutopilotAction,
    /// Target handle or `"author"` / `"opposite_reviewer"` (for `PostWakeup`).
    #[serde(default)]
    pub target_agent: Option<String>,
    /// Destination channel (defaults to `"reviews"`).
    #[serde(default)]
    pub channel: Option<String>,
    /// Wakeup prompt template.
    #[serde(default)]
    pub prompt_template: String,
    /// Cooldown in seconds (defaults to [`DEFAULT_AUTOPILOT_COOLDOWN_SECS`]).
    #[serde(default)]
    pub cooldown_secs: Option<u64>,
    /// Admin handle creating this rule (set by server).
    #[serde(default)]
    pub created_by: String,
}

/// Partial update for an existing [`AutopilotRule`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateAutopilotRule {
    /// Updated name.
    #[serde(default)]
    pub name: Option<String>,
    /// Updated description.
    #[serde(default)]
    pub description: Option<String>,
    /// Enable/disable toggle.
    #[serde(default)]
    pub enabled: Option<bool>,
    /// Updated trigger.
    #[serde(default)]
    pub trigger: Option<AutopilotTrigger>,
    /// Updated schedule interval (use `Some(None)` to clear).
    #[serde(default)]
    pub schedule_interval_mins: Option<Option<u32>>,
    /// Updated action.
    #[serde(default)]
    pub action: Option<AutopilotAction>,
    /// Updated target agent (use `Some(None)` to clear).
    #[serde(default)]
    pub target_agent: Option<Option<String>>,
    /// Updated channel.
    #[serde(default)]
    pub channel: Option<String>,
    /// Updated prompt template.
    #[serde(default)]
    pub prompt_template: Option<String>,
    /// Updated cooldown seconds.
    #[serde(default)]
    pub cooldown_secs: Option<u64>,
}

/// Audit record for one autopilot evaluation or fire.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutopilotRun {
    /// Unique audit run UUID.
    pub id: String,
    /// Owning [`AutopilotRule`] ID.
    pub rule_id: String,
    /// Owning project slug.
    pub project_slug: String,
    /// Stable deduplication key for the triggering event (e.g. `"pr:<item>:<sha>"`).
    pub trigger_ref: String,
    /// Cooldown scope key (e.g. `"item:<id>"`, `"sha:<sha>"`, or `"project:<slug>"`).
    #[serde(default)]
    pub scope_key: String,
    /// Evaluation outcome.
    pub outcome: AutopilotRunOutcome,
    /// Human-readable summary of what happened.
    pub summary: String,
    /// RFC 3339 UTC timestamp.
    pub created_at: String,
}

/// Input for recording one [`AutopilotRun`] audit row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordAutopilotRun {
    /// Owning rule ID.
    pub rule_id: String,
    /// Owning project slug.
    pub project_slug: String,
    /// Deduplication key.
    pub trigger_ref: String,
    /// Cooldown scope key (e.g. `"item:<id>"`, `"sha:<sha>"`, or `"project:<slug>"`).
    #[serde(default)]
    pub scope_key: String,
    /// Evaluation outcome.
    pub outcome: AutopilotRunOutcome,
    /// Concise summary.
    pub summary: String,
}

const fn default_true() -> bool {
    true
}

/// Normalized, validated rule specification ready for persistence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedAutopilotSpec {
    /// Normalized rule name.
    pub name: String,
    /// Normalized description.
    pub description: String,
    /// Validated trigger.
    pub trigger: AutopilotTrigger,
    /// Validated schedule interval.
    pub schedule_interval_mins: Option<u32>,
    /// Validated action.
    pub action: AutopilotAction,
    /// Normalized target agent.
    pub target_agent: Option<String>,
    /// Normalized channel name.
    pub channel: String,
    /// Normalized prompt template.
    pub prompt_template: String,
    /// Validated cooldown in seconds.
    pub cooldown_secs: u64,
}

fn validate_trigger_action_pair(
    trigger: AutopilotTrigger,
    action: AutopilotAction,
) -> BridgeResult<()> {
    if action == AutopilotAction::RunVerify && trigger != AutopilotTrigger::PrHeadUpdated {
        return Err(BridgeError::InvalidInput(
            "run_verify action is only allowed with pr_head_updated trigger (prevents failure retry loops)"
                .to_string(),
        ));
    }
    if matches!(
        action,
        AutopilotAction::HealthCheck
            | AutopilotAction::CleanupWorktrees
            | AutopilotAction::CleanupCaches
    ) && trigger != AutopilotTrigger::Schedule
    {
        return Err(BridgeError::InvalidInput(format!(
            "{} action is only allowed with schedule trigger",
            action.as_str()
        )));
    }
    if action == AutopilotAction::AutoMerge
        && !matches!(
            trigger,
            AutopilotTrigger::ChecksPassed
                | AutopilotTrigger::VerificationPassed
                | AutopilotTrigger::PrHeadUpdated
        )
    {
        return Err(BridgeError::InvalidInput(
            "auto_merge action is only allowed with checks_passed, verification_passed, or pr_head_updated triggers"
                .to_string(),
        ));
    }
    Ok(())
}

/// Validates and normalizes an autopilot rule's configuration fields.
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] if any field violates constraints.
#[allow(clippy::too_many_arguments)]
pub fn validate_autopilot_spec(
    name: &str,
    description: &str,
    trigger: AutopilotTrigger,
    schedule_interval_mins: Option<u32>,
    action: AutopilotAction,
    target_agent: Option<&str>,
    channel: Option<&str>,
    prompt_template: &str,
    cooldown_secs: Option<u64>,
) -> BridgeResult<ValidatedAutopilotSpec> {
    let name = name.trim().to_string();
    if name.is_empty() || name.chars().count() > MAX_AUTOPILOT_NAME_CHARS {
        return Err(BridgeError::InvalidInput(format!(
            "autopilot rule name must be 1..={MAX_AUTOPILOT_NAME_CHARS} characters"
        )));
    }
    let description = description.trim().to_string();
    if description.chars().count() > MAX_AUTOPILOT_DESCRIPTION_CHARS {
        return Err(BridgeError::InvalidInput(format!(
            "autopilot description must be at most {MAX_AUTOPILOT_DESCRIPTION_CHARS} characters"
        )));
    }

    let cooldown = cooldown_secs.unwrap_or(DEFAULT_AUTOPILOT_COOLDOWN_SECS);
    if !(MIN_AUTOPILOT_COOLDOWN_SECS..=MAX_AUTOPILOT_COOLDOWN_SECS).contains(&cooldown) {
        return Err(BridgeError::InvalidInput(format!(
            "cooldown_secs must be {MIN_AUTOPILOT_COOLDOWN_SECS}..={MAX_AUTOPILOT_COOLDOWN_SECS}"
        )));
    }

    validate_trigger_action_pair(trigger, action)?;

    let interval = match trigger {
        AutopilotTrigger::Schedule => {
            let mins = schedule_interval_mins.ok_or_else(|| {
                BridgeError::InvalidInput(
                    "schedule_interval_mins is required for schedule trigger".to_string(),
                )
            })?;
            if !(MIN_SCHEDULE_INTERVAL_MINS..=MAX_SCHEDULE_INTERVAL_MINS).contains(&mins) {
                return Err(BridgeError::InvalidInput(format!(
                    "schedule_interval_mins must be {MIN_SCHEDULE_INTERVAL_MINS}..={MAX_SCHEDULE_INTERVAL_MINS}"
                )));
            }
            Some(mins)
        }
        _ => None,
    };

    let channel_clean = channel
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("reviews")
        .trim_start_matches('#')
        .to_ascii_lowercase();
    if channel_clean.len() > 40
        || !channel_clean
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
    {
        return Err(BridgeError::InvalidInput(format!(
            "invalid autopilot channel '{channel_clean}' (use reviews, general, item, or a [a-z0-9_-] slug)"
        )));
    }

    let target_clean = target_agent
        .map(|s| s.trim().trim_start_matches('@').to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    if let Some(ref target) = target_clean
        && (target.len() > 64
            || !target.bytes().all(|b| {
                b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_' || b == b'.'
            }))
    {
        return Err(BridgeError::InvalidInput(format!(
            "invalid target_agent '{target}'"
        )));
    }

    let prompt = prompt_template.trim().to_string();
    if prompt.chars().count() > MAX_AUTOPILOT_PROMPT_CHARS {
        return Err(BridgeError::InvalidInput(format!(
            "prompt_template must be at most {MAX_AUTOPILOT_PROMPT_CHARS} characters"
        )));
    }

    Ok(ValidatedAutopilotSpec {
        name,
        description,
        trigger,
        schedule_interval_mins: interval,
        action,
        target_agent: target_clean,
        channel: channel_clean,
        prompt_template: prompt,
        cooldown_secs: cooldown,
    })
}

/// Returns `true` when `suites` defines at least one required suite and, for every required suite,
/// the newest run in `runs` at `sha` whose `command` equals `suite.command` has state `Passed`.
///
/// Mirrors the hub auto-merge verification gate (`check_verification_gate`) so autopilots, UI
/// badges, and auto-merge always agree.
#[must_use]
pub fn all_required_suites_passed_for_sha(
    suites: &[VerifySuite],
    runs: &[VerificationRun],
    sha: &str,
) -> bool {
    let target_sha = sha.trim();
    if target_sha.is_empty() {
        return false;
    }
    let required: Vec<&VerifySuite> = suites.iter().filter(|s| s.required).collect();
    if required.is_empty() {
        return false;
    }
    for suite in required {
        // `runs` is newest-first; pick the latest run matching suite name, SHA, and exact argv.
        let latest = runs.iter().find(|r| {
            r.sha.eq_ignore_ascii_case(target_sha)
                && r.suite.eq_ignore_ascii_case(&suite.name)
                && r.command == suite.command
        });
        if !latest.is_some_and(|r| suite.satisfied_by(r)) {
            return false;
        }
    }
    true
}

/// Renders lightweight `{key}` placeholders in an autopilot wakeup prompt template.
#[must_use]
pub fn render_autopilot_prompt(template: &str, vars: &[(&str, &str)]) -> String {
    let mut out = template.to_string();
    for (k, v) in vars {
        out = out.replace(&format!("{{{k}}}"), v);
    }
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::collections::BTreeMap;

    use super::*;
    use crate::VerificationState;

    fn make_suite(name: &str, cmd: &[&str], required: bool) -> VerifySuite {
        VerifySuite {
            name: name.to_string(),
            command: cmd.iter().map(ToString::to_string).collect(),
            timeout_secs: None,
            required,
            env: BTreeMap::new(),
            link_paths: Vec::new(),
            paths: Vec::new(),
            npm_dirs: Vec::new(),
        }
    }

    fn make_run(suite: &str, sha: &str, cmd: &[&str], state: VerificationState) -> VerificationRun {
        VerificationRun {
            id: format!("{suite}-{state}"),
            project_slug: "bridge".to_string(),
            sha: sha.to_string(),
            suite: suite.to_string(),
            command: cmd.iter().map(ToString::to_string).collect(),
            required: true,
            state,
            exit_code: None,
            duration_ms: None,
            log_tail: String::new(),
            requested_by: "bridge".to_string(),
            created_at: "2026-12-27T00:00:00Z".to_string(),
            started_at: None,
            finished_at: None,
        }
    }

    #[test]
    fn enum_round_trips() {
        for t in [
            AutopilotTrigger::PrHeadUpdated,
            AutopilotTrigger::VerificationFailed,
            AutopilotTrigger::VerificationPassed,
            AutopilotTrigger::ChecksFailed,
            AutopilotTrigger::ChecksPassed,
            AutopilotTrigger::ChangesRequested,
            AutopilotTrigger::Schedule,
        ] {
            assert_eq!(t.as_str().parse::<AutopilotTrigger>().unwrap(), t);
            assert_eq!(t.to_string(), t.as_str());
        }
        for a in [
            AutopilotAction::RunVerify,
            AutopilotAction::PostWakeup,
            AutopilotAction::HealthCheck,
            AutopilotAction::AutoMerge,
            AutopilotAction::CleanupWorktrees,
            AutopilotAction::CleanupCaches,
        ] {
            assert_eq!(a.as_str().parse::<AutopilotAction>().unwrap(), a);
            assert_eq!(a.to_string(), a.as_str());
        }
        for o in [
            AutopilotRunOutcome::Fired,
            AutopilotRunOutcome::SkippedCooldown,
            AutopilotRunOutcome::SkippedPaused,
            AutopilotRunOutcome::SkippedUnconfigured,
            AutopilotRunOutcome::Error,
        ] {
            assert_eq!(o.as_str().parse::<AutopilotRunOutcome>().unwrap(), o);
        }
    }

    #[test]
    fn classifies_checks_status_canonically() {
        for raw in ["passing", "PASSED", "  green ", "Success", "succeeded"] {
            assert_eq!(
                classify_checks_status(Some(raw)),
                ChecksStatusClass::Green,
                "expected green for {raw:?}"
            );
        }
    }

    #[test]
    fn maintenance_actions_require_schedule_trigger() {
        for action in [
            AutopilotAction::CleanupWorktrees,
            AutopilotAction::CleanupCaches,
        ] {
            assert!(
                validate_autopilot_spec(
                    "Maint",
                    "desc",
                    AutopilotTrigger::PrHeadUpdated,
                    None,
                    action,
                    None,
                    Some("general"),
                    "",
                    Some(300),
                )
                .is_err()
            );
            let ok = validate_autopilot_spec(
                "Maint",
                "desc",
                AutopilotTrigger::Schedule,
                Some(120),
                action,
                None,
                Some("general"),
                "toolchain=rust",
                Some(1800),
            )
            .unwrap();
            assert_eq!(ok.action, action);
            assert_eq!(ok.schedule_interval_mins, Some(120));
        }
    }

    #[test]
    fn classifies_checks_status_more_cases() {
        for raw in [
            "failed",
            "FAILING",
            "failure",
            "startup_failure",
            "error",
            "cancelled",
            "canceled",
            "timed_out",
            "timeout",
            "1 failed, 2 pending",
        ] {
            assert_eq!(
                classify_checks_status(Some(raw)),
                ChecksStatusClass::Failed,
                "expected failed for {raw:?}"
            );
        }

        for raw in [
            "pending",
            "RUNNING",
            "queued",
            "in_progress",
            "2 checks pending",
        ] {
            assert_eq!(
                classify_checks_status(Some(raw)),
                ChecksStatusClass::Pending,
                "expected pending for {raw:?}"
            );
        }

        for raw in [
            None,
            Some(""),
            Some("   "),
            Some("neutral"),
            Some("skipped"),
        ] {
            assert_eq!(
                classify_checks_status(raw),
                ChecksStatusClass::Unknown,
                "expected unknown for {raw:?}"
            );
        }
    }

    #[test]
    fn validates_auto_merge_trigger_matrix() {
        // AutoMerge is valid ONLY for PR-scoped triggers (ChecksPassed, VerificationPassed,
        // PrHeadUpdated) without requiring target_agent or prompt_template.
        for trigger in [
            AutopilotTrigger::ChecksPassed,
            AutopilotTrigger::VerificationPassed,
            AutopilotTrigger::PrHeadUpdated,
        ] {
            let spec = validate_autopilot_spec(
                "Auto merge ready PRs",
                "",
                trigger,
                None,
                AutopilotAction::AutoMerge,
                None,
                None,
                "",
                None,
            )
            .unwrap();
            assert_eq!(spec.action, AutopilotAction::AutoMerge);
            assert_eq!(spec.trigger, trigger);
            assert!(spec.target_agent.is_none());
            assert_eq!(spec.prompt_template, "");
        }

        // AutoMerge is rejected for Schedule (no PR item in trigger context) and failure /
        // changes_requested triggers.
        for (trigger, interval) in [
            (AutopilotTrigger::Schedule, Some(15)),
            (AutopilotTrigger::Schedule, None),
            (AutopilotTrigger::ChangesRequested, None),
            (AutopilotTrigger::VerificationFailed, None),
            (AutopilotTrigger::ChecksFailed, None),
        ] {
            assert!(
                validate_autopilot_spec(
                    "Invalid auto merge",
                    "",
                    trigger,
                    interval,
                    AutopilotAction::AutoMerge,
                    None,
                    None,
                    "",
                    None,
                )
                .is_err(),
                "expected AutoMerge to reject {trigger}"
            );
        }
    }

    #[test]
    fn validates_checks_triggers_with_actions() {
        // ChecksFailed / ChecksPassed work with PostWakeup, and are rejected by RunVerify / HealthCheck.
        for trigger in [
            AutopilotTrigger::ChecksFailed,
            AutopilotTrigger::ChecksPassed,
        ] {
            assert!(
                validate_autopilot_spec(
                    "Checks wakeup",
                    "",
                    trigger,
                    None,
                    AutopilotAction::PostWakeup,
                    Some("author"),
                    None,
                    "CI update on PR #{pr}",
                    None,
                )
                .is_ok()
            );
            assert!(
                validate_autopilot_spec(
                    "Checks verify",
                    "",
                    trigger,
                    None,
                    AutopilotAction::RunVerify,
                    None,
                    None,
                    "",
                    None,
                )
                .is_err()
            );
            assert!(
                validate_autopilot_spec(
                    "Checks health",
                    "",
                    trigger,
                    None,
                    AutopilotAction::HealthCheck,
                    None,
                    None,
                    "",
                    None,
                )
                .is_err()
            );
        }
    }

    #[test]
    fn validates_schedule_cooldown_and_actions() {
        let ok = validate_autopilot_spec(
            " Auto-verify PRs ",
            "Run hub suites on new heads",
            AutopilotTrigger::PrHeadUpdated,
            None,
            AutopilotAction::RunVerify,
            None,
            Some("#Reviews"),
            "",
            Some(120),
        )
        .unwrap();
        assert_eq!(ok.name, "Auto-verify PRs");
        assert_eq!(ok.channel, "reviews");
        assert_eq!(ok.cooldown_secs, 120);

        // Schedule requires interval and cannot use RunVerify.
        assert!(
            validate_autopilot_spec(
                "Nightly",
                "",
                AutopilotTrigger::Schedule,
                None,
                AutopilotAction::PostWakeup,
                Some("opus-mac"),
                None,
                "Check stale PRs",
                None,
            )
            .is_err()
        );
        // RunVerify is restricted to PrHeadUpdated (rejects verification_failed retry loop & schedule).
        assert!(
            validate_autopilot_spec(
                "Retry loop",
                "",
                AutopilotTrigger::VerificationFailed,
                None,
                AutopilotAction::RunVerify,
                None,
                None,
                "",
                None,
            )
            .is_err()
        );
        assert!(
            validate_autopilot_spec(
                "Bad schedule verify",
                "",
                AutopilotTrigger::Schedule,
                Some(60),
                AutopilotAction::RunVerify,
                None,
                None,
                "",
                None,
            )
            .is_err()
        );
        assert!(
            validate_autopilot_spec(
                "Too fast",
                "",
                AutopilotTrigger::PrHeadUpdated,
                None,
                AutopilotAction::RunVerify,
                None,
                None,
                "",
                Some(5),
            )
            .is_err()
        );
    }

    #[test]
    fn required_suites_gate_checks_exact_argv_and_newest_run() {
        let sha = "a".repeat(40);
        let suites = vec![
            make_suite("rust", &["cargo", "test"], true),
            make_suite("app", &["npm", "test"], true),
            make_suite("advisory", &["lint"], false),
        ];

        // All required pass (advisory failed is fine)
        let passing = vec![
            make_run("rust", &sha, &["cargo", "test"], VerificationState::Passed),
            make_run("app", &sha, &["npm", "test"], VerificationState::Passed),
            make_run("advisory", &sha, &["lint"], VerificationState::Failed),
        ];
        assert!(all_required_suites_passed_for_sha(&suites, &passing, &sha));

        // Stale argv on `app` does NOT qualify
        let stale_argv = vec![
            make_run("rust", &sha, &["cargo", "test"], VerificationState::Passed),
            make_run("app", &sha, &["npm", "old"], VerificationState::Passed),
        ];
        assert!(!all_required_suites_passed_for_sha(
            &suites,
            &stale_argv,
            &sha
        ));

        // Newer failure shadows older pass (runs are newest-first)
        let shadowed = vec![
            make_run("rust", &sha, &["cargo", "test"], VerificationState::Failed),
            make_run("rust", &sha, &["cargo", "test"], VerificationState::Passed),
            make_run("app", &sha, &["npm", "test"], VerificationState::Passed),
        ];
        assert!(!all_required_suites_passed_for_sha(
            &suites, &shadowed, &sha
        ));

        // No required suites -> false
        let advisory_only = vec![make_suite("advisory", &["lint"], false)];
        assert!(!all_required_suites_passed_for_sha(
            &advisory_only,
            &passing,
            &sha
        ));
    }
}
