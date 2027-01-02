//! Deterministic 1:1 projection of Bridge's legacy [`AutopilotRule`]s and
//! [`AutopilotRecipe`]s into first-class typed [`FlowSpec`] definitions.

use std::collections::BTreeMap;

use serde_json::{Value, json};

use super::types::{
    BlockCategory, ConcurrencyPolicy, FLOW_SCHEMA_V1, FlowConcurrencyConfig, FlowLimitsConfig,
    FlowSource, FlowSpec, FlowStepNode, FlowTriggerSpec,
};
use crate::{
    AUTOPILOT_EXTERNAL_REF_PREFIX, AUTOPILOT_WORK_EXTERNAL_REF_PREFIX, AutopilotAction,
    AutopilotRecipe, AutopilotRule, AutopilotTrigger, ToolchainPreset,
    parse_cache_cleanup_toolchain_filter, recommended_autopilot_recipes,
};

/// Projects an existing persisted [`AutopilotRule`] into a typed [`FlowSpec`] with
/// `source: FlowSource::LegacyAutopilot`.
#[must_use]
pub fn autopilot_rule_to_flow_spec(rule: &AutopilotRule) -> FlowSpec {
    let trigger = map_trigger(
        rule.trigger,
        rule.schedule_interval_mins,
        rule.cooldown_secs,
    );
    let step = map_action(
        rule.trigger,
        rule.action,
        &rule.name,
        rule.target_agent.as_deref(),
        &rule.channel,
        &rule.prompt_template,
    );

    FlowSpec {
        schema: FLOW_SCHEMA_V1.to_string(),
        id: format!("autopilot-{}", rule.id),
        version: "1.0.0".to_string(),
        name: rule.name.clone(),
        description: rule.description.clone(),
        project_slug: Some(rule.project_slug.clone()),
        enabled: rule.enabled,
        source: FlowSource::LegacyAutopilot,
        builtin_id: None,
        category: Some(category_for_action(rule.action)),
        toolchain: parse_cache_cleanup_toolchain_filter(&rule.prompt_template),
        tags: vec!["autopilot".to_string(), rule.trigger.as_str().to_string()],
        concurrency: FlowConcurrencyConfig {
            key: format!("autopilot:{}", rule.id),
            policy: ConcurrencyPolicy::SkipIfRunning,
            max_active: 1,
        },
        limits: FlowLimitsConfig {
            cooldown_secs: rule.cooldown_secs,
            ..FlowLimitsConfig::default()
        },
        trigger,
        steps: vec![step],
    }
}

/// Projects a built-in [`AutopilotRecipe`] from `autopilot_recipes.rs` into a first-class
/// built-in [`FlowSpec`] (`source: FlowSource::Builtin`).
#[must_use]
pub fn autopilot_recipe_to_flow_spec(
    recipe: &AutopilotRecipe,
    project_slug: Option<&str>,
) -> FlowSpec {
    let s = &recipe.spec;
    let trigger = map_trigger(s.trigger, s.schedule_interval_mins, s.cooldown_secs);
    let step = map_action(
        s.trigger,
        s.action,
        &s.name,
        s.target_agent.as_deref(),
        &s.channel,
        &s.prompt_template,
    );
    let mut tags = vec!["autopilot".to_string(), "builtin".to_string()];
    if let Some(tc) = recipe.toolchain {
        tags.push(tc.as_str().to_string());
    }

    FlowSpec {
        schema: FLOW_SCHEMA_V1.to_string(),
        id: recipe.key.clone(),
        version: "1.0.0".to_string(),
        name: recipe.label.clone(),
        description: s.description.clone(),
        project_slug: project_slug.map(ToString::to_string),
        enabled: s.enabled,
        source: FlowSource::Builtin,
        builtin_id: Some(recipe.key.clone()),
        category: Some(category_for_action(s.action)),
        toolchain: recipe.toolchain,
        tags,
        concurrency: FlowConcurrencyConfig {
            key: format!("builtin:{}", recipe.key),
            policy: ConcurrencyPolicy::SkipIfRunning,
            max_active: 2,
        },
        limits: FlowLimitsConfig {
            cooldown_secs: s.cooldown_secs,
            ..FlowLimitsConfig::default()
        },
        trigger,
        steps: vec![step],
    }
}

