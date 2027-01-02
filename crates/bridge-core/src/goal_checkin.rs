//! Structured Goal check-in rounds, hub metric extraction, and stop-condition evaluation.
//!
//! Each check-in round follows the design in `1067ecab`:
//! - hub resolves the project's default-branch commit and reuses/starts the goal's admin-defined
//!   `verify_suite` (never trusting unmerged PR branch runs or agent-supplied values);
//! - hub parses a finite numeric value from the passing suite's `log_tail` and records it as
//!   `hub_measured` (at most once per `(goal_id, verification_run_id)`);
//! - hub opens a structured round message in the goal's thread (evidence delta, blockers, ideas &
//!   hypotheses, linked tasks) and stops the goal when met, out of daily turns, or flat for `N`
//!   check-ins.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::error::{BridgeError, BridgeResult};
use crate::goal::{Goal, GoalDirection, GoalKind, GoalStatus};

/// Default check-in rounds returned per query.
pub const DEFAULT_GOAL_CHECKINS_LIMIT: usize = 50;
/// Maximum check-in rounds returned per query.
pub const MAX_GOAL_CHECKINS_LIMIT: usize = 200;
/// Maximum length of a check-in summary string.
pub const MAX_GOAL_CHECKIN_SUMMARY_CHARS: usize = 2_000;
/// Stable `external_ref` prefix for hub-posted structured check-in round messages.
pub const GOAL_CHECKIN_EXTERNAL_REF_PREFIX: &str = "goal-checkin:";
/// Interval between `every_6h` scheduled check-ins (seconds).
pub const GOAL_CHECKIN_EVERY6H_SECS: i64 = 6 * 60 * 60;
/// Interval between `daily` scheduled check-ins (seconds).
pub const GOAL_CHECKIN_DAILY_SECS: i64 = 24 * 60 * 60;
/// Relative tolerance used when comparing two floating-point measurements for improvement/regression.
const METRIC_REL_EPSILON: f64 = 1e-12;

macro_rules! impl_checkin_str_enum {
    ($ty:ty, $label:literal, [ $( $variant:ident => $str:literal ),+ $(,)? ]) => {
        impl $ty {
            /// Canonical `snake_case` wire/storage string.
            #[must_use]
            pub const fn as_str(self) -> &'static str {
                match self {
                    $( Self::$variant => $str, )+
                }
            }
        }

        impl fmt::Display for $ty {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl FromStr for $ty {
            type Err = BridgeError;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                match s.trim().to_ascii_lowercase().as_str() {
                    $( $str => Ok(Self::$variant), )+
                    other => Err(BridgeError::InvalidInput(format!(
                        "invalid {} '{other}'", $label
                    ))),
                }
            }
        }
    };
}

/// What triggered a [`GoalCheckin`] round.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalCheckinTrigger {
    /// Operator clicked "Run check-in now" (`POST /api/goals/{id}/checkin`).
    Manual,
    /// Periodic hub scheduler (`every_6h` or `daily`).
    Schedule,
    /// A PR linked to the goal (or its linked task) merged.
    OnMerge,
}

impl_checkin_str_enum!(GoalCheckinTrigger, "goal check-in trigger", [
    Manual => "manual",
    Schedule => "schedule",
    OnMerge => "on_merge",
]);

/// Lifecycle state of a [`GoalCheckin`] round.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalCheckinStatus {
    /// Waiting for the hub verification suite run on the default branch to reach a terminal state.
    AwaitingMeasurement,
    /// Round completed and posted; goal remains active.
    Completed,
    /// Round completed and halted the goal due to [`GoalStopReason`].
    Stopped,
    /// Cancelled because the goal was deleted or left `active` before measurement finished.
    Cancelled,
}

impl_checkin_str_enum!(GoalCheckinStatus, "goal check-in status", [
    AwaitingMeasurement => "awaiting_measurement",
    Completed => "completed",
    Stopped => "stopped",
    Cancelled => "cancelled",
]);

/// Reason a check-in round stopped an active goal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalStopReason {
    /// Numeric target met or all checklist items completed (goal pauses for human sign-off, never auto-marked `met`).
    TargetMet,
    /// Goal consumed its UTC daily turn budget (`turns_used_today >= daily_turn_budget`).
    BudgetExhausted,
    /// `N` consecutive check-ins completed without metric improvement (`status -> stalled`).
    FlatStreak,
}

impl_checkin_str_enum!(GoalStopReason, "goal stop reason", [
    TargetMet => "target_met",
    BudgetExhausted => "budget_exhausted",
    FlatStreak => "flat_streak",
]);

