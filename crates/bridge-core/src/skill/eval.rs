//! Skill activation evaluation DTOs and pure metric calculation helpers.

use serde::{Deserialize, Serialize};

use super::v2::SkillActivationMode;
use super::{SkillMode, SkillSource};

/// Evaluation result for a single `should_fire` or `must_not_fire` test case.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SkillEvalCaseResult {
    /// Simulated turn query text.
    pub query: String,
    /// Simulated touched file paths.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub touched_paths: Vec<String>,
    /// Simulated turn mode, when configured on the case.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<SkillMode>,
    /// Whether the skill was expected to activate on this case.
    pub expected_fire: bool,
    /// Whether the skill actually activated during evaluation.
    pub actual_fire: bool,
    /// `true` when `expected_fire == actual_fire`.
    pub passed: bool,
    /// Combined trigger ranking score when the skill activated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub score: Option<f64>,
    /// Skill-only cosine similarity when embeddings were evaluated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cosine_score: Option<f64>,
    /// Human-readable trigger explanation (or silence reason).
    #[serde(default)]
    pub reason: String,
}

/// Aggregated evaluation result for one [`super::ProjectSkill`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SkillEvalResult {
    /// Skill identifier.
    pub skill_id: String,
    /// Skill display name.
    pub skill_name: String,
    /// Trusted origin of the skill.
    pub source: SkillSource,
    /// Activation mode of the skill.
    pub activation_mode: SkillActivationMode,
    /// Total eval cases run (`should_fire + must_not_fire`).
    pub total_cases: usize,
    /// Number of passing cases.
    pub passed_cases: usize,
    /// Number of failing cases.
    pub failed_cases: usize,
    /// Precision (`tp / (tp + fp)`, or `1.0` when `tp + fp == 0`).
    pub precision: f64,
    /// Recall (`tp / (tp + fn)`, or `1.0` when `tp + fn == 0`).
    pub recall: f64,
    /// False-fire rate (`fp / (fp + tn)`, or `0.0` when `fp + tn == 0`).
    pub false_fire_rate: f64,
    /// `true` when every evaluated case passed (`failed_cases == 0`).
    pub passed: bool,
    /// Per-case evaluation trace.
    #[serde(default)]
    pub cases: Vec<SkillEvalCaseResult>,
}

/// Request payload for `POST /api/projects/{slug}/skills/eval`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProjectSkillEvalRequest {
    /// Optional skill ID filter to evaluate a single skill.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skill_id: Option<String>,
    /// Optional skill name filter (case-insensitive) to evaluate a single skill.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skill_name: Option<String>,
    /// When `true`, also include skills with empty `evals` matrices in the report.
    pub include_untested: bool,
}

/// Aggregated evaluation report across a project's skills.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProjectSkillEvalReport {
    /// Evaluated project slug.
    pub project_slug: String,
    /// Number of skills included in this report.
    pub total_skills_evaluated: usize,
    /// Number of skills whose cases all passed.
    pub skills_passed: usize,
    /// Number of skills with at least one failed case.
    pub skills_failed: usize,
    /// Total eval cases across all evaluated skills.
    pub total_cases: usize,
    /// Total passing cases across all evaluated skills.
    pub passed_cases: usize,
    /// Total failing cases across all evaluated skills.
    pub failed_cases: usize,
    /// Overall precision across all cases.
    pub overall_precision: f64,
    /// Overall recall across all cases.
    pub overall_recall: f64,
    /// Overall false-fire rate across all negative cases.
    pub overall_false_fire_rate: f64,
    /// `true` when every evaluated skill passed (`skills_failed == 0`).
    pub all_passed: bool,
    /// Wall-clock evaluation duration in milliseconds.
    pub duration_ms: u64,
    /// Embedding mode active during evaluation (e.g. `"cosine"`, `"deterministic_only"`).
    pub embedding_mode: String,
    /// Per-skill evaluation results.
    pub skills: Vec<SkillEvalResult>,
}

fn usize_to_f64(value: usize) -> f64 {
    u32::try_from(value).map_or(f64::from(u32::MAX), f64::from)
}

