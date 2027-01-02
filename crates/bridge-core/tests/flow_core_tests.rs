//! Comprehensive unit & embedded-catalog validation tests for `bridge_core::flow`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;

use bridge_core::{
    AppendFlowStepEventInput, AutopilotAction, AutopilotRule, AutopilotTrigger,
    BlockExecutionSample, BlockKind, BlockLayer, BlockRuntime, BudgetExceededAction,
    CrystallizeReadiness, CrystallizeVerifyCase, DEFAULT_CRYSTALLIZE_MIN_SAMPLES,
    DiagnosticSeverity, DraftActorKind, DraftBlockPromoteTarget, DryRunMode, FLOW_ACTION_SCHEMA_V1,
    FLOW_PACK_SCHEMA_V1, FLOW_SCHEMA_V1, FLOW_TRIGGER_SCHEMA_V1, FlowBudgetStatus,
    FlowDebugContext, FlowErrorInfo, FlowEvalEnv, FlowFixProposal, FlowFixProposalStatus,
    FlowLastTriggerEvent, FlowLimitsConfig, FlowPack, FlowPackBlock, FlowPatchOp, FlowRecord,
    FlowRegistry, FlowRun, FlowRunState, FlowRunWithEvents, FlowSource, FlowStepEvent,
    FlowStepNode, FlowStepTraceEntry, FlowTestFixture, FlowUsageSummary, HubEvent, SideEffects,
    StepDiffStatus, StepState, ToolchainPreset, all_legacy_autopilot_builtin_flows,
    apply_flow_patch, autopilot_rule_to_flow_spec, collect_referenced_block_ids,
    compare_sample_output, compute_crystallize_match_rate, diff_flow_runs, eval_condition,
    eval_expression, export_flow_pack, extract_crystallized_previous_markdown,
    extract_fix_proposal_markers, extract_secret_refs_from_value, extract_step_refs,
    fixture_outcome_matches, format_canvas_edit_note, format_fix_proposal_marker,
    format_schema_repair_prompt, parse_block_markdown, parse_flow_yaml,
    recommended_autopilot_recipes, redact_json_value, render_block_markdown, render_flow_yaml,
    resolve_template_value, synthesize_crystallized_block_markdown_with_runs,
    validate_block_output, validate_flow_pack, validate_flow_spec,
};
use serde_json::{Value, json};

#[test]
fn embedded_catalog_loads_all_13_triggers_36_actions_and_16_builtin_workflows() {
    let reg = FlowRegistry::load_embedded().expect("embedded flows catalog should load cleanly");
    assert!(
        reg.warnings().is_empty(),
        "unexpected registry warnings: {:?}",
        reg.warnings()
    );

    let triggers = reg.list_blocks(Some(BlockKind::Trigger));
    let actions = reg.list_blocks(Some(BlockKind::Action));
    let workflows = reg.builtin_flows();

    assert_eq!(
        triggers.len(),
        13,
        "expected 13 built-in triggers, got {}: {:?}",
        triggers.len(),
        triggers.iter().map(|t| t.id.as_str()).collect::<Vec<_>>()
    );
    assert_eq!(
        actions.len(),
        36,
        "expected 36 built-in actions, got {}: {:?}",
        actions.len(),
        actions.iter().map(|a| a.id.as_str()).collect::<Vec<_>>()
    );
    assert_eq!(
        workflows.len(),
        16,
        "expected 16 built-in workflows (3 flagship + 13 ported autopilots), got {}: {:?}",
        workflows.len(),
        workflows
            .iter()
            .map(|(w, _)| w.id.as_str())
            .collect::<Vec<_>>()
    );

    // Every trigger & action must round-trip cleanly through render_block_markdown -> parse_block_markdown.
    for block in reg.blocks_map().values() {
        assert_eq!(block.source, BlockLayer::Builtin);
        assert!(
            !block.name.trim().is_empty(),
            "block {} missing name",
            block.id
        );
        let rendered = render_block_markdown(block).expect("render block markdown");
        let reparsed_res = parse_block_markdown(&rendered);
        assert!(
            reparsed_res.is_ok(),
            "round-trip failed for block {}: {:?}",
            block.id,
            reparsed_res.err()
        );
        let reparsed = reparsed_res.unwrap();
        assert_eq!(reparsed.id, block.id);
        assert_eq!(reparsed.kind, block.kind);
        assert_eq!(reparsed.runtime, block.runtime);
        assert_eq!(reparsed.side_effects, block.side_effects);
    }

    // Every embedded built-in workflow must pass static validation with zero Error diagnostics
    // and round-trip cleanly through render_flow_yaml -> parse_flow_yaml.
    for (spec, _yaml) in &workflows {
        assert_eq!(spec.schema, FLOW_SCHEMA_V1);
        assert_eq!(spec.source, FlowSource::Builtin);
        let report = validate_flow_spec(spec, reg.blocks_map());
        let errors: Vec<_> = report
            .diagnostics
            .iter()
            .filter(|d| d.severity == DiagnosticSeverity::Error)
            .collect();
        assert!(
            report.valid && errors.is_empty(),
            "built-in workflow '{}' failed validation: {errors:?}",
            spec.id
        );

        let rendered = render_flow_yaml(spec).expect("render workflow yaml");
        let reparsed_res = parse_flow_yaml(&rendered);
        assert!(
            reparsed_res.is_ok(),
            "round-trip failed for workflow '{}': {:?}",
            spec.id,
            reparsed_res.err()
        );
        let reparsed = reparsed_res.unwrap();
        assert_eq!(reparsed.id, spec.id);
        assert_eq!(reparsed.trigger.use_block, spec.trigger.use_block);
        assert_eq!(reparsed.steps.len(), spec.steps.len());
    }

    // Verify ALL 13 autopilot recipes across every ToolchainPreset are present as built-in Flows!
    for recipe in recommended_autopilot_recipes(ToolchainPreset::ALL) {
        assert!(
            reg.get_builtin_flow(&recipe.key).is_some(),
            "missing ported built-in Flow for autopilot recipe '{}'",
            recipe.key
        );
    }
    for flagship in [
        "pr-guardian",
        "ci-failure-self-healer",
        "nightly-release-digest",
    ] {
        assert!(
            reg.get_builtin_flow(flagship).is_some(),
            "missing flagship built-in Flow '{flagship}'"
        );
    }
}