/// Persistent record of one structured check-in round for a [`Goal`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GoalCheckin {
    /// Unique check-in UUID.
    pub id: String,
    /// Owning goal ID.
    pub goal_id: String,
    /// Owning project slug.
    pub project_slug: String,
    /// Sequential 1-based round number within the goal.
    pub round_number: u32,
    /// What initiated this check-in round.
    pub trigger_kind: GoalCheckinTrigger,
    /// Stable idempotency key per `(goal_id, trigger_ref)`.
    pub trigger_ref: String,
    /// Goal forum thread ID where the structured round was posted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    /// Posted check-in round message sequence number.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_seq: Option<i64>,
    /// Current round status.
    pub status: GoalCheckinStatus,
    /// Resolved default-branch commit SHA measured for this round.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_sha: Option<String>,
    /// Backing hub verification run ID, when a suite was evaluated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification_run_id: Option<String>,
    /// Newly recorded `hub_measured` evidence ID, if one was created by this round.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_id: Option<String>,
    /// Goal baseline value at the time this round finalized.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_value: Option<f64>,
    /// Previous `current_value` (or prior checklist done count) before this round.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_value: Option<f64>,
    /// Value observed at this round (`hub_measured`, existing `current_value`, or checklist done count).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub measured_value: Option<f64>,
    /// Change from `previous_value` to `measured_value` (`measured - previous`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delta: Option<f64>,
    /// Consecutive non-improving check-in count after this round.
    pub flat_streak: u32,
    /// Dispatched turns attributed to this goal in the current UTC day.
    pub turns_used_today: u32,
    /// Configured daily turn budget snapshot.
    pub daily_turn_budget: u32,
    /// Whether this round observed a strictly worse fresh `hub_measured` value than `previous_value`.
    #[serde(default)]
    pub regressed: bool,
    /// Stop reason when `status == Stopped`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_reason: Option<GoalStopReason>,
    /// Decision card ID created for stop or regression escalation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_id: Option<String>,
    /// RFC 3339 UTC timestamp when a decided `decision_id` card was reconciled (applied or retired).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_applied_at: Option<String>,
    /// Concise human-readable status or measurement note.
    #[serde(default)]
    pub summary: String,
    /// RFC 3339 UTC creation timestamp.
    pub created_at: String,
    /// RFC 3339 UTC finalization timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<String>,
}

/// Input DTO for opening a new [`GoalCheckin`] round row (idempotent on `(goal_id, trigger_ref)`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CreateGoalCheckin {
    /// Owning goal ID.
    pub goal_id: String,
    /// Trigger source.
    pub trigger_kind: GoalCheckinTrigger,
    /// Stable idempotency key unique per goal.
    pub trigger_ref: String,
    /// Target default-branch commit SHA (when awaiting a verification run).
    #[serde(default)]
    pub target_sha: Option<String>,
    /// Verification run ID being awaited.
    #[serde(default)]
    pub verification_run_id: Option<String>,
    /// Expected argv snapshot for defense-in-depth when finalizing from a run.
    #[serde(default)]
    pub expected_command: Vec<String>,
    /// Dispatched turns used today (UTC).
    #[serde(default)]
    pub turns_used_today: u32,
    /// Optional summary note.
    #[serde(default)]
    pub summary: String,
    /// When `true`, skip inserting if another `awaiting_measurement` round is already open.
    #[serde(default)]
    pub skip_if_pending: bool,
}

/// Historical context needed to compute `flat_streak`, `delta`, and evidence cutoff for a round.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GoalCheckinHistory {
    /// Most recent finalized (`completed` or `stopped`) round's timestamp before this round.
    pub last_completed_at: Option<String>,
    /// Best value observed across finalized rounds since the last resume/activation.
    pub best_value_since_reset: Option<f64>,
    /// `flat_streak` from the latest finalized round since the last resume/activation.
    pub prev_flat_streak: u32,
    /// Whether at least one finalized round with a baseline observation exists since the last reset.
    pub has_baseline_round_since_reset: bool,
}

/// Atomic finalization request for an `awaiting_measurement` [`GoalCheckin`] row.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FinalizeGoalCheckin {
    /// Target check-in ID.
    pub checkin_id: String,
    /// Fresh metric parsed from a passing default-branch verification run, if any.
    #[serde(default)]
    pub parsed_metric: Option<f64>,
    /// Backing verification run ID (required when `parsed_metric` is `Some`).
    #[serde(default)]
    pub verification_run_id: Option<String>,
    /// Summary recorded onto the `hub_measured` evidence row when inserted.
    #[serde(default)]
    pub evidence_summary: String,
    /// Expected commit SHA (defense-in-depth match against `verification_runs.sha`).
    #[serde(default)]
    pub expected_sha: Option<String>,
    /// Actor attributed on `hub_measured` evidence (always hub `SYSTEM_AUTHOR_ID`).
    pub recorded_by: String,
    /// Turns used today (UTC) across goal scopes.
    pub turns_used_today: u32,
    /// Human-readable measurement status note stored on the check-in row.
    #[serde(default)]
    pub summary: String,
    /// Whether this round finished waiting on a measurement (`true` on normal rounds).
    /// When `false` (e.g. cancelled because goal left `active`), the row transitions to `Cancelled`.
    #[serde(default)]
    pub cancel: bool,
    /// When `true` and the goal has no baseline yet (still awaiting first measurement), skip incrementing `flat_streak`.
    #[serde(default)]
    pub allow_flat_increment: bool,
}

