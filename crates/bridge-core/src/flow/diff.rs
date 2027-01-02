//! Run-to-Run Diff engine and Pinned Test Fixtures DTOs for Bridge Flows.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::types::{
    FlowErrorInfo, FlowRun, FlowRunState, FlowRunWithEvents, FlowStepEvent, StepState,
};
use crate::BridgeError;

const fn default_fixture_expected_status() -> FlowRunState {
    FlowRunState::Succeeded
}

/// Pinned real-event regression test fixture stored in `flow_fixtures`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlowTestFixture {
    /// Unique fixture ID (`ffix-<uuid>`).
    pub id: String,
    /// Owning project slug.
    pub project_slug: String,
    /// Target Flow ID this fixture tests.
    pub flow_id: String,
    /// Human-readable fixture name (e.g. `"PR #412 Rust lint failure"`).
    pub name: String,
    /// Optional fixture notes or regression context.
    #[serde(default)]
    pub description: String,
    /// Originating real [`super::FlowRun`] ID if pinned from execution history.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_run_id: Option<String>,
    /// Trigger block ID matching the Flow's trigger (e.g. `"github.pr_event"`).
    pub trigger_id: String,
    /// Secret-redacted typed trigger payload replayed during fixture tests.
    #[serde(default)]
    pub trigger_payload: Value,
    /// Expected run outcome (`succeeded` matches `simulated` cleanly during dry-run suites).
    #[serde(default = "default_fixture_expected_status")]
    pub expected_status: FlowRunState,
    /// Actor who pinned the fixture.
    #[serde(default)]
    pub created_by: String,
    /// RFC 3339 UTC creation timestamp.
    pub created_at: String,
}

/// Input payload for creating a [`FlowTestFixture`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CreateFlowFixtureInput {
    /// Optional explicit fixture ID (defaults to `ffix-<uuid>`).
    #[serde(default)]
    pub id: Option<String>,
    /// Owning project slug.
    pub project_slug: String,
    /// Owning Flow ID.
    pub flow_id: String,
    /// Human-readable fixture name.
    pub name: String,
    /// Optional description.
    #[serde(default)]
    pub description: String,
    /// Source run ID when pinned from a real run.
    #[serde(default)]
    pub source_run_id: Option<String>,
    /// Trigger block ID.
    pub trigger_id: String,
    /// Trigger payload (secret-redacted before storage).
    #[serde(default)]
    pub trigger_payload: Value,
    /// Expected run outcome (defaults to `succeeded`).
    #[serde(default = "default_fixture_expected_status")]
    pub expected_status: FlowRunState,
    /// Creator actor ID.
    #[serde(default)]
    pub created_by: String,
}

/// Result of executing one [`FlowTestFixture`] in a batch fixture test suite.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlowFixtureCaseResult {
    /// Executed fixture ID.
    pub fixture_id: String,
    /// Executed fixture display name.
    pub fixture_name: String,
    /// Dry-run [`super::FlowRun`] ID produced by testing this fixture.
    pub run_id: String,
    /// `true` when `actual_status` matched `expected_status`.
    pub passed: bool,
    /// Expected run state declared on the fixture.
    pub expected_status: FlowRunState,
    /// Actual terminal state produced by the test run.
    pub actual_status: FlowRunState,
    /// Elapsed wall-clock duration in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// Failing step ID when the fixture run failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed_step_id: Option<String>,
    /// Concise failure explanation when the fixture run failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
}

/// Aggregated batch regression suite result returned by `POST /api/flows/{id}/test-fixtures`
/// and `POST /api/flows/drafts/{draft_id}/test-fixtures`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlowFixtureSuiteResult {
    /// Target Flow ID.
    pub flow_id: String,
    /// Active Draft ID when executed against a Flow Draft.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft_id: Option<String>,
    /// Total fixtures evaluated.
    pub total: usize,
    /// Count of fixtures that passed.
    pub passed: usize,
    /// Count of fixtures that failed.
    pub failed: usize,
    /// `true` when `failed == 0`.
    pub all_passed: bool,
    /// Cumulative wall-clock duration in milliseconds across all cases.
    pub total_duration_ms: u64,
    /// Ordered per-fixture test outcomes.
    #[serde(default, alias = "results")]
    pub cases: Vec<FlowFixtureCaseResult>,
}

