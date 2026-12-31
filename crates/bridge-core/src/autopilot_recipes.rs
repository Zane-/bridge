//! Language-aware deterministic Autopilot recipe catalog and project onboarding specs.
//!
//! Autopilots are Bridge's generic system for deterministic, auditable workflows. Every project
//! gets universal workflow + workspace hygiene recipes (`cleanup_worktrees`, `health_check`,
//! PR verification/review/merge automation) layered with language-specific deterministic cache
//! cleanup workflows derived from the project's detected or configured [`ToolchainPreset`]s.

use serde::{Deserialize, Serialize};

use crate::{
    AutopilotAction, AutopilotRule, AutopilotTrigger, CreateAutopilotRule, ToolchainPreset,
    normalize_toolchains,
};

/// Grouping category for built-in deterministic Autopilot recipes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutopilotRecipeCategory {
    /// PR verification, review wakeups, CI failure alerts, health audits, and gated auto-merge.
    Workflow,
    /// Deterministic local workspace hygiene (stale worktree pruning and language cache cleanup).
    Maintenance,
}

/// Template fields needed to materialize a recipe into a project's [`CreateAutopilotRule`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutopilotRecipeSpec {
    /// Human-friendly rule name (also used for idempotent onboarding deduplication).
    pub name: String,
    /// Concise explanation of what this deterministic workflow automates.
    pub description: String,
    /// Whether the onboarded rule starts enabled.
    pub enabled: bool,
    /// Trigger condition.
    pub trigger: AutopilotTrigger,
    /// Recurrence interval in minutes (for `Schedule` triggers).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule_interval_mins: Option<u32>,
    /// Deterministic hub action executed when triggered.
    pub action: AutopilotAction,
    /// Optional wakeup target (`"author"`, `"opposite_reviewer"`, or handle).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_agent: Option<String>,
    /// Destination channel for system reports or wakeups.
    pub channel: String,
    /// Wakeup prompt template or structured action parameter (e.g. `toolchain=rust`).
    #[serde(default)]
    pub prompt_template: String,
    /// Minimum cooldown in seconds between automatic executions.
    pub cooldown_secs: u64,
}

impl AutopilotRecipeSpec {
    /// Converts this recipe specification into a [`CreateAutopilotRule`] for `project_slug`.
    #[must_use]
    pub fn into_create_rule(
        self,
        project_slug: impl Into<String>,
        created_by: impl Into<String>,
    ) -> CreateAutopilotRule {
        CreateAutopilotRule {
            project_slug: project_slug.into(),
            name: self.name,
            description: self.description,
            enabled: self.enabled,
            trigger: self.trigger,
            schedule_interval_mins: self.schedule_interval_mins,
            action: self.action,
            target_agent: self.target_agent,
            channel: Some(self.channel),
            prompt_template: self.prompt_template,
            cooldown_secs: Some(self.cooldown_secs),
            created_by: created_by.into(),
        }
    }
}

/// One recommended Autopilot recipe tailored to a project's language toolchains.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutopilotRecipe {
    /// Stable unique recipe key (e.g. `"cleanup-worktrees"`, `"rust-cleanup-caches"`).
    pub key: String,
    /// Short display title shown in recipe cards.
    pub label: String,
    /// Compact trigger → action summary badge.
    pub badge: String,
    /// Workflow vs. maintenance category.
    pub category: AutopilotRecipeCategory,
    /// Associated language toolchain when this recipe is language-specific (`None` = universal).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub toolchain: Option<ToolchainPreset>,
    /// When `true`, included in default one-click / new-project maintenance onboarding.
    pub recommended_for_onboarding: bool,
    /// Concrete rule parameters materialized when installing this recipe.
    pub spec: AutopilotRecipeSpec,
}

/// Response returned by `GET /api/autopilots/recipes?project=<slug>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutopilotRecipeCatalog {
    /// Target project slug.
    pub project_slug: String,
    /// Effective language toolchains detected or configured for this project.
    pub toolchains: Vec<ToolchainPreset>,
    /// Ordered universal and language-specific Autopilot recipes for this project.
    pub recipes: Vec<AutopilotRecipe>,
}

