//! `bridge skill eval` CLI subcommand implementation.

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use bridge_core::{
    BridgeStore, CachePersistenceStore, Clock, ProjectSkillEvalReport, ProjectSkillEvalRequest,
    SystemClock,
};
use bridge_store::SqliteStore;

use crate::cli::serve::resolve_embedding_config;
use crate::cli::{SkillCmd, SkillEvalArgs, resolve_db_path, resolve_project_slug};
use crate::memory::EmbeddingProviderRegistry;
use crate::skill_engine::{
    PinnedGitSkillRegistryLoader, SkillEngine, SkillEvalRunner,
    evaluate_skill_directory_with_options,
};

pub(super) async fn run_skill(action: SkillCmd) -> Result<ExitCode> {
    match action {
        SkillCmd::Eval(args) => run_skill_eval(args).await,
    }
}

async fn run_skill_eval(args: SkillEvalArgs) -> Result<ExitCode> {
    let report = if let Some(ref path) = args.path {
        evaluate_skill_directory_with_options(path, args.skill.as_deref(), args.include_untested)
            .with_context(|| format!("failed to evaluate skills at '{}'", path.display()))?
    } else if let Some(project_slug) = resolve_project_slug(args.project.as_deref()) {
        evaluate_project_from_db(&project_slug, &args).await?
    } else {
        let default_dir = PathBuf::from(".bridge/skills");
        if default_dir.is_dir() {
            evaluate_skill_directory_with_options(
                &default_dir,
                args.skill.as_deref(),
                args.include_untested,
            )
            .with_context(|| format!("failed to evaluate skills in '{}'", default_dir.display()))?
        } else {
            bail!("specify --path <dir-or-SKILL.md> or --project <slug> (or set BRIDGE_PROJECT)");
        }
    };

    if args.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print!("{}", format_eval_report_table(&report));
    }

    if report.all_passed {
        Ok(ExitCode::SUCCESS)
    } else {
        Ok(ExitCode::FAILURE)
    }
}

async fn evaluate_project_from_db(
    project_slug: &str,
    args: &SkillEvalArgs,
) -> Result<ProjectSkillEvalReport> {
    let db_path = resolve_db_path(args.db.as_deref());
    let store = Arc::new(
        SqliteStore::open(&db_path)
            .with_context(|| format!("failed to open SQLite DB '{}'", db_path.display()))?,
    );
    let data_dir = db_path
        .parent()
        .map_or_else(|| PathBuf::from("."), PathBuf::from);
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    let persistence: Arc<dyn CachePersistenceStore> =
        Arc::clone(&store) as Arc<dyn CachePersistenceStore>;
    let store_dyn: Arc<dyn BridgeStore> = store;

    let embedding_cfg = resolve_embedding_config(None);
    let registry = Arc::new(EmbeddingProviderRegistry::from_config(embedding_cfg));
    let registry_loader = Arc::new(PinnedGitSkillRegistryLoader::new(
        data_dir,
        Arc::clone(&clock),
        Arc::clone(&persistence),
    ));
    let _ = registry_loader.cache().warm_from_store().await;

    let engine = Arc::new(
        SkillEngine::new(store_dyn, registry)
            .with_cache_persistence(clock, persistence)
            .with_pinned_registry_loader(registry_loader),
    );
    let _ = engine.query_embedding_cache().warm_from_store().await;

    let filter = args
        .skill
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let req = ProjectSkillEvalRequest {
        skill_id: filter.clone(),
        skill_name: filter,
        include_untested: args.include_untested,
    };

    let runner = SkillEvalRunner::new(engine);
    runner
        .evaluate_project_skills(project_slug, &req)
        .await
        .with_context(|| format!("failed to evaluate skills for project '{project_slug}'"))
}