/// Returns `true` when `actual` satisfies `expected` for a fixture test run.
///
/// In dry-run mode, `FlowRunState::Simulated` and `FlowRunState::Succeeded` are treated as
/// equivalent passing states so a fixture pinned from a live `succeeded` run passes cleanly when
/// replayed in Dry Run.
#[must_use]
pub const fn fixture_outcome_matches(
    expected: FlowRunState,
    actual: FlowRunState,
    is_dry_run: bool,
) -> bool {
    if matches!(
        (expected, actual),
        (FlowRunState::Queued, FlowRunState::Queued)
            | (FlowRunState::Running, FlowRunState::Running)
            | (FlowRunState::WaitingApproval, FlowRunState::WaitingApproval)
            | (FlowRunState::WaitingEvent, FlowRunState::WaitingEvent)
            | (FlowRunState::Succeeded, FlowRunState::Succeeded)
            | (FlowRunState::Failed, FlowRunState::Failed)
            | (FlowRunState::Cancelled, FlowRunState::Cancelled)
            | (FlowRunState::Simulated, FlowRunState::Simulated)
    ) {
        return true;
    }
    if is_dry_run {
        return matches!(
            (expected, actual),
            (FlowRunState::Succeeded, FlowRunState::Simulated)
                | (FlowRunState::Simulated, FlowRunState::Succeeded)
        );
    }
    false
}

/// Classification of how a single step changed between a `base` run and a `target` run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepDiffStatus {
    /// Identical state and output across both runs.
    #[default]
    Unchanged,
    /// Identical terminal state, but structured step output changed.
    OutputChanged,
    /// Step reached a different lifecycle state (e.g. `failed` -> `succeeded`).
    StatusChanged,
    /// Control-flow branch diverged (taken vs. skipped, or different branch/case selected).
    BranchDiverged,
    /// Step executed only in the `target` run.
    Added,
    /// Step executed only in the `base` run.
    Removed,
}

impl StepDiffStatus {
    /// Canonical lowercase identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unchanged => "unchanged",
            Self::OutputChanged => "output_changed",
            Self::StatusChanged => "status_changed",
            Self::BranchDiverged => "branch_diverged",
            Self::Added => "added",
            Self::Removed => "removed",
        }
    }
}

impl fmt::Display for StepDiffStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for StepDiffStatus {
    type Err = BridgeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "unchanged" => Ok(Self::Unchanged),
            "output_changed" => Ok(Self::OutputChanged),
            "status_changed" => Ok(Self::StatusChanged),
            "branch_diverged" => Ok(Self::BranchDiverged),
            "added" => Ok(Self::Added),
            "removed" => Ok(Self::Removed),
            other => Err(BridgeError::InvalidInput(format!(
                "invalid step diff status '{other}'"
            ))),
        }
    }
}

/// Step-level side-by-side diff entry inside a [`FlowRunDiff`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlowStepDiff {
    /// Step node ID.
    pub step_id: String,
    /// Action block ID.
    pub block_id: String,
    /// High-level change classification.
    pub status: StepDiffStatus,
    /// Step state in `base` run (`None` when `Added`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_state: Option<StepState>,
    /// Step state in `target` run (`None` when `Removed`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_state: Option<StepState>,
    /// Step duration in `base` run (ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_duration_ms: Option<u64>,
    /// Step duration in `target` run (ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_duration_ms: Option<u64>,
    /// Signed duration delta (`target - base`, in ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_delta_ms: Option<i64>,
    /// Tokens consumed in `base` run.
    #[serde(default)]
    pub base_tokens: u64,
    /// Tokens consumed in `target` run.
    #[serde(default)]
    pub target_tokens: u64,
    /// Signed token delta (`target - base`).
    #[serde(default)]
    pub tokens_delta: i64,
    /// USD cost incurred in `base` run.
    #[serde(default)]
    pub base_cost_usd: f64,
    /// USD cost incurred in `target` run.
    #[serde(default)]
    pub target_cost_usd: f64,
    /// Signed USD cost delta (`target - base`).
    #[serde(default)]
    pub cost_delta_usd: f64,
    /// Resolved inputs in `base` run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_inputs: Option<Value>,
    /// Resolved inputs in `target` run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_inputs: Option<Value>,
    /// Output in `base` run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_output: Option<Value>,
    /// Output in `target` run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_output: Option<Value>,
    /// Error in `base` run, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_error: Option<FlowErrorInfo>,
    /// Error in `target` run, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_error: Option<FlowErrorInfo>,
    /// Output field paths whose values changed between `base` and `target`.
    #[serde(
        default,
        alias = "changed_output_keys",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub changed_paths: Vec<String>,
    /// Concise human-readable summary of what changed on this step.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