/// Request payload for `POST /api/autopilots/onboard`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OnboardAutopilotsRequest {
    /// Target project slug.
    #[serde(alias = "project")]
    pub project_slug: String,
    /// Optional explicit subset of recipe keys to install. When omitted or empty, installs all
    /// recipes marked `recommended_for_onboarding` (plus workflow defaults when
    /// `include_workflow_defaults == true`).
    #[serde(default)]
    pub recipe_keys: Option<Vec<String>>,
    /// When `true` and `recipe_keys` is omitted, also installs universal workflow recipes
    /// (`Auto-Verify New PR Heads`, failure/review wakeups, and `Daily Stale-PR Health Check`).
    #[serde(default)]
    pub include_workflow_defaults: bool,
}

/// Summary returned by `POST /api/autopilots/onboard`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OnboardAutopilotsResponse {
    /// Target project slug.
    pub project_slug: String,
    /// Effective language toolchains used to pick language-specific recipes.
    pub toolchains: Vec<ToolchainPreset>,
    /// Newly created rules.
    pub created: Vec<AutopilotRule>,
    /// Names of recipes skipped because an identically named rule already existed on the project.
    pub skipped_existing: Vec<String>,
}

/// Parses an optional `toolchain=<preset>` directive from a `cleanup_caches` rule's
/// `prompt_template`. Returns `None` when unset or unrecognized (meaning: clean all active
/// toolchains for the project).
#[must_use]
pub fn parse_cache_cleanup_toolchain_filter(prompt_template: &str) -> Option<ToolchainPreset> {
    for token in prompt_template.split(|c: char| c.is_whitespace() || c == ',' || c == ';') {
        let Some(raw) = token
            .trim()
            .strip_prefix("toolchain=")
            .or_else(|| token.trim().strip_prefix("language="))
        else {
            continue;
        };
        if let Some(preset) = ToolchainPreset::ALL
            .iter()
            .copied()
            .find(|p| p.as_str().eq_ignore_ascii_case(raw.trim()))
        {
            return Some(preset);
        }
    }
    None
}

/// Builds the ordered catalog of universal and language-specific Autopilot recipes for a project
/// given its effective `toolchains`.
#[must_use]
pub fn recommended_autopilot_recipes(toolchains: &[ToolchainPreset]) -> Vec<AutopilotRecipe> {
    let normalized = normalize_toolchains(toolchains.iter().copied());
    let mut recipes = Vec::with_capacity(8 + normalized.len());

    // 1. Universal deterministic workspace hygiene (onboarded by default).
    recipes.push(scheduled_maintenance_recipe(
        "cleanup-worktrees",
        "Auto-Clean Stale Worktrees",
        "Every 2h → Prune merged & review worktrees",
        "Deterministically removes clean, idle merged/squash-merged/closed ephemeral worktrees \
         and detached review/sync checkouts, then prunes git metadata.",
        None,
        AutopilotAction::CleanupWorktrees,
        120,
        1_800,
        "",
    ));

    // 2. Language-tailored deterministic cache cleanup workflows (onboarded by default).
    for preset in normalized {
        recipes.push(language_cache_recipe(preset));
    }

    // 3. Universal PR workflow & health recipes.
    recipes.extend(universal_workflow_recipes());
    recipes
}

#[allow(clippy::too_many_arguments)]
fn scheduled_maintenance_recipe(
    key: &str,
    label: &str,
    badge: &str,
    description: &str,
    toolchain: Option<ToolchainPreset>,
    action: AutopilotAction,
    interval_mins: u32,
    cooldown_secs: u64,
    prompt_template: &str,
) -> AutopilotRecipe {
    AutopilotRecipe {
        key: key.to_string(),
        label: label.to_string(),
        badge: badge.to_string(),
        category: AutopilotRecipeCategory::Maintenance,
        toolchain,
        recommended_for_onboarding: true,
        spec: AutopilotRecipeSpec {
            name: label.to_string(),
            description: description.to_string(),
            enabled: true,
            trigger: AutopilotTrigger::Schedule,
            schedule_interval_mins: Some(interval_mins),
            action,
            target_agent: None,
            channel: "general".to_string(),
            prompt_template: prompt_template.to_string(),
            cooldown_secs,
        },
    }
}

