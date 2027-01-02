//! One-tap Crystallization: inspect historical agentic/hybrid block executions, compare
//! deterministic handler outputs against golden samples, and synthesize/restore deterministic
//! `bridge-flow-action/v1` YAML+Markdown definitions with zero schema changes.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::parser::{parse_block_markdown, render_block_markdown};
use super::types::{BlockRuntime, CrystallizedProvenance, FlowBlockDefinition};
use crate::{BridgeError, BridgeResult};

/// Default minimum number of historical succeeded execution samples recommended before
/// auto-flagging an agentic/hybrid block as ready for crystallization.
pub const DEFAULT_CRYSTALLIZE_MIN_SAMPLES: usize = 3;

/// Hidden HTML comment prefix preserving the pre-crystallization agentic YAML+Markdown block
/// inside the Markdown body so rollback (`uncrystallize`) works cleanly across Hub restarts.
pub const CRYSTALLIZED_BACKUP_MARKER_PREFIX: &str = "<!-- bridge-crystallized-previous:";

/// Hidden HTML comment suffix closing a pre-crystallization backup payload.
pub const CRYSTALLIZED_BACKUP_MARKER_SUFFIX: &str = " -->";

/// One historical succeeded step execution recorded for a Flow block, used as a golden test case
/// during Crystallization.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BlockExecutionSample {
    /// Originating [`super::FlowRun`] ID.
    pub run_id: String,
    /// Step node ID inside the Flow that executed this block.
    pub step_id: String,
    /// Secret-redacted resolved inputs passed to the block.
    #[serde(default)]
    pub resolved_inputs: Value,
    /// Secret-redacted validated output returned by the block.
    #[serde(default)]
    pub output: Value,
    /// Observed execution duration in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// LLM tokens consumed during this sample execution.
    #[serde(default)]
    pub tokens_used: u64,
    /// Estimated USD cost incurred during this sample execution.
    #[serde(default)]
    pub cost_usd: f64,
    /// RFC 3339 UTC timestamp when the sample was recorded.
    pub created_at: String,
}

/// Readiness & savings telemetry for crystallizing an agentic or hybrid block into a deterministic
/// handler.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CrystallizeReadiness {
    /// `true` when the block is non-deterministic, not already crystallized, and has reached
    /// `min_samples` historical executions.
    pub eligible: bool,
    /// Number of historical succeeded samples available for verification.
    pub sample_count: usize,
    /// Recommended minimum sample count for automatic eligibility.
    pub min_samples: usize,
    /// Mean observed duration in milliseconds across available samples.
    pub avg_duration_ms: u64,
    /// Mean observed USD cost across available samples.
    pub avg_cost_usd: f64,
    /// `true` when this block has already been crystallized (`crystallized_from.is_some()`).
    pub already_crystallized: bool,
    /// Compact provenance label when already crystallized (`"<id>@<version>"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crystallized_from: Option<String>,
    /// Full structured provenance metadata when already crystallized.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crystallized_provenance: Option<CrystallizedProvenance>,
}

impl CrystallizeReadiness {
    /// Computes readiness & average latency/cost metrics for `block` from historical `samples`.
    #[must_use]
    #[allow(clippy::cast_precision_loss)]
    pub fn compute(
        block: &FlowBlockDefinition,
        samples: &[BlockExecutionSample],
        min_samples: usize,
    ) -> Self {
        let sample_count = samples.len();
        let (avg_duration_ms, avg_cost_usd) = if sample_count == 0 {
            (0, 0.0)
        } else {
            let total_ms: u128 = samples
                .iter()
                .map(|s| u128::from(s.duration_ms.unwrap_or(0)))
                .sum();
            let avg_ms = u64::try_from(total_ms / sample_count as u128).unwrap_or(u64::MAX);
            let total_cost: f64 = samples.iter().map(|s| s.cost_usd).sum();
            (avg_ms, total_cost / sample_count as f64)
        };
        let already_crystallized = block.crystallized_from.is_some();
        let eligible = !already_crystallized
            && !block.sealed
            && block.runtime != BlockRuntime::Deterministic
            && sample_count >= min_samples;
        let crystallized_from = block
            .crystallized_from
            .as_ref()
            .map(|p| format!("{}@{}", p.id, p.version));
        Self {
            eligible,
            sample_count,
            min_samples,
            avg_duration_ms,
            avg_cost_usd,
            already_crystallized,
            crystallized_from,
            crystallized_provenance: block.crystallized_from.clone(),
        }
    }
}

/// Verification result for one historical [`BlockExecutionSample`] replayed through a candidate
/// deterministic handler.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CrystallizeVerifyCase {
    /// Source [`super::FlowRun`] ID of the golden sample.
    pub run_id: String,
    /// `true` when the candidate deterministic output matched `expected_output`.
    pub matched: bool,
    /// Historical golden output recorded by the original block.
    #[serde(default)]
    pub expected_output: Value,
    /// Output produced by the candidate deterministic handler.
    #[serde(default)]
    pub actual_output: Value,
    /// Human-readable field-level diff summary when `matched == false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff_summary: Option<String>,
}