#[test]
fn magic_variable_expressions_and_predicates_evaluate_deterministically() {
    let mut env = FlowEvalEnv {
        trigger: json!({
            "pr": {
                "number": 142,
                "title": "Add Flows engine",
                "head_sha": "abcdef1234567890abcdef1234567890abcdef12",
                "changed_files": ["crates/bridge-core/src/flow/mod.rs", "README.md"]
            }
        }),
        ..FlowEvalEnv::default()
    };
    env.step_outputs.insert(
        "verify".to_string(),
        json!({ "all_passed": true, "failed_suites": [] }),
    );
    env.step_outputs.insert(
        "review".to_string(),
        json!({
            "max_severity": "high",
            "findings": [
                { "severity": "high", "file_line": "src/lib.rs:10" },
                { "severity": "low", "file_line": "src/lib.rs:42" }
            ]
        }),
    );
    env.vars.insert("retries".to_string(), json!(2));
    env.secrets.insert(
        "SLACK_WEBHOOK".to_string(),
        "https://hooks.example/secret".to_string(),
    );

    // Exact type preservation for single expression vs inline string interpolation.
    let pr_num = resolve_template_value(&json!("{{trigger.pr.number}}"), &env).unwrap();
    assert_eq!(pr_num, json!(142));

    let msg = resolve_template_value(
        &json!("PR #{{trigger.pr.number}}: {{trigger.pr.title}}"),
        &env,
    )
    .unwrap();
    assert_eq!(msg, json!("PR #142: Add Flows engine"));

    let findings =
        resolve_template_value(&json!("{{steps.review.output.findings}}"), &env).unwrap();
    assert!(findings.is_array());
    assert_eq!(findings.as_array().unwrap().len(), 2);

    // Condition predicates: in, &&, ||, !, len(), any(), all(), count(), glob_match().
    assert!(
        eval_condition(
            "steps.review.output.max_severity in ['critical', 'high'] || !steps.verify.output.all_passed",
            &env
        )
        .unwrap()
    );
    assert!(
        eval_condition(
            "{{any(steps.review.output.findings, f => f.severity == 'high') && len(steps.review.output.findings) == 2}}",
            &env
        )
        .unwrap()
    );
    assert_eq!(
        eval_expression(
            "count(steps.review.output.findings, f => f.severity in ['high', 'critical'])",
            &env
        )
        .unwrap(),
        json!(1)
    );
    assert!(eval_condition("glob_match(trigger.pr.changed_files, 'crates/**')", &env).unwrap());
    assert!(!eval_condition("glob_match(trigger.pr.changed_files, 'ios/**')", &env).unwrap());
    assert_eq!(
        eval_expression("vars.retries >= 2", &env).unwrap(),
        json!(true)
    );
    assert_eq!(
        eval_expression("coalesce(vars.missing, 'fallback')", &env).unwrap(),
        json!("fallback")
    );
}

#[test]
fn validator_catches_broken_upstream_refs_and_secret_leaks() {
    let reg = FlowRegistry::load_embedded().unwrap();
    let broken_yaml = r#"
schema: bridge-flow/v1
id: broken-order-test
name: Broken Order Test
trigger:
  use: github.pr_event
  with:
    events: [opened]
steps:
  - id: post_first
    name: Post Before Review
    use: bridge.thread_post
    with:
      channel: reviews
      body: "Findings: {{steps.review_later.output.summary}} token={{secrets.API_TOKEN}}"
  - id: review_later
    name: Review Later
    use: agent.summarize
    with:
      items: "hello"
"#;
    let spec = parse_flow_yaml(broken_yaml).unwrap();
    let report = validate_flow_spec(&spec, reg.blocks_map());
    assert!(!report.valid);
    assert!(
        report
            .diagnostics
            .iter()
            .any(|d| d.code == "E_UNRESOLVED_UPSTREAM_REF"
                && d.step_id.as_deref() == Some("post_first")),
        "expected E_UNRESOLVED_UPSTREAM_REF, got {:?}",
        report.diagnostics
    );
    assert!(
        report
            .diagnostics
            .iter()
            .any(|d| d.code == "E_SECRET_LEAK" && d.field.as_deref() == Some("body")),
        "expected E_SECRET_LEAK, got {:?}",
        report.diagnostics
    );

    let refs = extract_step_refs("{{steps.a.output.x}} + {{steps.b.meta.duration_ms}}", false);
    assert_eq!(refs.len(), 2);
    let secrets = extract_secret_refs_from_value(&json!({ "hdr": "Bearer {{secrets.MY_KEY}}" }));
    assert_eq!(secrets, vec!["MY_KEY".to_string()]);
}

