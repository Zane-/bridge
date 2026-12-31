//! Deterministic & semantic Skill Eval Runner (`SkillEvalRunner` + local directory evaluator).
//!
//! Runs every skill's `evals.should_fire` and `evals.must_not_fire` test matrix against
//! [`SkillEngine`]'s real matching pipeline (deterministic triggers + skill-only cosine gate),
//! reporting per-case pass/fail traces and exact Precision, Recall, and False-Fire Rate metrics.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use bridge_core::{
    BridgeError, BridgeResult, ProjectSkill, ProjectSkillEvalReport, ProjectSkillEvalRequest,
    SkillActivationMode, SkillEvalCase, SkillEvalCaseResult, SkillEvalResult, SkillSource,
    compute_skill_eval_metrics, parse_skill_markdown,
};

use super::matcher::{
    PreparedTurn, dedupe_by_precedence, deterministic_hits, effective_skill_min_similarity,
    format_trigger_reason, score_triggered_skill, skill_eligible,
};
use super::{
    EMBEDDING_MODE_COSINE, EMBEDDING_MODE_DETERMINISTIC_ONLY, SkillEngine, normalize_slug,
};

const MAX_LOCAL_SKILL_FILE_BYTES: u64 = 32 * 1024;
const MAX_LOCAL_WALK_DEPTH: usize = 8;

/// Evaluates `SKILL.md` v2 `evals.should_fire` and `evals.must_not_fire` suites against a live
/// [`SkillEngine`].
#[derive(Debug, Clone)]
pub struct SkillEvalRunner {
    engine: Arc<SkillEngine>,
}

impl SkillEvalRunner {
    /// Creates a [`SkillEvalRunner`] backed by `engine`.
    #[must_use]
    pub const fn new(engine: Arc<SkillEngine>) -> Self {
        Self { engine }
    }

    /// Evaluates project skills for `project_slug` according to `req`.
    ///
    /// # Errors
    /// Returns [`BridgeError::NotFound`] if `project_slug` does not exist, or any store error.
    pub async fn evaluate_project_skills(
        &self,
        project_slug: &str,
        req: &ProjectSkillEvalRequest,
    ) -> BridgeResult<ProjectSkillEvalReport> {
        let started = Instant::now();
        let slug = normalize_slug(project_slug);
        let effective = self.engine.load_effective_skills(&slug, false).await?;
        let provider = self.engine.resolve_provider(&slug).await;

        let mut embedding_mode = EMBEDDING_MODE_DETERMINISTIC_ONLY.to_string();
        if !provider.is_lexical_only() {
            let summary = self
                .engine
                .embed_project_skills(&slug, &effective.skills, provider.as_ref())
                .await;
            self.engine.record_embed_outcome(&slug, &summary);
            if summary.mode == EMBEDDING_MODE_COSINE {
                embedding_mode = EMBEDDING_MODE_COSINE.to_string();
            }
        }

        let active_deduped_ids: HashSet<&str> = dedupe_by_precedence(&effective.skills)
            .into_iter()
            .map(|s| s.id.as_str())
            .collect();
        let targets = select_target_skills(&effective.skills, req);
        let mut skill_results = Vec::with_capacity(targets.len());
        let mut all_cases = Vec::new();
        let mut used_cosine = false;

        for skill in targets {
            let mut cases =
                Vec::with_capacity(skill.evals.should_fire.len() + skill.evals.must_not_fire.len());
            for (expected_fire, eval_case) in skill
                .evals
                .should_fire
                .iter()
                .map(|c| (true, c))
                .chain(skill.evals.must_not_fire.iter().map(|c| (false, c)))
            {
                let (result, case_used_cosine) = self
                    .evaluate_case(
                        &slug,
                        &active_deduped_ids,
                        skill,
                        eval_case,
                        expected_fire,
                        provider.as_ref(),
                    )
                    .await;
                if case_used_cosine {
                    used_cosine = true;
                }
                all_cases.push(result.clone());
                cases.push(result);
            }
            skill_results.push(build_skill_eval_result(skill, cases));
        }

        if used_cosine {
            embedding_mode = EMBEDDING_MODE_COSINE.to_string();
        }

        Ok(build_project_eval_report(
            slug,
            skill_results,
            &all_cases,
            embedding_mode,
            started,
        ))
    }