/// Formats a [`ProjectSkillEvalReport`] into a concise human-readable terminal table.
#[must_use]
pub fn format_eval_report_table(report: &ProjectSkillEvalReport) -> String {
    use std::fmt::Write as _;

    let mut out = String::new();
    let status = if report.all_passed { "PASS" } else { "FAIL" };
    let _ = writeln!(
        out,
        "Skill Evals [{status}] — scope: {} | mode: {} | {} ms",
        report.project_slug, report.embedding_mode, report.duration_ms
    );
    let _ = writeln!(
        out,
        "Skills: {}/{} passed | Cases: {}/{} passed | Precision: {:.1}% | Recall: {:.1}% | False-Fire: {:.1}%",
        report.skills_passed,
        report.total_skills_evaluated,
        report.passed_cases,
        report.total_cases,
        report.overall_precision * 100.0,
        report.overall_recall * 100.0,
        report.overall_false_fire_rate * 100.0
    );

    if report.skills.is_empty() {
        let _ = writeln!(out, "(no skills with eval cases matched)");
        return out;
    }

    let _ = writeln!(
        out,
        "\n{:<6} {:<32} {:<10} {:>7} {:>8} {:>8} {:>10}",
        "STATUS", "SKILL", "MODE", "CASES", "PREC", "RECALL", "FALSE_FIRE"
    );
    let _ = writeln!(out, "{}", "-".repeat(87));

    for skill in &report.skills {
        let badge = if skill.passed { "PASS" } else { "FAIL" };
        let cases_col = format!("{}/{}", skill.passed_cases, skill.total_cases);
        let _ = writeln!(
            out,
            "{:<6} {:<32} {:<10} {:>7} {:>7.1}% {:>7.1}% {:>9.1}%",
            badge,
            truncate_display(&skill.skill_name, 32),
            skill.activation_mode,
            cases_col,
            skill.precision * 100.0,
            skill.recall * 100.0,
            skill.false_fire_rate * 100.0,
        );

        for case in &skill.cases {
            if !case.passed {
                let kind = if case.expected_fire {
                    "should_fire"
                } else {
                    "must_not_fire"
                };
                let _ = writeln!(
                    out,
                    "   [FAIL {kind}] query={:?} expected={} actual={} reason={}",
                    case.query, case.expected_fire, case.actual_fire, case.reason
                );
            }
        }
    }

    out
}

fn truncate_display(value: &str, max_chars: usize) -> String {
    if value.chars().count() <= max_chars {
        return value.to_string();
    }
    let keep = max_chars.saturating_sub(1);
    let prefix: String = value.chars().take(keep).collect();
    format!("{prefix}~")
}

#[cfg(test)]
mod tests {
    use super::*;
    use bridge_core::{SkillActivationMode, SkillEvalCaseResult, SkillEvalResult, SkillSource};

    #[test]
    fn formats_human_readable_table_with_failing_case_details() {
        let report = ProjectSkillEvalReport {
            project_slug: "demo".to_string(),
            total_skills_evaluated: 1,
            skills_passed: 0,
            skills_failed: 1,
            total_cases: 2,
            passed_cases: 1,
            failed_cases: 1,
            overall_precision: 1.0,
            overall_recall: 0.5,
            overall_false_fire_rate: 0.0,
            all_passed: false,
            duration_ms: 4,
            embedding_mode: "deterministic_only".to_string(),
            skills: vec![SkillEvalResult {
                skill_id: "local:a/SKILL.md".to_string(),
                skill_name: "sqlite-debug".to_string(),
                source: SkillSource::Repo,
                activation_mode: SkillActivationMode::Triggered,
                total_cases: 2,
                passed_cases: 1,
                failed_cases: 1,
                precision: 1.0,
                recall: 0.5,
                false_fire_rate: 0.0,
                passed: false,
                cases: vec![
                    SkillEvalCaseResult {
                        query: "SQLITE_BUSY lock".to_string(),
                        touched_paths: Vec::new(),
                        mode: None,
                        expected_fire: true,
                        actual_fire: true,
                        passed: true,
                        score: Some(1.2),
                        cosine_score: None,
                        reason: "keyword: SQLITE_BUSY".to_string(),
                    },
                    SkillEvalCaseResult {
                        query: "database jammed".to_string(),
                        touched_paths: Vec::new(),
                        mode: None,
                        expected_fire: true,
                        actual_fire: false,
                        passed: false,
                        score: None,
                        cosine_score: None,
                        reason: "no deterministic trigger matched".to_string(),
                    },
                ],
            }],
        };

        let table = format_eval_report_table(&report);
        assert!(table.contains("Skill Evals [FAIL]"));
        assert!(table.contains("sqlite-debug"));
        assert!(table.contains("[FAIL should_fire]"));
        assert!(table.contains("database jammed"));
    }
}