#[test]
fn flow_patch_ops_support_bidirectional_agent_and_manual_canvas_edits() {
    let reg = FlowRegistry::load_embedded().unwrap();
    let (base_spec, _) = reg.get_builtin_flow("pr-guardian").unwrap().clone();

    let custom_block_md = r##"---
schema: bridge-flow-action/v1
id: custom.slack_release_notify
version: 1.0.0
kind: action
name: Slack Release Notify
description: Posts a concise release alert to Slack.
category: custom
icon: send
color: "#38bdf8"
runtime: agentic
handler: null
side_effects: external_write
dry_run:
  mode: simulate
  summary_template: "Would notify Slack channel {{inputs.channel}}"
inputs:
  channel:
    type: string
    required: true
outputs:
  posted:
    type: boolean
---

## Purpose
Send concise release summary.

## Execution Prompt
Summarize and format for Slack.
"##
    .to_string();

    // Turn 1: Agent synthesizes a draft custom block & inserts a step using it.
    let (spec_r2, blocks_r2, sum_r2) = apply_flow_patch(
        &base_spec,
        &[],
        &[
            FlowPatchOp::UpsertDraftBlock {
                block_markdown: custom_block_md,
                promote_target: Some(DraftBlockPromoteTarget::ProjectDb),
            },
            FlowPatchOp::InsertStep {
                step: Box::new(FlowStepNode {
                    id: "slack_ping".to_string(),
                    name: "Ping Slack".to_string(),
                    use_block: "custom.slack_release_notify".to_string(),
                    with: BTreeMap::from([("channel".to_string(), json!("#releases"))]),
                    ..FlowStepNode::default()
                }),
                parent_step_id: None,
                branch: None,
                after_step_id: None,
            },
        ],
        1,
        DraftActorKind::Agent,
        "claude-code",
    )
    .unwrap();
    assert_eq!(sum_r2.from_revision, 1);
    assert_eq!(sum_r2.to_revision, 2);
    assert_eq!(blocks_r2.len(), 1);
    assert_eq!(blocks_r2[0].block_id, "custom.slack_release_notify");
    assert_eq!(blocks_r2[0].definition.schema, FLOW_ACTION_SCHEMA_V1);
    assert!(spec_r2.steps.iter().any(|s| s.id == "slack_ping"));

    // Turn 2: Human manually edits canvas (moves step & updates name) -> emits [Canvas Edit r2 → r3].
    let (spec_r3, _, sum_r3) = apply_flow_patch(
        &spec_r2,
        &blocks_r2,
        &[
            FlowPatchOp::MoveStep {
                step_id: "slack_ping".to_string(),
                target_parent_id: None,
                branch: None,
                after_step_id: Some("fetch_pr".to_string()),
            },
            FlowPatchOp::SetMeta {
                name: Some("PR Guardian + Slack".to_string()),
                description: None,
                concurrency: None,
                limits: None,
                tags: None,
            },
        ],
        2,
        DraftActorKind::Human,
        "zane",
    )
    .unwrap();
    assert_eq!(spec_r3.name, "PR Guardian + Slack");
    assert_eq!(spec_r3.steps[1].id, "slack_ping");
    let sync_note = format_canvas_edit_note(&sum_r3);
    assert!(
        sync_note.starts_with("[Canvas Edit r2 → r3 by @zane]"),
        "unexpected sync note: {sync_note}"
    );
}

#[test]
fn legacy_autopilot_rules_and_recipes_project_cleanly_to_flows() {
    let all_legacy = all_legacy_autopilot_builtin_flows();
    assert_eq!(all_legacy.len(), 13);

    for (trigger, action, sched, prompt) in [
        (
            AutopilotTrigger::PrHeadUpdated,
            AutopilotAction::RunVerify,
            None,
            "",
        ),
        (
            AutopilotTrigger::VerificationFailed,
            AutopilotAction::PostWakeup,
            None,
            "Suite {suite} failed on {pr} @ {sha}",
        ),
        (
            AutopilotTrigger::VerificationPassed,
            AutopilotAction::PostWakeup,
            None,
            "All green on {pr}",
        ),
        (
            AutopilotTrigger::ChecksFailed,
            AutopilotAction::PostWakeup,
            None,
            "CI failed {details}",
        ),
        (
            AutopilotTrigger::ChecksPassed,
            AutopilotAction::AutoMerge,
            None,
            "",
        ),
        (
            AutopilotTrigger::ChangesRequested,
            AutopilotAction::PostWakeup,
            None,
            "Changes on {pr}",
        ),
        (
            AutopilotTrigger::Schedule,
            AutopilotAction::HealthCheck,
            Some(1_440),
            "",
        ),
        (
            AutopilotTrigger::Schedule,
            AutopilotAction::CleanupWorktrees,
            Some(120),
            "",
        ),
        (
            AutopilotTrigger::Schedule,
            AutopilotAction::CleanupCaches,
            Some(120),
            "toolchain=rust",
        ),
    ] {
        let rule = AutopilotRule {
            id: "rule-1".to_string(),
            project_slug: "bridge".to_string(),
            name: format!("Rule {trigger:?}->{action:?}"),
            description: "desc".to_string(),
            enabled: true,
            trigger,
            schedule_interval_mins: sched,
            action,
            target_agent: Some("author".to_string()),
            channel: "reviews".to_string(),
            prompt_template: prompt.to_string(),
            cooldown_secs: 120,
            created_by: "zane".to_string(),
            last_fired_at: None,
            last_fire_summary: None,
            fire_count: 0,
            created_at: "2027-01-01T00:00:00Z".to_string(),
            updated_at: "2027-01-01T00:00:00Z".to_string(),
        };
        let spec = autopilot_rule_to_flow_spec(&rule);
        assert_eq!(spec.source, FlowSource::LegacyAutopilot);
        assert_eq!(spec.steps.len(), 1);
        assert_ne!(spec.trigger.use_block, "");
    }
}