#[allow(clippy::too_many_arguments)]
fn workflow_recipe(
    key: &str,
    label: &str,
    badge: &str,
    description: &str,
    trigger: AutopilotTrigger,
    schedule_interval_mins: Option<u32>,
    action: AutopilotAction,
    target_agent: Option<&str>,
    channel: &str,
    prompt_template: &str,
    cooldown_secs: u64,
) -> AutopilotRecipe {
    AutopilotRecipe {
        key: key.to_string(),
        label: label.to_string(),
        badge: badge.to_string(),
        category: AutopilotRecipeCategory::Workflow,
        toolchain: None,
        recommended_for_onboarding: false,
        spec: AutopilotRecipeSpec {
            name: label.to_string(),
            description: description.to_string(),
            enabled: true,
            trigger,
            schedule_interval_mins,
            action,
            target_agent: target_agent.map(ToString::to_string),
            channel: channel.to_string(),
            prompt_template: prompt_template.to_string(),
            cooldown_secs,
        },
    }
}

fn language_cache_recipe(preset: ToolchainPreset) -> AutopilotRecipe {
    match preset {
        ToolchainPreset::Rust => scheduled_maintenance_recipe(
            "rust-cleanup-caches",
            "Rust Cargo Cache Cleanup",
            "Every 2h · Rust → Evict idle target/ caches",
            "Sweeps idle per-worktree Cargo target directories, legacy shared debug caches, \
             and idle local target/ folders while skipping active runs.",
            Some(ToolchainPreset::Rust),
            AutopilotAction::CleanupCaches,
            120,
            1_800,
            "toolchain=rust",
        ),
        ToolchainPreset::Node => scheduled_maintenance_recipe(
            "node-cleanup-caches",
            "Node / Bundler Cache Cleanup",
            "Every 6h · Node / TS → Clear bundler caches",
            "Clears stale .next/cache, .expo, .vite, .turbo, and node_modules/.cache \
             directories in idle checkouts without removing dependencies.",
            Some(ToolchainPreset::Node),
            AutopilotAction::CleanupCaches,
            360,
            3_600,
            "toolchain=node",
        ),
        ToolchainPreset::Python => scheduled_maintenance_recipe(
            "python-cleanup-caches",
            "Python Test & Lint Cache Cleanup",
            "Every 12h · Python → Clear pytest/ruff/mypy caches",
            "Removes stale .pytest_cache, .mypy_cache, .ruff_cache, and __pycache__ \
             directories across idle worktrees.",
            Some(ToolchainPreset::Python),
            AutopilotAction::CleanupCaches,
            720,
            3_600,
            "toolchain=python",
        ),
        ToolchainPreset::SwiftIos => scheduled_maintenance_recipe(
            "swift-cleanup-caches",
            "Swift / iOS Build Cache Cleanup",
            "Every 4h · Swift / iOS → Clear .build & DerivedData",
            "Clears stale SwiftPM .build directories in idle worktrees and temporary project \
             DerivedData folders in /tmp.",
            Some(ToolchainPreset::SwiftIos),
            AutopilotAction::CleanupCaches,
            240,
            3_600,
            "toolchain=swift_ios",
        ),
        ToolchainPreset::Go => scheduled_maintenance_recipe(
            "go-cleanup-caches",
            "Go Build & Coverage Cache Cleanup",
            "Every 12h · Go → Clear stale build caches",
            "Removes stale Go build/coverage cache artifacts inside idle worktrees.",
            Some(ToolchainPreset::Go),
            AutopilotAction::CleanupCaches,
            720,
            3_600,
            "toolchain=go",
        ),
    }
}