/// Complete side-by-side comparison between two executions (`base` vs. `target`) of a Flow.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlowRunDiff {
    /// Full baseline [`FlowRun`] record.
    pub base_run: FlowRun,
    /// Full target [`FlowRun`] record.
    pub target_run: FlowRun,
    /// Baseline run ID.
    pub base_run_id: String,
    /// Target / candidate run ID.
    pub target_run_id: String,
    /// Flow ID (from `target`, falling back to `base`).
    pub flow_id: String,
    /// Lifecycle status of `base` run.
    pub base_status: FlowRunState,
    /// Lifecycle status of `target` run.
    pub target_status: FlowRunState,
    /// `true` when `base_status != target_status`.
    pub status_changed: bool,
    /// Total duration of `base` run (ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_duration_ms: Option<u64>,
    /// Total duration of `target` run (ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_duration_ms: Option<u64>,
    /// Signed total duration delta (`target - base`, in ms; `0` when duration is unavailable).
    pub duration_delta_ms: i64,
    /// Total tokens consumed in `base` run.
    pub base_tokens: u64,
    /// Total tokens consumed in `target` run.
    pub target_tokens: u64,
    /// Signed total token delta (`target - base`).
    pub tokens_delta: i64,
    /// Total USD cost of `base` run.
    pub base_cost_usd: f64,
    /// Total USD cost of `target` run.
    pub target_cost_usd: f64,
    /// Signed total USD cost delta (`target - base`).
    pub cost_delta_usd: f64,
    /// First step ID where execution topology or control-flow branching diverged, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diverged_at_step_id: Option<String>,
    /// Count of steps classified as [`StepDiffStatus::Unchanged`].
    pub unchanged_count: usize,
    /// Count of steps with any difference (`status != Unchanged`).
    pub changed_count: usize,
    /// Ordered step-by-step comparison records.
    #[serde(default)]
    pub steps: Vec<FlowStepDiff>,
}