/// Returns typed Built-in [`FlowSpec`] projections for EVERY legacy [`AutopilotRecipe`] across
/// all 5 [`ToolchainPreset`]s (`rust`, `node`, `python`, `swift_ios`, `go`) plus all universal
/// maintenance & workflow recipes (13 total).
#[must_use]
pub fn all_legacy_autopilot_builtin_flows() -> Vec<FlowSpec> {
    recommended_autopilot_recipes(ToolchainPreset::ALL)
        .iter()
        .map(|recipe| autopilot_recipe_to_flow_spec(recipe, None))
        .collect()
}

fn category_for_action(action: AutopilotAction) -> BlockCategory {
    match action {
        AutopilotAction::RunVerify => BlockCategory::Dev,
        AutopilotAction::AutoMerge => BlockCategory::Github,
        AutopilotAction::PostWakeup
        | AutopilotAction::HealthCheck
        | AutopilotAction::CleanupWorktrees
        | AutopilotAction::CleanupCaches => BlockCategory::Bridge,
    }
}

fn map_trigger(
    trigger: AutopilotTrigger,
    schedule_interval_mins: Option<u32>,
    cooldown_secs: u64,
) -> FlowTriggerSpec {
    let mut with = BTreeMap::new();
    with.insert("cooldown_secs".to_string(), json!(cooldown_secs));

    match trigger {
        AutopilotTrigger::PrHeadUpdated => {
            with.insert("events".to_string(), json!(["opened", "synchronize"]));
            with.insert("ignore_drafts".to_string(), Value::Bool(true));
            FlowTriggerSpec {
                use_block: "github.pr_event".to_string(),
                with,
            }
        }
        AutopilotTrigger::ChecksFailed => {
            with.insert("status".to_string(), json!("failed"));
            with.insert("ignore_drafts".to_string(), Value::Bool(true));
            FlowTriggerSpec {
                use_block: "github.ci_status".to_string(),
                with,
            }
        }
        AutopilotTrigger::ChecksPassed => {
            with.insert("status".to_string(), json!("passed"));
            with.insert("ignore_drafts".to_string(), Value::Bool(true));
            FlowTriggerSpec {
                use_block: "github.ci_status".to_string(),
                with,
            }
        }
        AutopilotTrigger::VerificationFailed => {
            with.insert("run_kind".to_string(), json!("verification"));
            with.insert(
                "outcomes".to_string(),
                json!(["failed", "timed_out", "error"]),
            );
            FlowTriggerSpec {
                use_block: "bridge.run_finished".to_string(),
                with,
            }
        }
        AutopilotTrigger::VerificationPassed => {
            with.insert("run_kind".to_string(), json!("verification"));
            with.insert("require_all_suites_passed".to_string(), Value::Bool(true));
            FlowTriggerSpec {
                use_block: "bridge.run_finished".to_string(),
                with,
            }
        }
        AutopilotTrigger::ChangesRequested => {
            with.insert("events".to_string(), json!(["changes_requested"]));
            FlowTriggerSpec {
                use_block: "github.pr_event".to_string(),
                with,
            }
        }
        AutopilotTrigger::Schedule => {
            let mins = schedule_interval_mins.unwrap_or(60);
            with.insert("cron".to_string(), json!(interval_mins_to_cron(mins)));
            with.insert("timezone".to_string(), json!("UTC"));
            with.insert("skip_if_running".to_string(), Value::Bool(true));
            FlowTriggerSpec {
                use_block: "schedule.cron".to_string(),
                with,
            }
        }
    }
}