/// Computes `(passed, failed, precision, recall, false_fire_rate)` over a slice of
/// [`SkillEvalCaseResult`] entries.
///
/// Zero-denominator edge cases return clean defaults:
/// - `precision = 1.0` when there are no positive fires (`tp + fp == 0`),
/// - `recall = 1.0` when there are no expected positive cases (`tp + fn == 0`),
/// - `false_fire_rate = 0.0` when there are no expected negative cases (`fp + tn == 0`).
#[must_use]
pub fn compute_skill_eval_metrics(cases: &[SkillEvalCaseResult]) -> (usize, usize, f64, f64, f64) {
    let mut tp = 0_usize;
    let mut fp = 0_usize;
    let mut fn_count = 0_usize;
    let mut tn = 0_usize;

    for case in cases {
        match (case.expected_fire, case.actual_fire) {
            (true, true) => tp += 1,
            (false, true) => fp += 1,
            (true, false) => fn_count += 1,
            (false, false) => tn += 1,
        }
    }

    let passed = tp + tn;
    let failed = fp + fn_count;
    let precision = if tp + fp == 0 {
        1.0
    } else {
        usize_to_f64(tp) / usize_to_f64(tp + fp)
    };
    let recall = if tp + fn_count == 0 {
        1.0
    } else {
        usize_to_f64(tp) / usize_to_f64(tp + fn_count)
    };
    let false_fire_rate = if fp + tn == 0 {
        0.0
    } else {
        usize_to_f64(fp) / usize_to_f64(fp + tn)
    };

    (passed, failed, precision, recall, false_fire_rate)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_case(expected_fire: bool, actual_fire: bool) -> SkillEvalCaseResult {
        SkillEvalCaseResult {
            query: "q".to_string(),
            touched_paths: Vec::new(),
            mode: None,
            expected_fire,
            actual_fire,
            passed: expected_fire == actual_fire,
            score: actual_fire.then_some(0.9),
            cosine_score: None,
            reason: String::new(),
        }
    }

    #[test]
    fn compute_metrics_handles_empty_and_zero_denominators() {
        let (passed, failed, precision, recall, ffr) = compute_skill_eval_metrics(&[]);
        assert_eq!((passed, failed), (0, 0));
        assert!((precision - 1.0).abs() < f64::EPSILON);
        assert!((recall - 1.0).abs() < f64::EPSILON);
        assert!(ffr.abs() < f64::EPSILON);

        // Only positive cases, all firing cleanly.
        let pos_only = [mk_case(true, true), mk_case(true, true)];
        let (passed, failed, precision, recall, ffr) = compute_skill_eval_metrics(&pos_only);
        assert_eq!((passed, failed), (2, 0));
        assert!((precision - 1.0).abs() < f64::EPSILON);
        assert!((recall - 1.0).abs() < f64::EPSILON);
        assert!(ffr.abs() < f64::EPSILON);

        // Only negative cases, all silent.
        let neg_only = [mk_case(false, false), mk_case(false, false)];
        let (passed, failed, precision, recall, ffr) = compute_skill_eval_metrics(&neg_only);
        assert_eq!((passed, failed), (2, 0));
        assert!((precision - 1.0).abs() < f64::EPSILON);
        assert!((recall - 1.0).abs() < f64::EPSILON);
        assert!(ffr.abs() < f64::EPSILON);
    }

    #[test]
    fn compute_metrics_mixed_confusion_matrix() {
        // 3 TP, 1 FP, 1 FN, 3 TN => passed=6, failed=2, P=0.75, R=0.75, FFR=0.25
        let cases = [
            mk_case(true, true),
            mk_case(true, true),
            mk_case(true, true),
            mk_case(true, false),
            mk_case(false, true),
            mk_case(false, false),
            mk_case(false, false),
            mk_case(false, false),
        ];
        let (passed, failed, precision, recall, ffr) = compute_skill_eval_metrics(&cases);
        assert_eq!((passed, failed), (6, 2));
        assert!((precision - 0.75).abs() < 1e-12);
        assert!((recall - 0.75).abs() < 1e-12);
        assert!((ffr - 0.25).abs() < 1e-12);
    }
}