    async fn evaluate_case(
        &self,
        slug: &str,
        active_deduped_ids: &HashSet<&str>,
        skill: &ProjectSkill,
        eval_case: &SkillEvalCase,
        expected_fire: bool,
        provider: &dyn crate::memory::EmbeddingProvider,
    ) -> (SkillEvalCaseResult, bool) {
        let turn = PreparedTurn::new(&eval_case.query, &eval_case.touched_paths, eval_case.mode);
        let outcome = self
            .engine
            .evaluate_target_skill_for_eval(
                slug,
                active_deduped_ids,
                skill,
                &eval_case.query,
                &turn,
                provider,
            )
            .await;

        if let Some(hit) = outcome.matched {
            let result = SkillEvalCaseResult {
                query: eval_case.query.clone(),
                touched_paths: eval_case.touched_paths.clone(),
                mode: eval_case.mode,
                expected_fire,
                actual_fire: true,
                passed: expected_fire,
                score: Some(hit.score),
                cosine_score: hit.cosine_score,
                reason: hit.reason,
            };
            return (result, outcome.used_cosine);
        }

        let min_sim =
            effective_skill_min_similarity(skill.activation.min_similarity_bps, provider.model());
        let reason = if outcome.shadowed {
            "shadowed by a higher-precedence skill of the same name".to_string()
        } else {
            explain_silence(skill, eval_case, outcome.cosine_score, min_sim)
        };

        let result = SkillEvalCaseResult {
            query: eval_case.query.clone(),
            touched_paths: eval_case.touched_paths.clone(),
            mode: eval_case.mode,
            expected_fire,
            actual_fire: false,
            passed: !expected_fire,
            score: None,
            cosine_score: outcome.cosine_score,
            reason,
        };
        (result, outcome.used_cosine)
    }
}

fn select_target_skills<'a>(
    effective_skills: &'a [ProjectSkill],
    req: &ProjectSkillEvalRequest,
) -> Vec<&'a ProjectSkill> {
    let filter_id = req
        .skill_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let filter_name = req
        .skill_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let has_explicit_filter = filter_id.is_some() || filter_name.is_some();

    let deduped = dedupe_by_precedence(effective_skills);
    let mut selected: Vec<&ProjectSkill> = deduped
        .into_iter()
        .filter(|skill| matches_filter(skill, filter_id, filter_name))
        .filter(|skill| {
            req.include_untested
                || has_explicit_filter
                || !skill.evals.should_fire.is_empty()
                || !skill.evals.must_not_fire.is_empty()
        })
        .collect();

    // If an explicit skill_id filter targeted a shadowed skill, still allow inspecting it directly.
    if selected.is_empty()
        && let Some(id) = filter_id
        && let Some(found) = effective_skills.iter().find(|s| s.id == id)
    {
        selected.push(found);
    }

    selected.sort_by(|a, b| {
        a.name
            .to_ascii_lowercase()
            .cmp(&b.name.to_ascii_lowercase())
            .then_with(|| a.id.cmp(&b.id))
    });
    selected
}

fn matches_filter(
    skill: &ProjectSkill,
    filter_id: Option<&str>,
    filter_name: Option<&str>,
) -> bool {
    match (filter_id, filter_name) {
        (Some(id), Some(name)) => skill.id == id || skill.name.eq_ignore_ascii_case(name),
        (Some(id), None) => skill.id == id,
        (None, Some(name)) => skill.name.eq_ignore_ascii_case(name),
        (None, None) => true,
    }
}