/// Outcome returned by `POST /api/flows/blocks/{id}/crystallize` and `bridge_flow_block_crystallize`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CrystallizeResult {
    /// Candidate or newly promoted deterministic [`FlowBlockDefinition`].
    pub block: FlowBlockDefinition,
    /// Per-sample verification results.
    #[serde(default)]
    pub verified_cases: Vec<CrystallizeVerifyCase>,
    /// Fraction of verified cases that matched (`0.0..=1.0`).
    pub match_rate: f64,
    /// `true` when the crystallized block was persisted/promoted into `flow_blocks`.
    pub promoted: bool,
    /// Prior YAML+Markdown definition preserved for instant rollback (`uncrystallize`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_markdown: Option<String>,
}

/// Computes the verification match rate (`0.0..=1.0`) across `cases`.
#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn compute_crystallize_match_rate(cases: &[CrystallizeVerifyCase]) -> f64 {
    if cases.is_empty() {
        return 0.0;
    }
    let matched = cases.iter().filter(|c| c.matched).count();
    matched as f64 / cases.len() as f64
}

/// Compares a golden `expected` JSON output against a candidate `actual` JSON output with
/// numeric equivalence (`1 == 1.0`) and returns `(matched, diff_summary)`.
#[must_use]
pub fn compare_sample_output(expected: &Value, actual: &Value) -> (bool, Option<String>) {
    let mut diffs = Vec::new();
    collect_value_diffs("$", expected, actual, &mut diffs);
    if diffs.is_empty() {
        (true, None)
    } else {
        const MAX_SHOWN: usize = 8;
        let summary = if diffs.len() > MAX_SHOWN {
            let shown = diffs[..MAX_SHOWN].join("; ");
            format!("{shown}; (+{} more)", diffs.len() - MAX_SHOWN)
        } else {
            diffs.join("; ")
        };
        (false, Some(summary))
    }
}

fn collect_value_diffs(path: &str, expected: &Value, actual: &Value, diffs: &mut Vec<String>) {
    match (expected, actual) {
        (Value::Null, Value::Null) => {}
        (Value::Bool(a), Value::Bool(b)) if a == b => {}
        (Value::String(a), Value::String(b)) if a == b => {}
        (Value::Number(a), Value::Number(b)) => {
            if let (Some(fa), Some(fb)) = (a.as_f64(), b.as_f64())
                && (fa - fb).abs() <= 1e-9
            {
                return;
            }
            if a != b {
                diffs.push(format!("{path}: expected {a}, got {b}"));
            }
        }
        (Value::Array(ea), Value::Array(aa)) => {
            if ea.len() != aa.len() {
                diffs.push(format!(
                    "{path}: expected array of len {}, got len {}",
                    ea.len(),
                    aa.len()
                ));
            }
            for (idx, (ev, av)) in ea.iter().zip(aa.iter()).enumerate() {
                collect_value_diffs(&format!("{path}[{idx}]"), ev, av, diffs);
            }
        }
        (Value::Object(em), Value::Object(am)) => {
            let mut keys = BTreeSet::new();
            for k in em.keys() {
                keys.insert(k.as_str());
            }
            for k in am.keys() {
                keys.insert(k.as_str());
            }
            for key in keys {
                let child_path = format!("{path}.{key}");
                match (em.get(key), am.get(key)) {
                    (Some(ev), Some(av)) => collect_value_diffs(&child_path, ev, av, diffs),
                    (Some(ev), None) => {
                        diffs.push(format!(
                            "{child_path}: missing key (expected {})",
                            compact_value_preview(ev)
                        ));
                    }
                    (None, Some(av)) => {
                        diffs.push(format!(
                            "{child_path}: unexpected key (got {})",
                            compact_value_preview(av)
                        ));
                    }
                    (None, None) => {}
                }
            }
        }
        _ => {
            diffs.push(format!(
                "{path}: expected {}, got {}",
                compact_value_preview(expected),
                compact_value_preview(actual)
            ));
        }
    }
}

fn compact_value_preview(val: &Value) -> String {
    const MAX_CHARS: usize = 64;
    let raw = serde_json::to_string(val).unwrap_or_else(|_| val.to_string());
    let char_count = raw.chars().count();
    if char_count <= MAX_CHARS {
        raw
    } else {
        let prefix: String = raw.chars().take(MAX_CHARS - 1).collect();
        format!("{prefix}…")
    }
}