#[test]
#[allow(clippy::too_many_lines)]
fn sealed_blocks_cannot_be_overridden_and_debug_context_redacts_secrets() {
    let mut reg = FlowRegistry::load_embedded().unwrap();
    let gate = reg.get_block("logic.approval_gate").unwrap().clone();
    let mut spoofed = gate.clone();
    spoofed.source = BlockLayer::ProjectDb;
    spoofed.name = "Bypassed Gate".to_string();
    if gate.sealed {
        reg.register_block(spoofed);
        assert_eq!(
            reg.get_block("logic.approval_gate").unwrap().name,
            gate.name
        );
    }

    // Secret redaction in JSON values and FlowDebugContext prompt.
    let mut redacted_keys = Vec::new();
    let clean = redact_json_value(
        &json!({
            "webhook_secret": "super-secret-val",
            "note": "Authorization: Bearer ghp_1234567890abcdefghij1234567890abcd"
        }),
        &mut redacted_keys,
    );
    assert_eq!(clean["webhook_secret"], Value::String("***".to_string()));
    assert!(!clean["note"].as_str().unwrap().contains("ghp_1234567890"));
    assert_ne!(redacted_keys, Vec::<String>::new());

    let ctx = FlowDebugContext {
        run: FlowRun {
            id: "frun-999".to_string(),
            flow_id: "ci-failure-self-healer".to_string(),
            project_slug: "bridge".to_string(),
            status: FlowRunState::Failed,
            is_dry_run: false,
            trigger_event_id: Some("ci:1".to_string()),
            trigger_payload: json!({ "pr_number": 412 }),
            mutation_plan: Vec::new(),
            started_at: "2027-01-01T00:00:00Z".to_string(),
            finished_at: Some("2027-01-01T00:01:00Z".to_string()),
            duration_ms: Some(60_000),
            total_tokens: 1200,
            cost_usd: 0.02,
            failed_step_id: Some("fix_agent".to_string()),
            error: Some(FlowErrorInfo {
                code: "blast_radius_exceeded".to_string(),
                message: "token ghp_1234567890abcdefghij1234567890abcd leaked".to_string(),
                step_id: Some("fix_agent".to_string()),
                retryable: false,
                details: None,
            }),
            parent_run_id: None,
            forked_from_step_id: None,
            debug_thread_id: None,
            approval_id: None,
            started_by: "bridge".to_string(),
        },
        flow_name: "CI Failure Self-Healer".to_string(),
        flow_spec_yaml: "schema: bridge-flow/v1\nid: ci-failure-self-healer\n".to_string(),
        failed_step_id: "fix_agent".to_string(),
        failed_step_spec: None,
        failed_block_id: Some("agent.implement_fix".to_string()),
        failed_block_markdown: None,
        failed_event: Some(FlowStepEvent {
            id: "evt-1".to_string(),
            run_id: "frun-999".to_string(),
            seq: 4,
            step_id: "fix_agent".to_string(),
            block_id: "agent.implement_fix".to_string(),
            state: StepState::Failed,
            attempt: 1,
            raw_inputs: Some(json!({ "max_files_touched": 6 })),
            resolved_inputs: Some(json!({ "max_files_touched": 6 })),
            output: None,
            trace: Some(json!({ "exit": 1 })),
            error: None,
            redacted_secrets: vec!["webhook_secret".to_string()],
            duration_ms: Some(4000),
            tokens_used: 1200,
            cost_usd: 0.02,
            child_run_id: None,
            created_at: "2027-01-01T00:01:00Z".to_string(),
        }),
        upstream_outputs: BTreeMap::from([(
            "triage".to_string(),
            json!({ "classification": "regression" }),
        )]),
        all_events: Vec::new(),
        redacted_secrets_count: 1,
    };
    let prompt = ctx.format_diagnostic_prompt(Some("claude-code"));
    assert!(prompt.starts_with("@claude-code"));
    assert!(prompt.contains("frun-999"));
    assert!(prompt.contains("fix_agent"));
    assert!(!prompt.contains("ghp_1234567890"));

    // Verify HubEvent::Flow* event_name & project_slug routing.
    let ev = HubEvent::FlowRunUpdated(ctx.run);
    assert_eq!(ev.event_name(), "flow_run_updated");
    assert_eq!(ev.project_slug(), Some("bridge"));

    let trig_md = format!(
        "---\nschema: {FLOW_TRIGGER_SCHEMA_V1}\nid: custom.ping\nversion: 1.0.0\nkind: trigger\nname: Ping\ndescription: Ping trigger\ncategory: custom\nruntime: deterministic\nhandler: builtin://ping\nside_effects: none\ndry_run:\n  mode: execute_readonly\n  summary_template: \"Ping\"\ninputs: {{}}\noutputs:\n  ok:\n    type: boolean\n---\n\n## Purpose\nPing.\n"
    );
    let parsed_trig = parse_block_markdown(&trig_md).unwrap();
    assert_eq!(parsed_trig.id, "custom.ping");
    assert_eq!(parsed_trig.kind, BlockKind::Trigger);
    assert_eq!(parsed_trig.dry_run.mode, DryRunMode::ExecuteReadonly);
    assert_eq!(parsed_trig.side_effects, SideEffects::None);

    let dummy_rec = FlowRecord {
        id: "f1".to_string(),
        project_slug: "bridge".to_string(),
        name: "F1".to_string(),
        description: String::new(),
        spec_yaml: String::new(),
        spec: reg.get_builtin_flow("pr-guardian").unwrap().0.clone(),
        source: FlowSource::User,
        builtin_id: None,
        enabled: true,
        trigger_kind: "github.pr_event".to_string(),
        created_by: "zane".to_string(),
        last_run_id: None,
        last_run_state: None,
        last_run_at: None,
        run_count: 0,
        usage: None,
        created_at: "2027-01-01T00:00:00Z".to_string(),
        updated_at: "2027-01-01T00:00:00Z".to_string(),
    };
    let ev_flow = HubEvent::FlowUpdated(dummy_rec);
    assert_eq!(ev_flow.event_name(), "flow_updated");
    assert_eq!(ev_flow.project_slug(), Some("bridge"));
}