fn explain_silence(
    skill: &ProjectSkill,
    eval_case: &SkillEvalCase,
    cosine_score: Option<f64>,
    min_similarity: f64,
) -> String {
    if !skill.enabled || skill.overridden_disabled {
        return "skill disabled or opted out".to_string();
    }
    if !skill_eligible(skill, eval_case.mode) {
        return "turn mode excluded by skill modes".to_string();
    }
    if skill.activation.mode == SkillActivationMode::Manual {
        return "manual activation mode (never auto-fires)".to_string();
    }
    if let Some(c) = cosine_score.filter(|v| v.is_finite()) {
        let mut s = String::new();
        let _ = write!(
            s,
            "no trigger matched (cosine={c:.2} < threshold {min_similarity:.2})"
        );
        return s;
    }
    "no deterministic or semantic trigger matched".to_string()
}

fn build_skill_eval_result(
    skill: &ProjectSkill,
    cases: Vec<SkillEvalCaseResult>,
) -> SkillEvalResult {
    let total_cases = cases.len();
    let (passed_cases, failed_cases, precision, recall, false_fire_rate) =
        compute_skill_eval_metrics(&cases);
    SkillEvalResult {
        skill_id: skill.id.clone(),
        skill_name: skill.name.clone(),
        source: skill.source,
        activation_mode: skill.activation.mode,
        total_cases,
        passed_cases,
        failed_cases,
        precision,
        recall,
        false_fire_rate,
        passed: failed_cases == 0,
        cases,
    }
}

fn build_project_eval_report(
    project_slug: String,
    skills: Vec<SkillEvalResult>,
    all_cases: &[SkillEvalCaseResult],
    embedding_mode: String,
    started: Instant,
) -> ProjectSkillEvalReport {
    let total_skills_evaluated = skills.len();
    let skills_passed = skills.iter().filter(|s| s.passed).count();
    let skills_failed = total_skills_evaluated.saturating_sub(skills_passed);
    let (passed_cases, failed_cases, overall_precision, overall_recall, overall_false_fire_rate) =
        compute_skill_eval_metrics(all_cases);
    let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);

    ProjectSkillEvalReport {
        project_slug,
        total_skills_evaluated,
        skills_passed,
        skills_failed,
        total_cases: all_cases.len(),
        passed_cases,
        failed_cases,
        overall_precision,
        overall_recall,
        overall_false_fire_rate,
        all_passed: skills_failed == 0,
        duration_ms,
        embedding_mode,
        skills,
    }
}

/// Evaluates `SKILL.md` files locally (either a single `SKILL.md` file or a directory tree)
/// using deterministic triggers without requiring a running Bridge Hub or SQLite database.
///
/// # Errors
/// Returns [`BridgeError::NotFound`] if `path` does not exist, or [`BridgeError::InvalidInput`]
/// if no valid `SKILL.md` files are found or a targeted file fails parsing.
pub fn evaluate_skill_directory(path: &Path) -> BridgeResult<ProjectSkillEvalReport> {
    evaluate_skill_directory_with_options(path, None, false)
}