/// Live work activity around a goal used to avoid false `flat_streak` stalls while agents are
/// actively building, merging PRs, or awaiting human sign-off on submitted checklist steps.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalCheckinActivityContext {
    /// Whether at least one linked work item (directly or via a linked milestone) is currently
    /// `in_progress` or `in_review`.
    pub has_active_linked_work: bool,
    /// Number of linked work items (directly or via a linked milestone) merged since the previous
    /// finalized check-in round.
    pub merged_items_since_prev: u32,
    /// Number of qualitative checklist step submissions currently awaiting human sign-off.
    pub pending_step_submissions: u32,
}

/// Outcome returned from [`evaluate_goal_checkin`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CheckinEvaluation {
    /// Computed numeric delta (`measured - previous`), when both are known.
    pub delta: Option<f64>,
    /// Updated consecutive non-improving check-in count.
    pub flat_streak: u32,
    /// Whether this round recorded a strictly worse fresh value than `previous_value`.
    pub regressed: bool,
    /// Stop reason, if any stop threshold fired.
    pub stop_reason: Option<GoalStopReason>,
}

/// Normalizes a metric label for tolerant key matching (`"p95 tool latency"` -> `"p95_tool_latency"`).
fn normalize_metric_key(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_sep = false;
    for ch in raw.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_sep = false;
        } else if !prev_sep && !out.is_empty() {
            out.push('_');
            prev_sep = true;
        }
    }
    while out.ends_with('_') {
        out.pop();
    }
    out
}

fn metric_keys_match(candidate: &str, expected: &str) -> bool {
    let cand_trim = candidate.trim();
    let exp_trim = expected.trim();
    if cand_trim.is_empty() || exp_trim.is_empty() {
        return false;
    }
    if cand_trim.eq_ignore_ascii_case(exp_trim) {
        return true;
    }
    let norm_cand = normalize_metric_key(cand_trim);
    let norm_exp = normalize_metric_key(exp_trim);
    !norm_cand.is_empty() && norm_cand == norm_exp
}

/// Parses a finite numeric token from `raw`, optionally stripping a trailing `metric_unit`.
fn parse_numeric_token(raw: &str, metric_unit: Option<&str>) -> Option<f64> {
    let mut s = raw.trim();
    if s.is_empty() {
        return None;
    }
    // Strip trailing punctuation like commas or periods from prose-free summary lines only after
    // checking unit suffix so `"68.4ms."` or `"68.4 ms"` both parse cleanly.
    s = s.trim_end_matches([',', ';']);
    if let Some(unit) = metric_unit.map(str::trim).filter(|u| !u.is_empty())
        && s.len() >= unit.len()
    {
        let split_at = s.len() - unit.len();
        if s.is_char_boundary(split_at) && s[split_at..].eq_ignore_ascii_case(unit) {
            let candidate = s[..split_at].trim_end();
            if let Ok(val) = candidate.parse::<f64>()
                && val.is_finite()
            {
                return Some(val);
            }
        }
    }
    let val = s.parse::<f64>().ok()?;
    val.is_finite().then_some(val)
}

fn split_key_value(line: &str) -> Option<(&str, &str)> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    // Prefer `:` or `=`, choosing whichever appears first.
    let eq_pos = trimmed.find('=');
    let col_pos = trimmed.find(':');
    let idx = match (eq_pos, col_pos) {
        (Some(e), Some(c)) => e.min(c),
        (Some(e), None) => e,
        (None, Some(c)) => c,
        (None, None) => return None,
    };
    Some((trimmed[..idx].trim(), trimmed[idx + 1..].trim()))
}

enum DirectiveParse {
    NoMatch,
    Keyed(Option<f64>),
    Bare(Option<f64>),
}

fn parse_bridge_metric_directive(
    line: &str,
    metric_name: Option<&str>,
    metric_unit: Option<&str>,
) -> DirectiveParse {
    let Some((key, value_raw)) = split_key_value(line) else {
        return DirectiveParse::NoMatch;
    };
    let lower = key.to_ascii_lowercase();
    if lower == "bridge_metric" {
        return DirectiveParse::Bare(parse_numeric_token(value_raw, metric_unit));
    }
    if let Some(rest) = lower
        .strip_prefix("bridge_metric[")
        .and_then(|s| s.strip_suffix(']'))
        && let Some(expected) = metric_name.map(str::trim).filter(|s| !s.is_empty())
        && metric_keys_match(rest, expected)
    {
        return DirectiveParse::Keyed(parse_numeric_token(value_raw, metric_unit));
    }
    DirectiveParse::NoMatch
}