/// Computes a deterministic step-by-step [`FlowRunDiff`] comparing `base` against `target`.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn diff_flow_runs(base: &FlowRunWithEvents, target: &FlowRunWithEvents) -> FlowRunDiff {
    let (base_order, base_map) = collapse_final_step_events(&base.events);
    let (target_order, target_map) = collapse_final_step_events(&target.events);
    let ordered_ids = merge_step_order(&base_order, &target_order);

    let mut steps = Vec::with_capacity(ordered_ids.len());
    let mut diverged_at_step_id: Option<String> = None;
    let mut unchanged_count = 0usize;
    let mut changed_count = 0usize;

    for step_id in ordered_ids {
        let base_ev = base_map.get(&step_id).copied();
        let target_ev = target_map.get(&step_id).copied();

        let (status, changed_paths) = match (base_ev, target_ev) {
            (None, Some(_)) => (StepDiffStatus::Added, Vec::new()),
            (Some(_), None) => (StepDiffStatus::Removed, Vec::new()),
            (Some(b), Some(t)) => classify_paired_step(b, t),
            (None, None) => continue,
        };

        if diverged_at_step_id.is_none()
            && matches!(
                status,
                StepDiffStatus::BranchDiverged | StepDiffStatus::Added | StepDiffStatus::Removed
            )
        {
            diverged_at_step_id = Some(step_id.clone());
        }

        if status == StepDiffStatus::Unchanged {
            unchanged_count += 1;
        } else {
            changed_count += 1;
        }

        let block_id = target_ev.or(base_ev).map_or_default(|e| e.block_id.clone());
        let base_duration_ms = base_ev.and_then(|e| e.duration_ms);
        let target_duration_ms = target_ev.and_then(|e| e.duration_ms);
        let duration_delta_ms = match (base_duration_ms, target_duration_ms) {
            (Some(b), Some(t)) => Some(saturating_delta_u64(b, t)),
            _ => None,
        };
        let base_tokens = base_ev.map_or(0, |e| e.tokens_used);
        let target_tokens = target_ev.map_or(0, |e| e.tokens_used);
        let base_cost_usd = base_ev.map_or(0.0, |e| e.cost_usd);
        let target_cost_usd = target_ev.map_or(0.0, |e| e.cost_usd);
        let base_state = base_ev.map(|e| e.state);
        let target_state = target_ev.map(|e| e.state);
        let summary = build_step_diff_summary(status, base_state, target_state, &changed_paths);

        steps.push(FlowStepDiff {
            step_id,
            block_id,
            status,
            base_state,
            target_state,
            base_duration_ms,
            target_duration_ms,
            duration_delta_ms,
            base_tokens,
            target_tokens,
            tokens_delta: saturating_delta_u64(base_tokens, target_tokens),
            base_cost_usd,
            target_cost_usd,
            cost_delta_usd: target_cost_usd - base_cost_usd,
            base_inputs: base_ev.and_then(|e| e.resolved_inputs.clone()),
            target_inputs: target_ev.and_then(|e| e.resolved_inputs.clone()),
            base_output: base_ev.and_then(|e| e.output.clone()),
            target_output: target_ev.and_then(|e| e.output.clone()),
            base_error: base_ev.and_then(|e| e.error.clone()),
            target_error: target_ev.and_then(|e| e.error.clone()),
            changed_paths,
            summary,
        });
    }

    let duration_delta_ms = saturating_delta_u64(
        base.run.duration_ms.unwrap_or(0),
        target.run.duration_ms.unwrap_or(0),
    );

    FlowRunDiff {
        base_run: base.run.clone(),
        target_run: target.run.clone(),
        base_run_id: base.run.id.clone(),
        target_run_id: target.run.id.clone(),
        flow_id: if target.run.flow_id.is_empty() {
            base.run.flow_id.clone()
        } else {
            target.run.flow_id.clone()
        },
        base_status: base.run.status,
        target_status: target.run.status,
        status_changed: base.run.status != target.run.status,
        base_duration_ms: base.run.duration_ms,
        target_duration_ms: target.run.duration_ms,
        duration_delta_ms,
        base_tokens: base.run.total_tokens,
        target_tokens: target.run.total_tokens,
        tokens_delta: saturating_delta_u64(base.run.total_tokens, target.run.total_tokens),
        base_cost_usd: base.run.cost_usd,
        target_cost_usd: target.run.cost_usd,
        cost_delta_usd: target.run.cost_usd - base.run.cost_usd,
        diverged_at_step_id,
        unchanged_count,
        changed_count,
        steps,
    }
}

fn build_step_diff_summary(
    status: StepDiffStatus,
    base_state: Option<StepState>,
    target_state: Option<StepState>,
    changed_paths: &[String],
) -> Option<String> {
    match status {
        StepDiffStatus::Unchanged => None,
        StepDiffStatus::Added => Some("Executed only in target run".to_string()),
        StepDiffStatus::Removed => Some("Executed only in base run".to_string()),
        StepDiffStatus::BranchDiverged => match (base_state, target_state) {
            (Some(b), Some(t)) if b != t => Some(format!("Branch diverged ({b} → {t})")),
            _ => Some("Branch decision diverged".to_string()),
        },
        StepDiffStatus::StatusChanged => match (base_state, target_state) {
            (Some(b), Some(t)) => Some(format!("Status changed ({b} → {t})")),
            _ => Some("Step status changed".to_string()),
        },
        StepDiffStatus::OutputChanged => {
            if changed_paths.is_empty() {
                Some("Step output changed".to_string())
            } else {
                Some(format!("Output changed: {}", changed_paths.join(", ")))
            }
        }
    }
}