/// Evaluates local `SKILL.md` files under `path` with optional skill ID/name filtering and
/// `include_untested` control (used by `bridge skill eval --path <dir>`).
///
/// # Errors
/// Returns [`BridgeError::NotFound`] if `path` does not exist, or [`BridgeError::InvalidInput`]
/// if files cannot be read or parsed.
pub fn evaluate_skill_directory_with_options(
    path: &Path,
    skill_filter: Option<&str>,
    include_untested: bool,
) -> BridgeResult<ProjectSkillEvalReport> {
    let started = Instant::now();
    if !path.exists() {
        return Err(BridgeError::NotFound(format!(
            "skill path '{}' does not exist",
            path.display()
        )));
    }

    let skills = load_local_skills(path)?;
    if skills.is_empty() {
        return Err(BridgeError::InvalidInput(format!(
            "no SKILL.md files found under '{}'",
            path.display()
        )));
    }

    let filter = skill_filter.map(str::trim).filter(|s| !s.is_empty());
    let req = ProjectSkillEvalRequest {
        skill_id: filter.map(ToString::to_string),
        skill_name: filter.map(ToString::to_string),
        include_untested,
    };
    let targets = select_target_skills(&skills, &req);

    let mut skill_results = Vec::with_capacity(targets.len());
    let mut all_cases = Vec::new();
    for skill in targets {
        let mut cases =
            Vec::with_capacity(skill.evals.should_fire.len() + skill.evals.must_not_fire.len());
        for (expected_fire, eval_case) in skill
            .evals
            .should_fire
            .iter()
            .map(|c| (true, c))
            .chain(skill.evals.must_not_fire.iter().map(|c| (false, c)))
        {
            let result = evaluate_local_case(skill, eval_case, expected_fire);
            all_cases.push(result.clone());
            cases.push(result);
        }
        skill_results.push(build_skill_eval_result(skill, cases));
    }

    let label = path
        .file_name()
        .and_then(|n| n.to_str())
        .map_or_else(|| "local".to_string(), ToString::to_string);

    Ok(build_project_eval_report(
        label,
        skill_results,
        &all_cases,
        EMBEDDING_MODE_DETERMINISTIC_ONLY.to_string(),
        started,
    ))
}

fn evaluate_local_case(
    skill: &ProjectSkill,
    eval_case: &SkillEvalCase,
    expected_fire: bool,
) -> SkillEvalCaseResult {
    let eligible = skill_eligible(skill, eval_case.mode);
    let min_sim = effective_skill_min_similarity(skill.activation.min_similarity_bps, "");

    if !eligible {
        return SkillEvalCaseResult {
            query: eval_case.query.clone(),
            touched_paths: eval_case.touched_paths.clone(),
            mode: eval_case.mode,
            expected_fire,
            actual_fire: false,
            passed: !expected_fire,
            score: None,
            cosine_score: None,
            reason: explain_silence(skill, eval_case, None, min_sim),
        };
    }

    match skill.activation.mode {
        SkillActivationMode::Always => SkillEvalCaseResult {
            query: eval_case.query.clone(),
            touched_paths: eval_case.touched_paths.clone(),
            mode: eval_case.mode,
            expected_fire,
            actual_fire: true,
            passed: expected_fire,
            score: Some(0.0),
            cosine_score: None,
            reason: "always-on (mode match)".to_string(),
        },
        SkillActivationMode::Manual => SkillEvalCaseResult {
            query: eval_case.query.clone(),
            touched_paths: eval_case.touched_paths.clone(),
            mode: eval_case.mode,
            expected_fire,
            actual_fire: false,
            passed: !expected_fire,
            score: None,
            cosine_score: None,
            reason: "manual activation mode (never auto-fires)".to_string(),
        },
        SkillActivationMode::Triggered => {
            let turn =
                PreparedTurn::new(&eval_case.query, &eval_case.touched_paths, eval_case.mode);
            let hits = deterministic_hits(skill, &turn);
            if let Some(score) =
                score_triggered_skill(&hits, None, min_sim, skill.activation.priority)
            {
                SkillEvalCaseResult {
                    query: eval_case.query.clone(),
                    touched_paths: eval_case.touched_paths.clone(),
                    mode: eval_case.mode,
                    expected_fire,
                    actual_fire: true,
                    passed: expected_fire,
                    score: Some(score),
                    cosine_score: None,
                    reason: format_trigger_reason(&hits, None, min_sim),
                }
            } else {
                SkillEvalCaseResult {
                    query: eval_case.query.clone(),
                    touched_paths: eval_case.touched_paths.clone(),
                    mode: eval_case.mode,
                    expected_fire,
                    actual_fire: false,
                    passed: !expected_fire,
                    score: None,
                    cosine_score: None,
                    reason: "no deterministic trigger matched".to_string(),
                }
            }
        }
    }
}