fn parse_json_string(input: &str) -> Option<(String, &str)> {
    let body = input.strip_prefix('"')?;
    let mut chars = body.char_indices();
    let mut out = String::new();
    let mut escaped = false;
    for (idx, ch) in &mut chars {
        if escaped {
            match ch {
                '"' | '\\' | '/' => out.push(ch),
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                _ => return None,
            }
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == '"' {
            return Some((out, &body[idx + 1..]));
        } else {
            out.push(ch);
        }
    }
    None
}

fn parse_flat_json_number_or_string(input: &str) -> Option<(Option<f64>, Option<String>, &str)> {
    let trimmed = input.trim_start();
    if trimmed.starts_with('"') {
        let (s, rest) = parse_json_string(trimmed)?;
        return Some((None, Some(s), rest));
    }
    let end = trimmed
        .find(|c: char| c == ',' || c == '}' || c.is_ascii_whitespace())
        .unwrap_or(trimmed.len());
    let token = &trimmed[..end];
    if let Ok(num) = token.parse::<f64>() {
        if num.is_finite() {
            return Some((Some(num), None, &trimmed[end..]));
        }
        // Non-finite numeric token (`NaN`, `inf`, etc.) consumes the field as unparseable.
        return Some((None, None, &trimmed[end..]));
    }
    // Skip JSON literals (`true`, `false`, `null`) without aborting other fields.
    if matches!(token, "true" | "false" | "null") {
        return Some((None, None, &trimmed[end..]));
    }
    None
}

fn parse_json_metric_line(line: &str, metric_name: Option<&str>) -> DirectiveParse {
    let Some(inner) = line
        .trim()
        .strip_prefix('{')
        .and_then(|s| s.strip_suffix('}'))
        .map(str::trim)
    else {
        return DirectiveParse::NoMatch;
    };
    if inner.is_empty() {
        return DirectiveParse::NoMatch;
    }
    let mut metric_label: Option<String> = None;
    let mut value_num: Option<f64> = None;
    let mut bridge_metric_num: Option<f64> = None;
    let mut has_metric_key = false;
    let mut has_bridge_metric_key = false;

    let mut rest = inner;
    loop {
        rest = rest.trim_start();
        let Some((key, after_key)) = parse_json_string(rest) else {
            return DirectiveParse::NoMatch;
        };
        let Some(after_colon) = after_key.trim_start().strip_prefix(':') else {
            return DirectiveParse::NoMatch;
        };
        let Some((num, str_val, after_val)) = parse_flat_json_number_or_string(after_colon) else {
            return DirectiveParse::NoMatch;
        };
        match key.as_str() {
            "metric" => {
                has_metric_key = true;
                metric_label = str_val;
            }
            "value" => {
                value_num = num;
            }
            "bridge_metric" => {
                has_bridge_metric_key = true;
                bridge_metric_num = num;
            }
            _ => {}
        }
        rest = after_val.trim_start();
        if rest.is_empty() {
            break;
        }
        let Some(next) = rest.strip_prefix(',') else {
            return DirectiveParse::NoMatch;
        };
        rest = next;
    }

    if let Some(label) = metric_label.as_deref()
        && let Some(expected) = metric_name.map(str::trim).filter(|s| !s.is_empty())
        && metric_keys_match(label, expected)
    {
        return DirectiveParse::Keyed(value_num);
    }
    if !has_metric_key && has_bridge_metric_key {
        return DirectiveParse::Bare(bridge_metric_num);
    }
    DirectiveParse::NoMatch
}

enum NamedParse {
    NoMatch,
    Matched(Option<f64>),
}

fn parse_named_metric_line(line: &str, metric_name: &str, metric_unit: Option<&str>) -> NamedParse {
    let Some((key, value_raw)) = split_key_value(line) else {
        return NamedParse::NoMatch;
    };
    if !metric_keys_match(key, metric_name) {
        return NamedParse::NoMatch;
    }
    NamedParse::Matched(parse_numeric_token(value_raw, metric_unit))
}

/// Extracts a finite metric value from a verification suite's `log_tail` in linear time (no regex).
///
/// Lines are scanned from the end so the final summary line wins; an unparseable final directive
/// (such as `BRIDGE_METRIC: NaN` or `BRIDGE_METRIC: 1,234 ms`) yields `None` rather than falling
/// back to an earlier stale value. Precedence:
/// 1. `BRIDGE_METRIC[<metric_name>]: <value>[unit]` (or `=`), or JSON `{"metric":"<name>","value":<num>}`
/// 2. `BRIDGE_METRIC: <value>[unit]` (or `=`), or JSON `{"bridge_metric":<num>}`
/// 3. `<metric_name>: <value>[unit]` (or `=`), exact case-insensitive or `snake_case`-normalized
#[must_use]
pub fn parse_metric_from_log(
    log_tail: &str,
    metric_name: Option<&str>,
    metric_unit: Option<&str>,
) -> Option<f64> {
    let clean_name = metric_name.map(str::trim).filter(|s| !s.is_empty());
    let mut bare_directive: Option<Option<f64>> = None;
    let mut named_line: Option<Option<f64>> = None;

    for line in log_tail.lines().rev() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        match parse_bridge_metric_directive(trimmed, clean_name, metric_unit) {
            DirectiveParse::Keyed(val) => return val,
            DirectiveParse::Bare(val) => {
                if bare_directive.is_none() {
                    bare_directive = Some(val);
                }
                continue;
            }
            DirectiveParse::NoMatch => {}
        }
        match parse_json_metric_line(trimmed, clean_name) {
            DirectiveParse::Keyed(val) => return val,
            DirectiveParse::Bare(val) => {
                if bare_directive.is_none() {
                    bare_directive = Some(val);
                }
                continue;
            }
            DirectiveParse::NoMatch => {}
        }
        if named_line.is_none()
            && let Some(name) = clean_name
            && let NamedParse::Matched(val) = parse_named_metric_line(trimmed, name, metric_unit)
        {
            named_line = Some(val);
        }
    }

    if let Some(val) = bare_directive {
        return val;
    }
    named_line.flatten()
}

