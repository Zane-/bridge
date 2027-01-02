//! Strongly-typed agentic state-machine Workflows ("Bridge Flows"):
//! IR types, zero-dependency YAML+Markdown parser/serializer, Magic Variable expression engine,
//! compile-time validator, unified [`FlowPatchOp`] conversational/manual drafting protocol,
//! layered embedded [`FlowRegistry`], and 1:1 legacy Autopilot projections.

pub mod expr;
pub mod legacy;
pub mod parser;
pub mod patch;
pub mod registry;
pub mod schema;
pub mod types;

pub use expr::{
    FlowEvalEnv, TemplateStepRef, eval_condition, eval_expression, extract_secret_refs_from_value,
    extract_step_refs, extract_template_expressions, is_truthy, resolve_template_string,
    resolve_template_value, simple_glob_match, validate_flow_spec,
};
pub use legacy::{
    all_legacy_autopilot_builtin_flows, autopilot_recipe_to_flow_spec, autopilot_rule_to_flow_spec,
    convert_legacy_placeholders, interval_mins_to_cron,
};
pub use parser::{
    parse_block_markdown, parse_flow_yaml, parse_markdown_sections, parse_yaml_to_json,
    render_block_markdown, render_flow_yaml, split_frontmatter, validate_block_id,
};
pub use patch::{FlowPatchOp, apply_flow_patch, find_step, format_canvas_edit_note};
pub use registry::FlowRegistry;
pub use schema::{format_schema_repair_prompt, validate_block_output};
pub use types::{
    AppendFlowStepEventInput, BlockCategory, BlockKind, BlockLayer, BlockMarkdownSections,
    BlockRuntime, BudgetExceededAction, ConcurrencyPolicy, CreateFlowDraftInput,
    CreateFlowRunInput, CrystallizedProvenance, DEFAULT_FLOW_COOLDOWN_SECS,
    DEFAULT_FLOW_MAX_ACTIVE, DEFAULT_MAX_DURATION_SECS, DEFAULT_MAX_STEPS_EXECUTED,
    DEFAULT_MAX_SUBFLOW_DEPTH, DiagnosticSeverity, DraftActorKind, DraftBlockEntry,
    DraftBlockPromoteTarget, DryRunConfig, DryRunMode, FLOW_ACTION_SCHEMA_V1,
    FLOW_DEBUG_EXTERNAL_REF_PREFIX, FLOW_DRAFT_EDIT_EXTERNAL_REF_PREFIX, FLOW_EXTERNAL_REF_PREFIX,
    FLOW_SCHEMA_V1, FLOW_TRIGGER_SCHEMA_V1, FlowBlockDefinition, FlowBudgetPolicy,
    FlowBudgetStatus, FlowConcurrencyConfig, FlowDebugContext, FlowDraft, FlowDraftPatchSummary,
    FlowDraftStatus, FlowErrorInfo, FlowLastTriggerEvent, FlowLimits, FlowLimitsConfig,
    FlowListFilter, FlowModelPolicy, FlowNeedsYouCounts, FlowPortSpec, FlowRecord, FlowRetryPolicy,
    FlowRun, FlowRunFilter, FlowRunState, FlowRunWithEvents, FlowSource, FlowSpec, FlowStepEvent,
    FlowStepNode, FlowStepTraceEntry, FlowTriggerSpec, FlowTriggerState, FlowUsageSummary,
    FlowValidationDiagnostic, FlowValidationReport, MAX_STEPS_EXECUTED_LIMIT, MutationPlanItem,
    PortUiMeta, SideEffects, StepState, StoredFlowBlock, UpdateFlowRunInput, UpsertFlowBlockInput,
    UpsertFlowInput, redact_json_value,
};