fn collapse_final_step_events(
    events: &[FlowStepEvent],
) -> (Vec<String>, BTreeMap<String, &FlowStepEvent>) {
    let mut order = Vec::new();
    let mut map: BTreeMap<String, &FlowStepEvent> = BTreeMap::new();
    for ev in events {
        if !map.contains_key(&ev.step_id) {
            order.push(ev.step_id.clone());
        }
        map.insert(ev.step_id.clone(), ev);
    }
    (order, map)
}

fn merge_step_order(base_order: &[String], target_order: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(base_order.len().max(target_order.len()));
    let mut seen = BTreeSet::new();
    for id in base_order {
        if seen.insert(id.clone()) {
            out.push(id.clone());
        }
    }
    for (idx, id) in target_order.iter().enumerate() {
        if seen.insert(id.clone()) {
            // Insert right after the nearest preceding step that already exists in `out`.
            let insert_pos = target_order[..idx]
                .iter()
                .rev()
                .find_map(|prev| {
                    out.iter()
                        .position(|existing| existing == prev)
                        .map(|p| p + 1)
                })
                .unwrap_or(out.len());
            out.insert(insert_pos, id.clone());
        }
    }
    out
}

fn classify_paired_step(
    base: &FlowStepEvent,
    target: &FlowStepEvent,
) -> (StepDiffStatus, Vec<String>) {
    let changed_keys = diff_top_level_output_keys(base.output.as_ref(), target.output.as_ref());

    if (base.state == StepState::Skipped) != (target.state == StepState::Skipped) {
        return (StepDiffStatus::BranchDiverged, changed_keys);
    }

    if is_branching_block(&base.block_id) || is_branching_block(&target.block_id) {
        let base_branch = extract_branch_decision(base.output.as_ref());
        let target_branch = extract_branch_decision(target.output.as_ref());
        if base_branch != target_branch {
            return (StepDiffStatus::BranchDiverged, changed_keys);
        }
    }

    if base.state != target.state {
        return (StepDiffStatus::StatusChanged, changed_keys);
    }

    if base.output != target.output {
        return (StepDiffStatus::OutputChanged, changed_keys);
    }

    (StepDiffStatus::Unchanged, Vec::new())
}

fn is_branching_block(block_id: &str) -> bool {
    matches!(block_id, "logic.if_else" | "logic.switch")
}

fn extract_branch_decision(output: Option<&Value>) -> Option<&Value> {
    let obj = output?.as_object()?;
    obj.get("branch")
        .or_else(|| obj.get("matched_case"))
        .or_else(|| obj.get("result"))
        .or_else(|| obj.get("taken"))
}

fn diff_top_level_output_keys(base: Option<&Value>, target: Option<&Value>) -> Vec<String> {
    match (base, target) {
        (Some(Value::Object(bm)), Some(Value::Object(tm))) => {
            let mut keys = BTreeSet::new();
            for k in bm.keys() {
                keys.insert(k.as_str());
            }
            for k in tm.keys() {
                keys.insert(k.as_str());
            }
            keys.into_iter()
                .filter(|k| bm.get(*k) != tm.get(*k))
                .map(ToOwned::to_owned)
                .collect()
        }
        (b, t) if b != t => vec!["$".to_string()],
        _ => Vec::new(),
    }
}

fn saturating_delta_u64(base: u64, target: u64) -> i64 {
    if target >= base {
        i64::try_from(target - base).unwrap_or(i64::MAX)
    } else {
        let diff = base - target;
        i64::try_from(diff).map_or(i64::MIN, |v| -v)
    }
}