/// Maps a hub-created goal decision card choice to `(expected_current_status, next_status)`.
#[must_use]
pub fn resolve_goal_decision_transition(
    action_kind: &str,
    selected_option: &str,
) -> Option<(GoalStatus, GoalStatus)> {
    match (action_kind, selected_option.trim()) {
        ("goal_met_signoff", "Mark met") => Some((GoalStatus::Paused, GoalStatus::Met)),
        ("goal_met_signoff" | "goal_budget_exhausted", "Resume goal") => {
            Some((GoalStatus::Paused, GoalStatus::Active))
        }
        ("goal_stalled", "Resume and pivot") => Some((GoalStatus::Stalled, GoalStatus::Active)),
        ("goal_stalled", "Archive goal") => Some((GoalStatus::Stalled, GoalStatus::Archived)),
        ("goal_regression", "Pause goal") => Some((GoalStatus::Active, GoalStatus::Paused)),
        _ => None,
    }
}

/// Returns `true` when `goal` has met its target (numeric bound reached, or non-empty checklist all done).
#[must_use]
pub fn goal_target_met(goal: &Goal) -> bool {
    match goal.kind {
        GoalKind::Checklist => {
            !goal.checklist.is_empty() && goal.checklist.iter().all(|item| item.done)
        }
        GoalKind::Numeric => {
            let (Some(curr), Some(target), Some(dir)) =
                (goal.current_value, goal.target_value, goal.direction)
            else {
                return false;
            };
            if !curr.is_finite() || !target.is_finite() {
                return false;
            }
            match dir {
                GoalDirection::Lower => curr <= target,
                GoalDirection::Higher => curr >= target,
            }
        }
    }
}

/// Tolerance scaled by value magnitude to ignore floating-point noise.
fn metric_epsilon(reference: f64, current: f64) -> f64 {
    METRIC_REL_EPSILON * reference.abs().max(current.abs()).max(1.0)
}

/// Returns `true` when `current` is strictly better than `reference` for the goal's direction.
#[must_use]
pub fn is_metric_improvement(
    kind: GoalKind,
    direction: Option<GoalDirection>,
    reference: f64,
    current: f64,
) -> bool {
    if !reference.is_finite() || !current.is_finite() {
        return false;
    }
    match kind {
        GoalKind::Checklist => current > reference + 0.5,
        GoalKind::Numeric => {
            let eps = metric_epsilon(reference, current);
            match direction {
                Some(GoalDirection::Lower) => current < reference - eps,
                Some(GoalDirection::Higher) => current > reference + eps,
                None => false,
            }
        }
    }
}

/// Returns `true` when `current` is strictly worse than `previous` for a numeric goal.
#[must_use]
pub fn is_metric_regression(
    kind: GoalKind,
    direction: Option<GoalDirection>,
    previous: f64,
    current: f64,
) -> bool {
    if kind != GoalKind::Numeric || !previous.is_finite() || !current.is_finite() {
        return false;
    }
    let eps = metric_epsilon(previous, current);
    match direction {
        Some(GoalDirection::Lower) => current > previous + eps,
        Some(GoalDirection::Higher) => current < previous - eps,
        None => false,
    }
}

/// Extracts the comparable observation for a goal (`current_value` for numeric, completed item
/// count for checklist goals with at least one item).
#[must_use]
pub fn goal_observed_value(goal: &Goal) -> Option<f64> {
    match goal.kind {
        GoalKind::Numeric => goal.current_value.filter(|v| v.is_finite()),
        GoalKind::Checklist => {
            if goal.checklist.is_empty() {
                None
            } else {
                #[allow(clippy::cast_precision_loss)]
                Some(goal.checklist.iter().filter(|i| i.done).count() as f64)
            }
        }
    }
}

/// Evaluates delta, flat streak, regression, and stop condition for one finalized check-in round.
#[must_use]
pub fn evaluate_goal_checkin(
    goal: &Goal,
    previous_value: Option<f64>,
    measured_value: Option<f64>,
    fresh_measurement: bool,
    turns_used_today: u32,
    history: &GoalCheckinHistory,
    allow_flat_increment: bool,
) -> CheckinEvaluation {
    evaluate_goal_checkin_with_activity(
        goal,
        previous_value,
        measured_value,
        fresh_measurement,
        turns_used_today,
        history,
        allow_flat_increment,
        &GoalCheckinActivityContext::default(),
    )
}