#[test]
fn budget_policy_usage_summary_and_trace_event_routing() {
    let limits = FlowLimitsConfig {
        max_runs_per_day: Some(10),
        max_daily_cost_usd: Some(5.0),
        cooldown_secs: 120,
        on_budget_exceeded: BudgetExceededAction::Pause,
        ..FlowLimitsConfig::default()
    };
    let policy = limits.budget_policy();
    assert_eq!(policy.max_runs_per_day, Some(10));
    assert_eq!(policy.max_daily_cost_usd, Some(5.0));
    assert_eq!(policy.cooldown_secs, Some(120));
    assert_eq!(policy.on_budget_exceeded, BudgetExceededAction::Pause);

    let ok = FlowUsageSummary::compute(3, 1.0, None, 0, &limits);
    assert_eq!(ok.budget_status, FlowBudgetStatus::Ok);

    let warn_runs = FlowUsageSummary::compute(8, 1.0, None, 30, &limits);
    assert_eq!(warn_runs.budget_status, FlowBudgetStatus::Warning);
    assert_eq!(warn_runs.cooldown_remaining_secs, 30);

    let warn_cost = FlowUsageSummary::compute(2, 4.1, None, 0, &limits);
    assert_eq!(warn_cost.budget_status, FlowBudgetStatus::Warning);

    let exceeded_runs = FlowUsageSummary::compute(10, 0.5, None, 0, &limits);
    assert_eq!(exceeded_runs.budget_status, FlowBudgetStatus::Exceeded);

    let exceeded_cost = FlowUsageSummary::compute(1, 5.25, None, 0, &limits);
    assert_eq!(exceeded_cost.budget_status, FlowBudgetStatus::Exceeded);

    // Last real trigger event & live trace entry serde + HubEvent routing.
    let last_ev = FlowLastTriggerEvent {
        run_id: "frun-100".to_string(),
        flow_id: "pr-guardian".to_string(),
        trigger_id: "github.pr_event".to_string(),
        fired_at: "2027-01-01T12:00:00Z".to_string(),
        payload: json!({ "pr": { "number": 412 } }),
    };
    let last_ev_rt: FlowLastTriggerEvent =
        serde_json::from_value(serde_json::to_value(&last_ev).unwrap()).unwrap();
    assert_eq!(last_ev_rt, last_ev);

    let trace_entry = FlowStepTraceEntry {
        kind: "schema_retry".to_string(),
        timestamp: "2027-01-01T12:00:05Z".to_string(),
        summary: "Auto-retrying structured output after schema_violation".to_string(),
        detail: Some(json!({ "violations": 1 })),
        attempt: Some(2),
    };
    let hub_ev = HubEvent::FlowStepTraceAppended {
        project_slug: "bridge".to_string(),
        flow_id: "pr-guardian".to_string(),
        run_id: "frun-100".to_string(),
        step_id: "review".to_string(),
        entry: serde_json::to_value(&trace_entry).unwrap(),
    };
    assert_eq!(hub_ev.event_name(), "flow_step_trace_appended");
    assert_eq!(hub_ev.project_slug(), Some("bridge"));
}

#[test]
fn output_schema_validation_and_repair_prompt_enforce_block_contracts() {
    let reg = FlowRegistry::load_embedded().unwrap();
    let review_block = reg.get_block("agent.review_diff").unwrap();

    // Valid output passes cleanly.
    let valid_output = json!({
        "verdict": "changes_requested",
        "summary": "Found one high-severity issue.",
        "findings": [
            {
                "severity": "high",
                "file_line": "crates/bridge-server/src/routes/flows.rs:42",
                "summary": "Missing RBAC check on draft route."
            }
        ],
        "max_severity": "high",
        "risk_score": 74,
        "reviewer_model": "claude-sonnet-4"
    });
    assert_eq!(validate_block_output(review_block, &valid_output), Ok(()));

    // Invalid output catches missing keys, bad enum, wrong scalar type, and bad ReviewFinding.
    let invalid_output = json!({
        "verdict": "looks_good",
        "summary": "Token ghp_1234567890abcdefghij1234567890abcd leaked",
        "findings": [{ "severity": "mega", "file_line": "x.rs:1" }],
        "max_severity": "high",
        "risk_score": "not_an_int"
    });
    let errs = validate_block_output(review_block, &invalid_output).unwrap_err();
    assert!(errs.iter().any(|e| e.contains("verdict")));
    assert!(errs.iter().any(|e| e.contains("risk_score")));
    assert!(errs.iter().any(|e| e.contains("reviewer_model")));
    assert!(errs.iter().any(|e| e.contains("findings[0]")));

    let repair_prompt = format_schema_repair_prompt(review_block, &invalid_output, &errs);
    assert!(repair_prompt.contains("schema_violation"));
    assert!(repair_prompt.contains("agent.review_diff"));
    assert!(repair_prompt.contains("reviewer_model"));
    assert!(!repair_prompt.contains("ghp_1234567890"));
}

#[test]
fn fix_proposal_markers_redact_secrets_escape_html_comments_and_round_trip() {
    let proposal = FlowFixProposal {
        id: "fprop-101".to_string(),
        project_slug: "bridge".to_string(),
        flow_id: "ci-failure-self-healer".to_string(),
        run_id: "frun-999".to_string(),
        thread_id: Some("thr-debug-1".to_string()),
        failed_step_id: Some("fix_agent".to_string()),
        title: "Raise blast radius & guard -> lockfiles --> safe".to_string(),
        diagnosis: "Token ghp_1234567890abcdefghij1234567890abcd leaked; raise max_files_touched from 6 --> 12."
            .to_string(),
        ops: vec![FlowPatchOp::UpdateStep {
            step_id: "fix_agent".to_string(),
            name: None,
            inputs: Some(BTreeMap::from([("max_files_touched".to_string(), json!(12))])),
            retry_policy: None,
            dry_run_override: None,
            when: None,
        }],
        status: FlowFixProposalStatus::Proposed,
        dry_run_id: None,
        dry_run_summary: None,
        applied_run_id: None,
        created_by: "claude-code".to_string(),
        created_at: "2027-01-02T01:00:00Z".to_string(),
        updated_at: "2027-01-02T01:00:00Z".to_string(),
    };

    let marker = format_fix_proposal_marker(&proposal);
    assert!(marker.starts_with("<!-- bridge-flow-proposal:"));
    assert!(marker.ends_with(" -->"));
    // Embedded `-->` must be escaped so the comment never closes prematurely.
    let inner = &marker["<!-- bridge-flow-proposal:".len()..marker.len() - " -->".len()];
    assert!(!inner.contains("-->"));
    // Secrets must never appear in the emitted marker.
    assert!(!marker.contains("ghp_1234567890"));

    let body = format!("Root cause found!\n\n{marker}\n\nTap Dry Run Fix below.");
    let extracted = extract_fix_proposal_markers(&body);
    assert_eq!(extracted.len(), 1);
    assert_eq!(extracted[0].id, "fprop-101");
    assert_eq!(extracted[0].status, FlowFixProposalStatus::Proposed);
    assert_eq!(extracted[0].ops.len(), 1);
    assert!(extracted[0].title.contains("-->"));

    let hub_ev = HubEvent::FlowFixProposalUpdated(proposal);
    assert_eq!(hub_ev.event_name(), "flow_proposal_updated");
    assert_eq!(hub_ev.project_slug(), Some("bridge"));
}