fn load_local_skills(path: &Path) -> BridgeResult<Vec<ProjectSkill>> {
    let meta = fs::symlink_metadata(path).map_err(|err| {
        BridgeError::InvalidInput(format!("failed to inspect '{}': {err}", path.display()))
    })?;
    if meta.file_type().is_symlink() {
        return Err(BridgeError::InvalidInput(format!(
            "refusing to read symlinked skill path '{}'",
            path.display()
        )));
    }
    if meta.is_file() {
        let rel = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("SKILL.md");
        return Ok(vec![read_local_skill_file(path, rel)?]);
    }

    let mut files = Vec::new();
    collect_skill_files(path, path, 0, &mut files)?;
    files.sort_by(|a, b| a.1.cmp(&b.1));

    let mut skills = Vec::with_capacity(files.len());
    for (abs_path, rel_path) in files {
        skills.push(read_local_skill_file(&abs_path, &rel_path)?);
    }
    Ok(skills)
}

fn collect_skill_files(
    root: &Path,
    dir: &Path,
    depth: usize,
    out: &mut Vec<(PathBuf, String)>,
) -> BridgeResult<()> {
    if depth > MAX_LOCAL_WALK_DEPTH {
        return Ok(());
    }
    let entries = fs::read_dir(dir).map_err(|err| {
        BridgeError::InvalidInput(format!(
            "failed to read directory '{}': {err}",
            dir.display()
        ))
    })?;
    for entry in entries {
        let entry = entry.map_err(|err| {
            BridgeError::InvalidInput(format!(
                "failed to inspect entry in '{}': {err}",
                dir.display()
            ))
        })?;
        let file_type = entry.file_type().map_err(|err| {
            BridgeError::InvalidInput(format!(
                "failed to inspect file type '{}': {err}",
                entry.path().display()
            ))
        })?;
        if file_type.is_symlink() {
            continue;
        }
        let child = entry.path();
        if file_type.is_dir() {
            let name = entry.file_name();
            if matches!(name.to_str(), Some(".git" | "target" | "node_modules")) {
                continue;
            }
            collect_skill_files(root, &child, depth + 1, out)?;
        } else if file_type.is_file()
            && entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.eq_ignore_ascii_case("SKILL.md"))
        {
            let rel = child
                .strip_prefix(root)
                .unwrap_or(&child)
                .to_string_lossy()
                .replace('\\', "/");
            out.push((child, rel));
        }
    }
    Ok(())
}

fn read_local_skill_file(file_path: &Path, rel_path: &str) -> BridgeResult<ProjectSkill> {
    let meta = fs::symlink_metadata(file_path).map_err(|err| {
        BridgeError::InvalidInput(format!("failed to stat '{}': {err}", file_path.display()))
    })?;
    if meta.file_type().is_symlink() {
        return Err(BridgeError::InvalidInput(format!(
            "refusing to read symlinked SKILL.md '{}'",
            file_path.display()
        )));
    }
    if meta.len() > MAX_LOCAL_SKILL_FILE_BYTES {
        return Err(BridgeError::InvalidInput(format!(
            "'{}' exceeds {MAX_LOCAL_SKILL_FILE_BYTES}-byte limit ({} bytes)",
            file_path.display(),
            meta.len()
        )));
    }
    let raw = fs::read_to_string(file_path).map_err(|err| {
        BridgeError::InvalidInput(format!("failed to read '{}': {err}", file_path.display()))
    })?;
    let spec = parse_skill_markdown(&raw, Some(rel_path))?;
    Ok(ProjectSkill {
        id: format!("local:{rel_path}"),
        project_slug: "local".to_string(),
        name: spec.name,
        description: spec.description,
        modes: spec.modes,
        body: spec.body,
        enabled: spec.enabled,
        source: SkillSource::Repo,
        path: Some(rel_path.to_string()),
        created_by: None,
        created_at: None,
        updated_at: None,
        activation: spec.activation,
        triggers: spec.triggers,
        evals: spec.evals,
        intent_hash: spec.intent_hash,
        overridden_disabled: false,
    })
}