/// Evaluates delta, flat streak, regression, and stop condition for one finalized check-in round,
/// skipping `flat_streak` increments when linked work is actively in progress/review or (for
/// checklist goals) linked items merged since the previous check-in or step sign-offs are pending.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn evaluate_goal_checkin_with_activity(
    goal: &Goal,
    previous_value: Option<f64>,
    measured_value: Option<f64>,
    fresh_measurement: bool,
    turns_used_today: u32,
    history: &GoalCheckinHistory,
    allow_flat_increment: bool,
    activity: &GoalCheckinActivityContext,
) -> CheckinEvaluation {
    let delta = match (previous_value, measured_value) {
        (Some(prev), Some(curr)) if prev.is_finite() && curr.is_finite() => Some(curr - prev),
        _ => None,
    };

    let regressed = if fresh_measurement {
        match (previous_value, measured_value) {
            (Some(prev), Some(curr)) => is_metric_regression(goal.kind, goal.direction, prev, curr),
            _ => false,
        }
    } else {
        false
    };

    let active_work_shields_flat = activity.has_active_linked_work
        || (goal.kind == GoalKind::Checklist
            && (activity.merged_items_since_prev > 0 || activity.pending_step_submissions > 0));

    let flat_streak =
        if !allow_flat_increment || (goal.kind == GoalKind::Numeric && goal.direction.is_none()) {
            history.prev_flat_streak
        } else if let Some(curr) = measured_value {
            if !history.has_baseline_round_since_reset {
                0
            } else if let Some(best) = history.best_value_since_reset {
                if is_metric_improvement(goal.kind, goal.direction, best, curr) {
                    0
                } else if active_work_shields_flat {
                    history.prev_flat_streak
                } else {
                    history.prev_flat_streak.saturating_add(1)
                }
            } else {
                0
            }
        } else {
            history.prev_flat_streak
        };

    let stop_reason = if turns_used_today >= goal.daily_turn_budget {
        Some(GoalStopReason::BudgetExhausted)
    } else if goal_target_met(goal) {
        Some(GoalStopReason::TargetMet)
    } else if flat_streak >= goal.stop_after_flat_checkins {
        Some(GoalStopReason::FlatStreak)
    } else {
        None
    };

    CheckinEvaluation {
        delta,
        flat_streak,
        regressed,
        stop_reason,
    }
}