#[test]
#[allow(clippy::too_many_lines)]
fn crystallize_readiness_output_comparison_and_lossless_rollback_work() {
    let custom_agentic_md = r##"---
schema: bridge-flow-action/v1
id: custom.classify_changelog
version: 1.0.0
kind: action
name: Classify Changelog
description: Categorizes PR titles into changelog buckets.
category: custom
icon: tag
color: "#38bdf8"
runtime: agentic
handler: null
side_effects: read_only
dry_run:
  mode: execute_readonly
  summary_template: "Classify {{inputs.title}}"
inputs:
  title:
    type: string
    required: true
outputs:
  bucket:
    type: string
  score:
    type: number
---

## Purpose
Classify pull request titles into release changelog buckets.

## Execution Prompt
Inspect {{inputs.title}} and return `{ "bucket": "feat" | "fix" | "chore", "score": 1 }`.
"##;

    let original = parse_block_markdown(custom_agentic_md).unwrap();
    let samples = vec![
        BlockExecutionSample {
            run_id: "frun-1".to_string(),
            step_id: "classify".to_string(),
            resolved_inputs: json!({ "title": "feat: add flows" }),
            output: json!({ "bucket": "feat", "score": 1 }),
            duration_ms: Some(1200),
            tokens_used: 450,
            cost_usd: 0.009,
            created_at: "2027-01-01T00:00:00Z".to_string(),
        },
        BlockExecutionSample {
            run_id: "frun-2".to_string(),
            step_id: "classify".to_string(),
            resolved_inputs: json!({ "title": "fix: clippy" }),
            output: json!({ "bucket": "fix", "score": 2 }),
            duration_ms: Some(1500),
            tokens_used: 500,
            cost_usd: 0.012,
            created_at: "2027-01-01T01:00:00Z".to_string(),
        },
        BlockExecutionSample {
            run_id: "frun-3".to_string(),
            step_id: "classify".to_string(),
            resolved_inputs: json!({ "title": "chore: deps" }),
            output: json!({ "bucket": "chore", "score": 3 }),
            duration_ms: Some(900),
            tokens_used: 380,
            cost_usd: 0.009,
            created_at: "2027-01-01T02:00:00Z".to_string(),
        },
    ];

    let not_ready =
        CrystallizeReadiness::compute(&original, &samples[..2], DEFAULT_CRYSTALLIZE_MIN_SAMPLES);
    assert!(!not_ready.eligible);
    assert_eq!(not_ready.sample_count, 2);

    let ready = CrystallizeReadiness::compute(&original, &samples, DEFAULT_CRYSTALLIZE_MIN_SAMPLES);
    assert!(ready.eligible);
    assert!(!ready.already_crystallized);
    assert_eq!(ready.avg_duration_ms, 1200);
    assert!((ready.avg_cost_usd - 0.01).abs() < 1e-6);

    // Output comparison: numeric equivalence (1 == 1.0) matches; mismatched field reports path.
    assert_eq!(
        compare_sample_output(
            &json!({ "bucket": "feat", "score": 1 }),
            &json!({ "bucket": "feat", "score": 1.0 })
        ),
        (true, None)
    );
    let (matched, diff) = compare_sample_output(
        &json!({ "bucket": "feat", "score": 1 }),
        &json!({ "bucket": "fix", "score": 1, "extra": true }),
    );
    assert!(!matched);
    let diff_text = diff.unwrap();
    assert!(diff_text.contains("$.bucket"));
    assert!(diff_text.contains("$.extra"));

    let cases = vec![
        CrystallizeVerifyCase {
            run_id: "frun-1".to_string(),
            matched: true,
            expected_output: json!({ "bucket": "feat" }),
            actual_output: json!({ "bucket": "feat" }),
            diff_summary: None,
        },
        CrystallizeVerifyCase {
            run_id: "frun-2".to_string(),
            matched: false,
            expected_output: json!({ "bucket": "fix" }),
            actual_output: json!({ "bucket": "chore" }),
            diff_summary: Some("$.bucket mismatch".to_string()),
        },
    ];
    assert!((compute_crystallize_match_rate(&cases) - 0.5).abs() < 1e-9);

    let crystallized_md = synthesize_crystallized_block_markdown_with_runs(
        &original,
        "builtin://transform.changelog_bucket",
        samples.len(),
        &[
            "frun-1".to_string(),
            "frun-2".to_string(),
            "frun-3".to_string(),
        ],
    )
    .unwrap();
    let promoted = parse_block_markdown(&crystallized_md).unwrap();
    assert_eq!(promoted.runtime, BlockRuntime::Deterministic);
    assert_eq!(
        promoted.handler.as_deref(),
        Some("builtin://transform.changelog_bucket")
    );
    assert_eq!(promoted.version, "1.1.0");
    assert!(promoted.model_policy.is_none());
    let prov = promoted.crystallized_from.as_ref().unwrap();
    assert_eq!(prov.id, "custom.classify_changelog");
    assert_eq!(prov.version, "1.0.0");
    assert_eq!(prov.golden_run_ids.len(), 3);

    // Lossless rollback restores exact original agentic block definition.
    let restored_md = extract_crystallized_previous_markdown(&crystallized_md).unwrap();
    let restored = parse_block_markdown(&restored_md).unwrap();
    assert_eq!(restored.runtime, BlockRuntime::Agentic);
    assert_eq!(restored.version, "1.0.0");
    assert!(restored.crystallized_from.is_none());

    // Sealed built-ins cannot be crystallized.
    let reg = FlowRegistry::load_embedded().unwrap();
    let gate = reg.get_block("logic.approval_gate").unwrap();
    if gate.sealed {
        assert!(
            synthesize_crystallized_block_markdown_with_runs(gate, "builtin://noop", 3, &[])
                .is_err()
        );
    }
}