fn map_action(
    trigger: AutopilotTrigger,
    action: AutopilotAction,
    rule_name: &str,
    target_agent: Option<&str>,
    channel: &str,
    prompt_template: &str,
) -> FlowStepNode {
    let mut with = BTreeMap::new();
    match action {
        AutopilotAction::RunVerify => {
            with.insert("sha".to_string(), json!("{{trigger.pr.head_sha}}"));
            with.insert("suites".to_string(), json!([]));
            FlowStepNode {
                id: "run_verify".to_string(),
                name: "Run Hub Verification Suites".to_string(),
                use_block: "tests.run_suite".to_string(),
                with,
                ..FlowStepNode::default()
            }
        }
        AutopilotAction::PostWakeup => {
            let converted_body = convert_legacy_placeholders(prompt_template);
            let target_channel = if channel.eq_ignore_ascii_case("item") {
                "item:{{trigger.item_id}}".to_string()
            } else {
                channel.to_string()
            };
            with.insert("channel".to_string(), json!(target_channel));
            with.insert(
                "body".to_string(),
                json!(format!("[Autopilot: {rule_name}] {converted_body}")),
            );
            if let Some(target) = target_agent.filter(|t| !t.trim().is_empty()) {
                with.insert("mentions".to_string(), json!([target]));
            }
            with.insert("wake".to_string(), Value::Bool(true));
            let ext_prefix = if matches!(
                trigger,
                AutopilotTrigger::VerificationFailed
                    | AutopilotTrigger::VerificationPassed
                    | AutopilotTrigger::ChecksFailed
                    | AutopilotTrigger::ChecksPassed
                    | AutopilotTrigger::ChangesRequested
            ) {
                AUTOPILOT_WORK_EXTERNAL_REF_PREFIX
            } else {
                AUTOPILOT_EXTERNAL_REF_PREFIX
            };
            with.insert(
                "external_ref".to_string(),
                json!(format!("{ext_prefix}{{{{flow.run_id}}}}")),
            );
            FlowStepNode {
                id: "post_wakeup".to_string(),
                name: "Post System Wakeup".to_string(),
                use_block: "bridge.thread_post".to_string(),
                with,
                ..FlowStepNode::default()
            }
        }
        AutopilotAction::HealthCheck => {
            with.insert("channel".to_string(), json!(channel));
            with.insert("quiet_if_clean".to_string(), Value::Bool(true));
            FlowStepNode {
                id: "health_check".to_string(),
                name: "Deterministic Project Health Audit".to_string(),
                use_block: "bridge.health_check".to_string(),
                with,
                ..FlowStepNode::default()
            }
        }
        AutopilotAction::AutoMerge => {
            with.insert("pr_number".to_string(), json!("{{trigger.pr.number}}"));
            with.insert("item_id".to_string(), json!("{{trigger.item_id}}"));
            FlowStepNode {
                id: "auto_merge".to_string(),
                name: "Gated Hub Auto-Merge".to_string(),
                use_block: "github.merge_pr".to_string(),
                with,
                ..FlowStepNode::default()
            }
        }
        AutopilotAction::CleanupWorktrees => {
            with.insert("channel".to_string(), json!(channel));
            FlowStepNode {
                id: "cleanup_worktrees".to_string(),
                name: "Prune Stale Worktrees".to_string(),
                use_block: "bridge.cleanup_worktrees".to_string(),
                with,
                ..FlowStepNode::default()
            }
        }
        AutopilotAction::CleanupCaches => {
            with.insert("channel".to_string(), json!(channel));
            if let Some(tc) = parse_cache_cleanup_toolchain_filter(prompt_template) {
                with.insert("toolchain".to_string(), json!(tc.as_str()));
            }
            FlowStepNode {
                id: "cleanup_caches".to_string(),
                name: "Sweep Idle Language Caches".to_string(),
                use_block: "bridge.cleanup_caches".to_string(),
                with,
                ..FlowStepNode::default()
            }
        }
    }
}

/// Converts legacy `{pr}`, `{title}`, `{sha}`, `{suite}`, `{agent}`, `{project}`, `{details}`
/// autopilot placeholders into canonical `{{trigger.*}}` / `{{flow.*}}` Magic Variables.
#[must_use]
pub fn convert_legacy_placeholders(template: &str) -> String {
    template
        .replace("{pr}", "#{{trigger.pr.number}}")
        .replace("{title}", "{{trigger.pr.title}}")
        .replace("{sha}", "{{trigger.head_sha}}")
        .replace("{suite}", "{{trigger.suite}}")
        .replace("{agent}", "{{trigger.agent_id}}")
        .replace("{project}", "{{flow.project_slug}}")
        .replace("{details}", "{{trigger.details}}")
}

/// Converts a legacy `schedule_interval_mins` into a standard 5-field cron expression.
#[must_use]
pub fn interval_mins_to_cron(mins: u32) -> String {
    if mins >= 1_440 && mins.is_multiple_of(1_440) {
        let days = mins / 1_440;
        if days == 1 {
            "0 9 * * *".to_string()
        } else {
            format!("0 9 */{days} * *")
        }
    } else if mins >= 60 && mins.is_multiple_of(60) {
        let hours = (mins / 60).clamp(1, 23);
        format!("0 */{hours} * * *")
    } else {
        let clamped = mins.clamp(5, 59);
        format!("*/{clamped} * * * *")
    }
}