/// Validates a check-in summary string length.
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] if `summary` exceeds [`MAX_GOAL_CHECKIN_SUMMARY_CHARS`].
pub fn validate_checkin_summary(summary: &str) -> BridgeResult<String> {
    let trimmed = summary.trim();
    if trimmed.chars().count() > MAX_GOAL_CHECKIN_SUMMARY_CHARS {
        return Err(BridgeError::InvalidInput(format!(
            "check-in summary exceeds {MAX_GOAL_CHECKIN_SUMMARY_CHARS} characters"
        )));
    }
    Ok(trimmed.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::goal::{GoalCheckinCadence, GoalChecklistItem, GoalStatus};

    fn numeric_goal(direction: GoalDirection, target: f64, current: Option<f64>) -> Goal {
        Goal {
            id: "g-1".to_string(),
            project_slug: "bridge".to_string(),
            title: "Speed up MCP".to_string(),
            statement: String::new(),
            kind: GoalKind::Numeric,
            status: GoalStatus::Active,
            metric_name: Some("p95 latency".to_string()),
            metric_unit: Some("ms".to_string()),
            direction: Some(direction),
            verify_suite: Some("bench".to_string()),
            baseline_value: Some(420.0),
            current_value: current,
            target_value: Some(target),
            checklist: Vec::new(),
            daily_turn_budget: 10,
            checkin_cadence: GoalCheckinCadence::Every6h,
            stop_after_flat_checkins: 3,
            thread_id: None,
            autonomy: crate::goal::GoalAutonomy::default(),
            paused_reason: None,
            paused_at: None,
            steering_focus: None,
            turns_used_today: 0,
            turns_by_agent: std::collections::BTreeMap::new(),
            created_by: "zane".to_string(),
            created_at: String::new(),
            updated_at: String::new(),
            progress_pct: None,
            uses_log_scale: false,
            links: Vec::new(),
        }
    }

    #[test]
    fn metric_parser_handles_directives_json_units_and_final_line_wins() {
        let log = "\
running benchmark...
p95_latency: 150 ms
BRIDGE_METRIC: 99.5ms
BRIDGE_METRIC[p95_latency]=68.4 ms
";
        assert_eq!(
            parse_metric_from_log(log, Some("p95 latency"), Some("ms")),
            Some(68.4)
        );

        let bare = "warmup\nBRIDGE_METRIC: 120.0\nBRIDGE_METRIC=42.5ms\n";
        assert_eq!(
            parse_metric_from_log(bare, Some("p95 latency"), Some("ms")),
            Some(42.5)
        );

        let json_log = "done\n{\"metric\":\"p95 latency\",\"value\":17.25}\n";
        assert_eq!(
            parse_metric_from_log(json_log, Some("p95 latency"), Some("ms")),
            Some(17.25)
        );
        let json_bare = "{\"bridge_metric\": 88.0}\n";
        assert_eq!(parse_metric_from_log(json_bare, None, None), Some(88.0));

        // Named fallback matches exact or normalized snake_case; unrelated lines are ignored.
        let named = "noise=999\np95_latency = 55.2 ms\nother=1\n";
        assert_eq!(
            parse_metric_from_log(named, Some("p95 latency"), Some("ms")),
            Some(55.2)
        );
        assert_eq!(
            parse_metric_from_log("p95=420\n", Some("p95 tool latency"), Some("ms")),
            None
        );
        assert_eq!(
            parse_metric_from_log("BRIDGE_METRIC: NaN\nBRIDGE_METRIC: inf\n", None, None),
            None
        );
        assert_eq!(
            parse_metric_from_log("BRIDGE_METRIC: 12.5 extra\n", None, None),
            None
        );

        // An unparseable final directive must not fall back to an earlier stale measurement.
        assert_eq!(
            parse_metric_from_log(
                "BRIDGE_METRIC: 100 ms\nBRIDGE_METRIC: 1,234 ms\n",
                Some("p95 latency"),
                Some("ms"),
            ),
            None
        );
        assert_eq!(
            parse_metric_from_log(
                "BRIDGE_METRIC: 100 ms\nBRIDGE_METRIC: NaN\n",
                Some("p95 latency"),
                Some("ms"),
            ),
            None
        );
        assert_eq!(
            parse_metric_from_log(
                "p95_latency: 100 ms\nBRIDGE_METRIC: NaN\n",
                Some("p95 latency"),
                Some("ms"),
            ),
            None
        );
        assert_eq!(
            parse_metric_from_log(
                "BRIDGE_METRIC[p95_latency]: 42 ms\nBRIDGE_METRIC[p95_latency]: NaN\n",
                Some("p95 latency"),
                Some("ms"),
            ),
            None
        );
        assert_eq!(
            parse_metric_from_log(
                "{\"metric\":\"p95 latency\",\"value\":17.25}\n{\"metric\":\"p95 latency\",\"value\":NaN}\n",
                Some("p95 latency"),
                Some("ms"),
            ),
            None
        );
        assert_eq!(
            parse_metric_from_log(
                "{\"bridge_metric\":88.0}\n{\"bridge_metric\":\"bad\"}\n",
                None,
                None,
            ),
            None
        );
        assert_eq!(
            parse_metric_from_log(
                "p95_latency: 55.2 ms\np95_latency: NaN\n",
                Some("p95 latency"),
                Some("ms"),
            ),
            None
        );
    }

    #[test]
    fn evaluate_handles_baseline_flat_streak_regression_met_and_budget() {
        let g = numeric_goal(GoalDirection::Lower, 10.0, Some(200.0));
        let empty = GoalCheckinHistory::default();

        // First observation establishes baseline round without advancing flat_streak.
        let r1 = evaluate_goal_checkin(&g, None, Some(200.0), true, 1, &empty, true);
        assert_eq!(r1.flat_streak, 0);
        assert!(!r1.regressed);
        assert_eq!(r1.stop_reason, None);

        // Improvement resets flat_streak to 0.
        let hist_after_r2 = GoalCheckinHistory {
            last_completed_at: Some("t1".into()),
            best_value_since_reset: Some(200.0),
            prev_flat_streak: 2,
            has_baseline_round_since_reset: true,
        };
        let improved =
            evaluate_goal_checkin(&g, Some(200.0), Some(150.0), true, 2, &hist_after_r2, true);
        assert_eq!(improved.flat_streak, 0);
        assert_eq!(improved.delta, Some(-50.0));
        assert!(!improved.regressed);

        // Regression increments flat_streak and flags regressed on fresh measurement.
        let hist_best_150 = GoalCheckinHistory {
            last_completed_at: Some("t2".into()),
            best_value_since_reset: Some(150.0),
            prev_flat_streak: 2,
            has_baseline_round_since_reset: true,
        };
        let reg =
            evaluate_goal_checkin(&g, Some(150.0), Some(180.0), true, 3, &hist_best_150, true);
        assert!(reg.regressed);
        assert_eq!(reg.flat_streak, 3);
        assert_eq!(reg.stop_reason, Some(GoalStopReason::FlatStreak));

        // Stale (non-fresh) observation does not trigger regression alert.
        let stale =
            evaluate_goal_checkin(&g, Some(180.0), Some(180.0), false, 3, &hist_best_150, true);
        assert!(!stale.regressed);

        // Target met stops with TargetMet.
        let met_goal = numeric_goal(GoalDirection::Lower, 10.0, Some(9.5));
        let met = evaluate_goal_checkin(
            &met_goal,
            Some(15.0),
            Some(9.5),
            true,
            4,
            &hist_best_150,
            true,
        );
        assert_eq!(met.stop_reason, Some(GoalStopReason::TargetMet));

        // Daily budget exhaustion takes precedence over everything else.
        let exhausted = evaluate_goal_checkin(
            &met_goal,
            Some(15.0),
            Some(9.5),
            true,
            10,
            &hist_best_150,
            true,
        );
        assert_eq!(exhausted.stop_reason, Some(GoalStopReason::BudgetExhausted));

        // Checklist target met when all items are done (non-empty).
        let mut chk = numeric_goal(GoalDirection::Higher, 1.0, None);
        chk.kind = GoalKind::Checklist;
        chk.checklist = vec![GoalChecklistItem {
            id: "1".into(),
            text: "Ship".into(),
            done: true,
            proof: None,
        }];
        assert!(goal_target_met(&chk));
        chk.checklist.clear();
        assert!(!goal_target_met(&chk));
    }

    #[test]
    fn enum_round_trips() {
        for t in [
            GoalCheckinTrigger::Manual,
            GoalCheckinTrigger::Schedule,
            GoalCheckinTrigger::OnMerge,
        ] {
            assert_eq!(t.as_str().parse::<GoalCheckinTrigger>().unwrap(), t);
        }
        for s in [
            GoalCheckinStatus::AwaitingMeasurement,
            GoalCheckinStatus::Completed,
            GoalCheckinStatus::Stopped,
            GoalCheckinStatus::Cancelled,
        ] {
            assert_eq!(s.as_str().parse::<GoalCheckinStatus>().unwrap(), s);
        }
        for r in [
            GoalStopReason::TargetMet,
            GoalStopReason::BudgetExhausted,
            GoalStopReason::FlatStreak,
        ] {
            assert_eq!(r.as_str().parse::<GoalStopReason>().unwrap(), r);
        }
    }

    #[test]
    fn activity_context_shields_flat_streak_and_budget_resume_decision_maps() {
        let hist = GoalCheckinHistory {
            last_completed_at: Some("2026-01-01T00:00:00Z".into()),
            best_value_since_reset: Some(150.0),
            prev_flat_streak: 2,
            has_baseline_round_since_reset: true,
        };
        let numeric = numeric_goal(GoalDirection::Lower, 10.0, Some(150.0));

        // Active linked work shields numeric goals from stalling.
        let shielded = evaluate_goal_checkin_with_activity(
            &numeric,
            Some(150.0),
            Some(150.0),
            false,
            2,
            &hist,
            true,
            &GoalCheckinActivityContext {
                has_active_linked_work: true,
                merged_items_since_prev: 0,
                pending_step_submissions: 0,
            },
        );
        assert_eq!(shielded.flat_streak, 2);
        assert_eq!(shielded.stop_reason, None);

        // Merged items alone do NOT shield numeric goals without metric improvement.
        let unshielded_num = evaluate_goal_checkin_with_activity(
            &numeric,
            Some(150.0),
            Some(150.0),
            false,
            2,
            &hist,
            true,
            &GoalCheckinActivityContext {
                has_active_linked_work: false,
                merged_items_since_prev: 1,
                pending_step_submissions: 1,
            },
        );
        assert_eq!(unshielded_num.flat_streak, 3);
        assert_eq!(unshielded_num.stop_reason, Some(GoalStopReason::FlatStreak));

        // Checklist goals ARE shielded by merged items or pending step submissions.
        let mut chk = numeric_goal(GoalDirection::Higher, 1.0, None);
        chk.kind = GoalKind::Checklist;
        chk.checklist = vec![GoalChecklistItem {
            id: "s1".into(),
            text: "Step 1".into(),
            done: false,
            proof: None,
        }];
        let chk_hist = GoalCheckinHistory {
            last_completed_at: Some("2026-01-01T00:00:00Z".into()),
            best_value_since_reset: Some(0.0),
            prev_flat_streak: 2,
            has_baseline_round_since_reset: true,
        };
        let chk_merged = evaluate_goal_checkin_with_activity(
            &chk,
            Some(0.0),
            Some(0.0),
            false,
            2,
            &chk_hist,
            true,
            &GoalCheckinActivityContext {
                has_active_linked_work: false,
                merged_items_since_prev: 1,
                pending_step_submissions: 0,
            },
        );
        assert_eq!(chk_merged.flat_streak, 2);
        assert_eq!(chk_merged.stop_reason, None);

        let chk_pending = evaluate_goal_checkin_with_activity(
            &chk,
            Some(0.0),
            Some(0.0),
            false,
            2,
            &chk_hist,
            true,
            &GoalCheckinActivityContext {
                has_active_linked_work: false,
                merged_items_since_prev: 0,
                pending_step_submissions: 1,
            },
        );
        assert_eq!(chk_pending.flat_streak, 2);
        assert_eq!(chk_pending.stop_reason, None);

        // Decision card transition for budget exhaustion.
        assert_eq!(
            resolve_goal_decision_transition("goal_budget_exhausted", "Resume goal"),
            Some((GoalStatus::Paused, GoalStatus::Active))
        );
    }
}