/// Synthesizes a deterministic `bridge-flow-action/v1` YAML+Markdown definition from an existing
/// agentic or hybrid [`FlowBlockDefinition`], bumping its version, recording
/// [`CrystallizedProvenance`], and embedding a hidden rollback backup of the original definition.
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] if `handler` is blank/invalid, if `original` is sealed,
/// or if rendering fails.
pub fn synthesize_crystallized_block_markdown(
    original: &FlowBlockDefinition,
    handler: &str,
    sample_count: usize,
) -> BridgeResult<String> {
    synthesize_crystallized_block_markdown_with_runs(original, handler, sample_count, &[])
}

/// Variant of [`synthesize_crystallized_block_markdown`] that also records explicit `golden_run_ids`
/// in [`CrystallizedProvenance`].
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] if `handler` is blank/invalid, if `original` is sealed,
/// or if rendering fails.
pub fn synthesize_crystallized_block_markdown_with_runs(
    original: &FlowBlockDefinition,
    handler: &str,
    sample_count: usize,
    golden_run_ids: &[String],
) -> BridgeResult<String> {
    if original.sealed {
        return Err(BridgeError::InvalidInput(format!(
            "cannot crystallize sealed built-in block '{}'",
            original.id
        )));
    }
    let clean_handler = handler.trim();
    if clean_handler.is_empty() || clean_handler.chars().any(char::is_control) {
        return Err(BridgeError::InvalidInput(
            "crystallize handler URI must be a non-empty single-line string".to_string(),
        ));
    }

    let original_markdown = if original.markdown.trim().is_empty() {
        render_block_markdown(original)?
    } else {
        original.markdown.clone()
    };

    let mut promoted = original.clone();
    promoted.runtime = BlockRuntime::Deterministic;
    promoted.handler = Some(clean_handler.to_string());
    promoted.version = bump_minor_semver(&original.version);
    promoted.model_policy = None;
    promoted.crystallized_from = Some(CrystallizedProvenance {
        id: original.id.clone(),
        version: original.version.clone(),
        promoted_at: crate::now_rfc3339(),
        golden_run_ids: golden_run_ids.to_vec(),
    });

    let mut body = String::new();
    let purpose = if original.sections.purpose.trim().is_empty() {
        original.description.trim()
    } else {
        original.sections.purpose.trim()
    };
    if !purpose.is_empty() {
        let _ = writeln!(body, "## Purpose\n{purpose}\n");
    }
    let _ = writeln!(
        body,
        "## Deterministic Binding\nHandler: `{clean_handler}`\n\nCrystallized from `{id}@{ver}` after verifying {sample_count} historical execution sample(s).\n",
        id = original.id,
        ver = original.version
    );
    if !original.sections.dry_run_behavior.trim().is_empty() {
        let _ = writeln!(
            body,
            "## Dry-Run Behavior\n{}\n",
            original.sections.dry_run_behavior.trim()
        );
    }
    if !original.sections.error_handling.trim().is_empty() {
        let _ = writeln!(
            body,
            "## Error Handling\n{}\n",
            original.sections.error_handling.trim()
        );
    }
    if !original.sections.examples.trim().is_empty() {
        let _ = writeln!(body, "## Examples\n{}\n", original.sections.examples.trim());
    }

    let backup_json = serde_json::to_string(&json!({ "markdown": original_markdown }))
        .map_err(|err| BridgeError::InvalidInput(format!("encode crystallize backup: {err}")))?;
    let safe_backup = backup_json.replace("-->", r"--\u003e");
    let _ = writeln!(
        body,
        "{CRYSTALLIZED_BACKUP_MARKER_PREFIX}{safe_backup}{CRYSTALLIZED_BACKUP_MARKER_SUFFIX}"
    );

    promoted.sections.raw_body = body;
    let rendered = render_block_markdown(&promoted)?;
    // Guarantee the synthesized document parses cleanly back into a valid block definition.
    let _ = parse_block_markdown(&rendered)?;
    Ok(rendered)
}

/// Extracts the embedded pre-crystallization YAML+Markdown definition from a crystallized block's
/// Markdown body, enabling instant lossless rollback via `POST /api/flows/blocks/{id}/uncrystallize`.
#[must_use]
pub fn extract_crystallized_previous_markdown(block_markdown: &str) -> Option<String> {
    let start = block_markdown.find(CRYSTALLIZED_BACKUP_MARKER_PREFIX)?;
    let rest = &block_markdown[start + CRYSTALLIZED_BACKUP_MARKER_PREFIX.len()..];
    let end = rest.find(CRYSTALLIZED_BACKUP_MARKER_SUFFIX)?;
    let json_str = rest[..end].trim();
    let parsed: Value = serde_json::from_str(json_str).ok()?;
    parsed
        .get("markdown")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
}

fn bump_minor_semver(version: &str) -> String {
    let mut parts = version.trim().split('.');
    if let (Some(maj_s), Some(min_s)) = (parts.next(), parts.next())
        && let (Ok(maj), Ok(min)) = (maj_s.parse::<u64>(), min_s.parse::<u64>())
    {
        return format!("{maj}.{}.0", min.saturating_add(1));
    }
    "1.1.0".to_string()
}