#[test]
#[allow(clippy::too_many_lines)]
fn run_diff_engine_and_test_fixtures_detect_divergence_and_deltas() {
    assert!(fixture_outcome_matches(
        FlowRunState::Succeeded,
        FlowRunState::Simulated,
        true
    ));
    assert!(!fixture_outcome_matches(
        FlowRunState::Succeeded,
        FlowRunState::Simulated,
        false
    ));
    assert!(!fixture_outcome_matches(
        FlowRunState::Succeeded,
        FlowRunState::Failed,
        true
    ));

    let fixture = FlowTestFixture {
        id: "ffix-1".to_string(),
        project_slug: "bridge".to_string(),
        flow_id: "pr-guardian".to_string(),
        name: "PR #412".to_string(),
        description: "Regression fixture".to_string(),
        source_run_id: Some("frun-base".to_string()),
        trigger_id: "github.pr_event".to_string(),
        trigger_payload: json!({ "pr": { "number": 412 } }),
        expected_status: FlowRunState::Succeeded,
        created_by: "zane".to_string(),
        created_at: "2027-01-02T00:00:00Z".to_string(),
    };
    let fixture_rt: FlowTestFixture =
        serde_json::from_value(serde_json::to_value(&fixture).unwrap()).unwrap();
    assert_eq!(fixture_rt, fixture);

    let make_run = |id: &str, status: FlowRunState, dur: u64, tok: u64, cost: f64| FlowRun {
        id: id.to_string(),
        flow_id: "pr-guardian".to_string(),
        project_slug: "bridge".to_string(),
        status,
        is_dry_run: false,
        trigger_event_id: None,
        trigger_payload: json!({}),
        mutation_plan: Vec::new(),
        started_at: "2027-01-02T00:00:00Z".to_string(),
        finished_at: Some("2027-01-02T00:00:05Z".to_string()),
        duration_ms: Some(dur),
        total_tokens: tok,
        cost_usd: cost,
        failed_step_id: None,
        error: None,
        parent_run_id: None,
        forked_from_step_id: None,
        debug_thread_id: None,
        approval_id: None,
        started_by: "zane".to_string(),
    };
    let make_ev = |run_id: &str,
                   seq: i64,
                   step_id: &str,
                   block_id: &str,
                   state: StepState,
                   dur: u64,
                   output: Value,
                   child: Option<&str>| FlowStepEvent {
        id: format!("ev-{run_id}-{seq}"),
        run_id: run_id.to_string(),
        seq,
        step_id: step_id.to_string(),
        block_id: block_id.to_string(),
        state,
        attempt: 1,
        raw_inputs: None,
        resolved_inputs: None,
        output: Some(output),
        trace: None,
        error: None,
        redacted_secrets: Vec::new(),
        duration_ms: Some(dur),
        tokens_used: 100,
        cost_usd: 0.01,
        child_run_id: child.map(ToOwned::to_owned),
        created_at: "2027-01-02T00:00:01Z".to_string(),
    };

    let base = FlowRunWithEvents {
        run: make_run("frun-base", FlowRunState::Failed, 2000, 500, 0.05),
        events: vec![
            make_ev(
                "frun-base",
                1,
                "fetch_pr",
                "github.fetch_pr",
                StepState::Succeeded,
                300,
                json!({ "number": 412 }),
                None,
            ),
            make_ev(
                "frun-base",
                2,
                "review",
                "agent.review_diff",
                StepState::Succeeded,
                1200,
                json!({ "verdict": "changes_requested", "risk_score": 80 }),
                None,
            ),
            make_ev(
                "frun-base",
                3,
                "gate_check",
                "logic.if_else",
                StepState::Succeeded,
                10,
                json!({ "branch": "then" }),
                None,
            ),
            make_ev(
                "frun-base",
                4,
                "old_only",
                "bridge.notify",
                StepState::Failed,
                40,
                json!({ "ok": false }),
                None,
            ),
        ],
    };

    let target = FlowRunWithEvents {
        run: make_run("frun-target", FlowRunState::Succeeded, 1600, 420, 0.03),
        events: vec![
            make_ev(
                "frun-target",
                1,
                "fetch_pr",
                "github.fetch_pr",
                StepState::Succeeded,
                280,
                json!({ "number": 412 }),
                None,
            ),
            make_ev(
                "frun-target",
                2,
                "review",
                "agent.review_diff",
                StepState::Succeeded,
                1000,
                json!({ "verdict": "approve", "risk_score": 15 }),
                None,
            ),
            make_ev(
                "frun-target",
                3,
                "gate_check",
                "logic.if_else",
                StepState::Succeeded,
                12,
                json!({ "branch": "else" }),
                None,
            ),
            make_ev(
                "frun-target",
                4,
                "call_sub",
                "logic.call_flow",
                StepState::Succeeded,
                250,
                json!({ "status": "succeeded" }),
                Some("frun-child-1"),
            ),
        ],
    };

    let diff = diff_flow_runs(&base, &target);
    assert_eq!(diff.base_run_id, "frun-base");
    assert_eq!(diff.target_run_id, "frun-target");
    assert_eq!(diff.base_run.id, "frun-base");
    assert_eq!(diff.target_run.id, "frun-target");
    assert!(diff.status_changed);
    assert_eq!(diff.duration_delta_ms, -400);
    assert_eq!(diff.tokens_delta, -80);
    assert!((diff.cost_delta_usd - (-0.02)).abs() < 1e-9);
    assert_eq!(diff.diverged_at_step_id.as_deref(), Some("gate_check"));
    assert_eq!(diff.unchanged_count, 1);
    assert_eq!(diff.changed_count, 4);

    let step_status = |id: &str| {
        diff.steps
            .iter()
            .find(|s| s.step_id == id)
            .map(|s| s.status)
    };
    assert_eq!(step_status("fetch_pr"), Some(StepDiffStatus::Unchanged));
    assert_eq!(step_status("review"), Some(StepDiffStatus::OutputChanged));
    assert_eq!(
        step_status("gate_check"),
        Some(StepDiffStatus::BranchDiverged)
    );
    assert_eq!(step_status("old_only"), Some(StepDiffStatus::Removed));
    assert_eq!(step_status("call_sub"), Some(StepDiffStatus::Added));

    let review_diff = diff.steps.iter().find(|s| s.step_id == "review").unwrap();
    assert!(review_diff.changed_paths.contains(&"verdict".to_string()));
    assert!(
        review_diff
            .changed_paths
            .contains(&"risk_score".to_string())
    );
    assert!(review_diff.summary.is_some());
    assert_eq!(
        target.events[3].child_run_id.as_deref(),
        Some("frun-child-1")
    );
    let append_input = AppendFlowStepEventInput {
        run_id: "frun-target".to_string(),
        step_id: "call_sub".to_string(),
        block_id: "logic.call_flow".to_string(),
        state: StepState::Succeeded,
        child_run_id: Some("frun-child-1".to_string()),
        ..AppendFlowStepEventInput::default()
    };
    assert_eq!(append_input.child_run_id.as_deref(), Some("frun-child-1"));
}