fn universal_workflow_recipes() -> Vec<AutopilotRecipe> {
    vec![
        workflow_recipe(
            "auto-verify-prs",
            "Auto-Verify New PR Heads",
            "PR head → Hub verify",
            "Queue configured hub verification suites automatically whenever an open PR pushes a new commit.",
            AutopilotTrigger::PrHeadUpdated,
            None,
            AutopilotAction::RunVerify,
            None,
            "reviews",
            "",
            60,
        ),
        workflow_recipe(
            "wake-author-verify-fail",
            "Wake Author on Verification Failure",
            "Verify failed → @author",
            "Post a system wakeup mentioning the PR author whenever a hub verification suite fails or times out.",
            AutopilotTrigger::VerificationFailed,
            None,
            AutopilotAction::PostWakeup,
            Some("author"),
            "item",
            "Hub suite {suite} failed on {pr} @ {sha}. Check the sanitized log tail and address the failure.",
            180,
        ),
        workflow_recipe(
            "wake-reviewer-verified",
            "Wake Opposite Reviewer When Verified",
            "All green → @reviewer",
            "Ping an opposite-model-family reviewer once all required hub verification suites pass at the exact PR head.",
            AutopilotTrigger::VerificationPassed,
            None,
            AutopilotAction::PostWakeup,
            Some("opposite_reviewer"),
            "reviews",
            "All required hub verification suites passed on {pr} ({title}) @ {sha}. Ready for cross-model review.",
            180,
        ),
        workflow_recipe(
            "wake-author-ci-fail",
            "Wake Author on GitHub CI Failure",
            "CI failed → @author",
            "Notify the PR author in the item thread whenever GitHub CI checks transition to a failing state.",
            AutopilotTrigger::ChecksFailed,
            None,
            AutopilotAction::PostWakeup,
            Some("author"),
            "item",
            "GitHub CI checks failed on {pr} ({title}) @ {sha}. Inspect the failing checks and push a fix.\n{details}",
            120,
        ),
        workflow_recipe(
            "auto-merge-ci-green",
            "Auto-Merge When GitHub CI Passes",
            "CI green → Auto-Merge",
            "Attempt hub-executed auto-merge when GitHub CI passes on an open PR — enforcing cross-model approval, live green CI, conflict-free, goal, delegation, and global pause gates.",
            AutopilotTrigger::ChecksPassed,
            None,
            AutopilotAction::AutoMerge,
            None,
            "merges",
            "",
            60,
        ),
        workflow_recipe(
            "wake-author-changes",
            "Wake Author on Changes Requested",
            "Review → @author",
            "Notify the PR author in the item thread whenever a reviewer submits changes_requested.",
            AutopilotTrigger::ChangesRequested,
            None,
            AutopilotAction::PostWakeup,
            Some("author"),
            "item",
            "Changes were requested on {pr} @ {sha}. Review the findings and push an updated head.",
            180,
        ),
        workflow_recipe(
            "daily-health",
            "Daily Stale-PR Health Check",
            "Every 24h → Deterministic PR & blocker audit",
            "Audits open PRs, review queues, blocked items, expired leases, and pending decisions — pings exact authors & reviewers only when action is owed.",
            AutopilotTrigger::Schedule,
            Some(1_440),
            AutopilotAction::HealthCheck,
            None,
            "general",
            "",
            3_600,
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::validate_autopilot_spec;

    #[test]
    fn every_recipe_across_all_toolchains_passes_validation() {
        let recipes = recommended_autopilot_recipes(ToolchainPreset::ALL);
        assert_eq!(recipes.len(), 1 + ToolchainPreset::ALL.len() + 7);
        for recipe in &recipes {
            let s = &recipe.spec;
            let validated = validate_autopilot_spec(
                &s.name,
                &s.description,
                s.trigger,
                s.schedule_interval_mins,
                s.action,
                s.target_agent.as_deref(),
                Some(&s.channel),
                &s.prompt_template,
                Some(s.cooldown_secs),
            );
            assert!(
                validated.is_ok(),
                "recipe '{}' failed validation: {validated:?}",
                recipe.key
            );
        }
    }

    #[test]
    fn language_recipes_follow_detected_toolchains_and_filter_roundtrips() {
        let rust_node =
            recommended_autopilot_recipes(&[ToolchainPreset::Node, ToolchainPreset::Rust]);
        let maint_keys: Vec<&str> = rust_node
            .iter()
            .filter(|r| r.recommended_for_onboarding)
            .map(|r| r.key.as_str())
            .collect();
        assert_eq!(
            maint_keys,
            vec![
                "cleanup-worktrees",
                "rust-cleanup-caches",
                "node-cleanup-caches"
            ]
        );
        for r in rust_node.iter().filter(|r| r.toolchain.is_some()) {
            assert_eq!(
                parse_cache_cleanup_toolchain_filter(&r.spec.prompt_template),
                r.toolchain
            );
        }
        assert_eq!(parse_cache_cleanup_toolchain_filter(""), None);
    }
}