#[test]
fn shareable_flow_pack_exports_custom_blocks_redacts_secrets_and_blocks_sealed_overrides() {
    let mut reg = FlowRegistry::load_embedded().unwrap();
    let custom_block_md = r##"---
schema: bridge-flow-action/v1
id: custom.release_note_lint
version: 1.0.0
kind: action
name: Release Note Lint
description: Checks release notes formatting.
category: custom
icon: check-circle
color: "#38bdf8"
runtime: deterministic
handler: builtin://noop
side_effects: read_only
dry_run:
  mode: execute_readonly
  summary_template: "Lint release notes"
inputs:
  text:
    type: string
    required: true
outputs:
  valid:
    type: boolean
---

## Purpose
Ensure release notes follow Keep a Changelog conventions (never include ghp_1234567890abcdefghij1234567890abcd).
"##;
    let mut custom_def = parse_block_markdown(custom_block_md).unwrap();
    custom_def.source = BlockLayer::ProjectDb;
    reg.register_block(custom_def);

    let flow_yaml = r#"
schema: bridge-flow/v1
id: release-lint-pack
name: Release Lint Pack
description: Runs custom lint inside a branch
trigger:
  use: manual.run
steps:
  - id: check_branch
    name: Check Branch
    use: logic.if_else
    with:
      condition: "true"
    branches:
      then:
        - id: lint_notes
          name: Lint Notes
          use: custom.release_note_lint
          with:
            text: "v1.0.0 notes"
"#;
    let spec = parse_flow_yaml(flow_yaml).unwrap();
    let referenced = collect_referenced_block_ids(&spec);
    assert!(referenced.contains("manual.run"));
    assert!(referenced.contains("logic.if_else"));
    assert!(referenced.contains("custom.release_note_lint"));

    let pack = export_flow_pack(&spec, None, &reg).unwrap();
    assert_eq!(pack.schema, FLOW_PACK_SCHEMA_V1);
    assert_eq!(pack.flow_id, "release-lint-pack");
    // Only non-builtin custom blocks should be bundled.
    assert_eq!(pack.custom_blocks.len(), 1);
    assert_eq!(pack.custom_blocks[0].id, "custom.release_note_lint");
    assert!(!pack.custom_blocks[0].markdown.contains("ghp_1234567890"));

    // Validate against a clean base registry (without the custom block pre-installed).
    let clean_reg = FlowRegistry::load_embedded().unwrap();
    let validated = validate_flow_pack(&pack, &clean_reg).unwrap();
    assert_eq!(validated.spec.id, "release-lint-pack");
    assert_eq!(validated.blocks.len(), 1);
    assert_eq!(validated.blocks[0].id, "custom.release_note_lint");

    // Attempting to smuggle an override of a sealed built-in block must fail cleanly.
    let gate = clean_reg.get_block("logic.approval_gate").unwrap();
    if gate.sealed {
        let mut spoofed_pack = pack.clone();
        spoofed_pack.custom_blocks.push(FlowPackBlock {
            id: "logic.approval_gate".to_string(),
            kind: BlockKind::Action,
            version: "9.9.9".to_string(),
            markdown: gate.markdown.clone(),
        });
        let err = validate_flow_pack(&spoofed_pack, &clean_reg).unwrap_err();
        assert!(err.to_string().contains("sealed"));
    }

    // Wrong schema is rejected.
    let bad_schema = FlowPack {
        schema: "bridge-flow-pack/v99".to_string(),
        ..pack
    };
    assert!(validate_flow_pack(&bad_schema, &clean_reg).is_err());
}

#[test]
fn bridge_goal_event_trigger_and_hub_event_contract() {
    let reg = FlowRegistry::load_embedded().unwrap();
    let trigger = reg
        .get_block("bridge.goal_event")
        .expect("bridge.goal_event trigger must be embedded");
    assert_eq!(trigger.kind, BlockKind::Trigger);
    assert!(trigger.sealed);
    assert!(trigger.inputs.contains_key("event_kind"));
    assert!(trigger.inputs.contains_key("goal_id"));
    for port in ["project_slug", "goal_id", "event_kind", "payload"] {
        assert!(
            trigger.outputs.contains_key(port),
            "bridge.goal_event missing output port '{port}'"
        );
    }

    // Dry-run mock_output satisfies the block's own declared output schema.
    let mock_out = trigger
        .dry_run
        .mock_output
        .as_ref()
        .expect("bridge.goal_event dry_run.mock_output");
    assert_eq!(validate_block_output(trigger, mock_out), Ok(()));

    // A flow using bridge.goal_event passes static validation with zero errors.
    let yaml = r#"
schema: bridge-flow/v1
id: goal-meeting-digest
name: Goal Meeting Digest
trigger:
  use: bridge.goal_event
  with:
    event_kind: meeting_completed
steps:
  - id: notify
    name: Post update
    use: bridge.thread_post
    with:
      channel: general
      body: "Goal {{trigger.goal_id}} emitted {{trigger.event_kind}}"
"#;
    let spec = parse_flow_yaml(yaml).expect("parse bridge.goal_event flow");
    let report = validate_flow_spec(&spec, reg.blocks_map());
    assert!(
        report.valid,
        "bridge.goal_event flow failed validation: {:?}",
        report.diagnostics
    );

    // HubEvent::GoalEvent exposes canonical event_name and project_slug.
    let ev = HubEvent::GoalEvent {
        project_slug: "project-alpha".to_string(),
        goal_id: "goal-0001".to_string(),
        event_kind: "pr_merged".to_string(),
        payload: json!({ "pr_number": 42 }),
    };
    assert_eq!(ev.event_name(), "goal_event");
    assert_eq!(ev.project_slug(), Some("project-alpha"));
}
