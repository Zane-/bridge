//! `SQLite` persistence for Bridge Flows: workflows (user + built-in overrides + legacy autopilot
//! projections), custom YAML+Markdown blocks, conversational drafts with optimistic concurrency,
//! event-sourced runs and step logs with secret redaction, trigger cursors/deduplication, and
//! "Debug with Agent" diagnostic context assembly.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use bridge_core::{
    AppendFlowStepEventInput, AutopilotAction, AutopilotRule, AutopilotTrigger,
    BlockExecutionSample, BlockKind, BlockLayer, BridgeError, BridgeResult, CreateFlowDraftInput,
    CreateFlowFixProposalInput, CreateFlowFixtureInput, CreateFlowRunInput, DraftActorKind,
    DraftBlockEntry, FlowBlockDefinition, FlowDebugContext, FlowDraft, FlowDraftPatchSummary,
    FlowDraftStatus, FlowErrorInfo, FlowFixProposal, FlowFixProposalStatus, FlowLastTriggerEvent,
    FlowLimitsConfig, FlowListFilter, FlowNeedsYouCounts, FlowPatchOp, FlowRecord, FlowRegistry,
    FlowRun, FlowRunFilter, FlowRunState, FlowRunWithEvents, FlowSource, FlowSpec, FlowStepEvent,
    FlowTestFixture, FlowTriggerState, FlowUsageSummary, FlowValidationReport,
    HUB_GLOBAL_SKILL_SCOPE, MutationPlanItem, SYSTEM_AUTHOR_ID, StepState, StoredFlowBlock,
    ToolchainPreset, UpdateAutopilotRule, UpdateFlowFixProposalInput, UpdateFlowRunInput,
    UpsertFlowBlockInput, UpsertFlowInput, apply_flow_patch, autopilot_rule_to_flow_spec,
    find_step, now_rfc3339, now_utc, parse_cache_cleanup_toolchain_filter, parse_timestamp,
    recommended_autopilot_recipes, redact_json_value, redact_secrets, render_flow_yaml,
    start_of_utc_day, validate_block_id, validate_flow_spec,
};
use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params, params_from_iter};
use serde_json::Value;
use uuid::Uuid;

use crate::helpers::{
    bool_to_i64, decode_json, encode_json, i64_to_bool, i64_to_u64, is_unique_violation,
    map_sqlite_err, parse_stored_enum, require_non_empty, u64_to_i64, usize_to_i64,
};
use crate::runs::duration_ms as compute_duration_ms;

const BUILTIN_DEFAULT_TIMESTAMP: &str = "2026-01-01T00:00:00.000Z";
const DEFAULT_FLOW_RUN_LIMIT: usize = 50;
const MAX_FLOW_RUN_LIMIT: usize = 200;
const MAX_FLOW_ID_CHARS: usize = 128;

const FLOW_COLUMNS: &str = "id, project_slug, name, description, spec_yaml, spec_json, source, \
     builtin_id, enabled, trigger_kind, created_by, last_run_id, last_run_state, last_run_at, \
     run_count, created_at, updated_at";

const FLOW_BLOCK_COLUMNS: &str = "id, project_slug, kind, version, markdown, metadata_json, \
     source, created_at, updated_at";

const FLOW_DRAFT_COLUMNS: &str = "id, project_slug, flow_id, revision, status, thread_id, \
     assigned_agent_id, spec_json, draft_blocks_json, validation_json, last_patch_json, \
     created_by, created_at, updated_at";

const FLOW_RUN_COLUMNS: &str = "id, flow_id, project_slug, status, is_dry_run, trigger_event_id, \
     trigger_payload_json, mutation_plan_json, started_at, finished_at, duration_ms, \
     total_tokens, cost_usd, failed_step_id, error_json, parent_run_id, forked_from_step_id, \
     debug_thread_id, approval_id, started_by";

const FLOW_STEP_EVENT_COLUMNS: &str = "id, run_id, seq, step_id, block_id, state, attempt, \
     raw_inputs_json, resolved_inputs_json, output_json, trace_json, error_json, \
     redacted_secrets_json, duration_ms, tokens_used, cost_usd, created_at, child_run_id";

const FLOW_FIX_PROPOSAL_COLUMNS: &str = "id, project_slug, flow_id, run_id, thread_id, \
     failed_step_id, title, diagnosis, ops_json, status, dry_run_id, dry_run_summary, \
     applied_run_id, created_by, created_at, updated_at";

const FLOW_FIXTURE_COLUMNS: &str = "id, project_slug, flow_id, name, description, source_run_id, \
     trigger_id, trigger_payload_json, expected_status, created_by, created_at";

const FLOW_TRIGGER_STATE_COLUMNS: &str =
    "flow_id, trigger_key, cursor_json, last_fired_at, next_fire_at, dedupe_key";

#[derive(Debug, Default, Clone)]
struct FlowRunStats {
    last_run_id: Option<String>,
    last_run_state: Option<FlowRunState>,
    last_run_at: Option<String>,
    run_count: u64,
}

#[derive(Debug, Default, Clone)]
struct RawDailyUsage {
    runs_today: u32,
    cost_today_usd: f64,
    last_real_run_at: Option<String>,
}

#[derive(Debug, Default, Clone)]
struct LegacyBuiltinOverlay {
    any_enabled: bool,
    fire_count: u64,
    last_fired_at: Option<String>,
}

impl LegacyBuiltinOverlay {
    fn merge_rule(&mut self, rule: &AutopilotRule) {
        self.any_enabled |= rule.enabled;
        self.fire_count = self.fire_count.saturating_add(rule.fire_count);
        self.last_fired_at =
            pick_newer_timestamp(self.last_fired_at.take(), rule.last_fired_at.clone());
    }
}

fn pick_newer_timestamp(a: Option<String>, b: Option<String>) -> Option<String> {
    match (a, b) {
        (Some(lhs), Some(rhs)) => {
            let rhs_newer = match (parse_timestamp(&lhs), parse_timestamp(&rhs)) {
                (Ok(t_lhs), Ok(t_rhs)) => t_rhs > t_lhs,
                _ => rhs > lhs,
            };
            if rhs_newer { Some(rhs) } else { Some(lhs) }
        }
        (Some(lhs), None) => Some(lhs),
        (None, Some(rhs)) => Some(rhs),
        (None, None) => None,
    }
}

/// Maps a persisted legacy [`AutopilotRule`] to its ported built-in Flow ID (if any) so that
/// built-in recipe rules merge into the existing built-in card instead of emitting duplicate
/// `autopilot-<id>` entries. Custom/unmatched rules return `None` and stay `LegacyAutopilot`.
fn match_legacy_autopilot_builtin_id(
    rule: &AutopilotRule,
    registry: &FlowRegistry,
) -> Option<String> {
    let trimmed_name = rule.name.trim();
    for recipe in recommended_autopilot_recipes(ToolchainPreset::ALL) {
        if recipe.spec.trigger == rule.trigger
            && recipe.spec.action == rule.action
            && (trimmed_name.eq_ignore_ascii_case(&recipe.key)
                || trimmed_name.eq_ignore_ascii_case(&recipe.label)
                || trimmed_name.eq_ignore_ascii_case(&recipe.spec.name))
            && registry.get_builtin_flow(&recipe.key).is_some()
        {
            return Some(recipe.key);
        }
    }

    let target = rule
        .target_agent
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let matched = match (rule.trigger, rule.action) {
        (AutopilotTrigger::Schedule, AutopilotAction::CleanupWorktrees) => {
            Some("cleanup-worktrees")
        }
        (AutopilotTrigger::Schedule, AutopilotAction::HealthCheck) => Some("daily-health"),
        (AutopilotTrigger::Schedule, AutopilotAction::CleanupCaches) => {
            match parse_cache_cleanup_toolchain_filter(&rule.prompt_template) {
                Some(ToolchainPreset::Rust) => Some("rust-cleanup-caches"),
                Some(ToolchainPreset::Node) => Some("node-cleanup-caches"),
                Some(ToolchainPreset::Python) => Some("python-cleanup-caches"),
                Some(ToolchainPreset::SwiftIos) => Some("swift-cleanup-caches"),
                Some(ToolchainPreset::Go) => Some("go-cleanup-caches"),
                None => None,
            }
        }
        (AutopilotTrigger::PrHeadUpdated, AutopilotAction::RunVerify) => Some("auto-verify-prs"),
        (AutopilotTrigger::ChecksPassed, AutopilotAction::AutoMerge) => Some("auto-merge-ci-green"),
        (AutopilotTrigger::VerificationFailed, AutopilotAction::PostWakeup)
            if target.is_some_and(|t| t.eq_ignore_ascii_case("author")) =>
        {
            Some("wake-author-verify-fail")
        }
        (AutopilotTrigger::VerificationPassed, AutopilotAction::PostWakeup)
            if target.is_some_and(|t| t.eq_ignore_ascii_case("opposite_reviewer")) =>
        {
            Some("wake-reviewer-verified")
        }
        (AutopilotTrigger::ChecksFailed, AutopilotAction::PostWakeup)
            if target.is_some_and(|t| t.eq_ignore_ascii_case("author")) =>
        {
            Some("wake-author-ci-fail")
        }
        (AutopilotTrigger::ChangesRequested, AutopilotAction::PostWakeup)
            if target.is_some_and(|t| t.eq_ignore_ascii_case("author")) =>
        {
            Some("wake-author-changes")
        }
        _ => None,
    };

    matched
        .filter(|id| registry.get_builtin_flow(id).is_some())
        .map(ToString::to_string)
}

fn normalize_persisted_builtin(record: &mut FlowRecord, registry: &FlowRegistry) {
    if registry.get_builtin_flow(&record.id).is_some() {
        record.source = FlowSource::Builtin;
        record.spec.source = FlowSource::Builtin;
        if record.builtin_id.is_none() {
            record.builtin_id = Some(record.id.clone());
        }
        record.spec.builtin_id.clone_from(&record.builtin_id);
    }
}

fn apply_legacy_overlay_to_builtin(
    record: &mut FlowRecord,
    overlay: &LegacyBuiltinOverlay,
    has_persisted_override: bool,
) {
    record.run_count = record.run_count.saturating_add(overlay.fire_count);
    record.last_run_at =
        pick_newer_timestamp(record.last_run_at.take(), overlay.last_fired_at.clone());
    if !has_persisted_override && record.enabled != overlay.any_enabled {
        record.enabled = overlay.any_enabled;
        record.spec.enabled = overlay.any_enabled;
        if let Ok(yaml) = render_flow_yaml(&record.spec) {
            record.spec_yaml = yaml;
        }
    }
}

fn load_legacy_overlay_for_builtin(
    conn: &Connection,
    project_slug: &str,
    builtin_id: &str,
    registry: &FlowRegistry,
) -> BridgeResult<Option<LegacyBuiltinOverlay>> {
    let rules = crate::autopilots::list_autopilot_rules(conn, Some(project_slug))?;
    let mut overlay: Option<LegacyBuiltinOverlay> = None;
    for rule in &rules {
        if match_legacy_autopilot_builtin_id(rule, registry).as_deref() == Some(builtin_id) {
            overlay
                .get_or_insert_with(LegacyBuiltinOverlay::default)
                .merge_rule(rule);
        }
    }
    Ok(overlay)
}

fn sync_matching_legacy_autopilots_enabled(
    conn: &Connection,
    project_slug: &str,
    builtin_id: &str,
    enabled: bool,
    registry: &FlowRegistry,
) -> BridgeResult<()> {
    let rules = crate::autopilots::list_autopilot_rules(conn, Some(project_slug))?;
    for rule in &rules {
        if match_legacy_autopilot_builtin_id(rule, registry).as_deref() == Some(builtin_id)
            && rule.enabled != enabled
        {
            crate::autopilots::update_autopilot_rule(
                conn,
                &rule.id,
                &UpdateAutopilotRule {
                    enabled: Some(enabled),
                    ..UpdateAutopilotRule::default()
                },
            )?;
        }
    }
    Ok(())
}

fn embedded_registry() -> BridgeResult<&'static FlowRegistry> {
    static REGISTRY: OnceLock<Result<FlowRegistry, String>> = OnceLock::new();
    match REGISTRY.get_or_init(|| FlowRegistry::load_embedded().map_err(|err| err.to_string())) {
        Ok(reg) => Ok(reg),
        Err(msg) => Err(BridgeError::Storage(format!(
            "failed to load embedded flow registry: {msg}"
        ))),
    }
}

fn normalize_project_slug(raw: &str) -> BridgeResult<String> {
    if raw.chars().any(char::is_control) {
        return Err(BridgeError::InvalidInput(
            "project_slug must not contain control characters".to_string(),
        ));
    }
    Ok(require_non_empty("project_slug", raw)?.to_ascii_lowercase())
}

fn validate_identifier(field: &str, raw: &str) -> BridgeResult<String> {
    if raw.chars().any(char::is_control) {
        return Err(BridgeError::InvalidInput(format!(
            "{field} must not contain control characters"
        )));
    }
    let trimmed = require_non_empty(field, raw)?;
    if trimmed.chars().count() > MAX_FLOW_ID_CHARS {
        return Err(BridgeError::InvalidInput(format!(
            "{field} exceeds maximum length of {MAX_FLOW_ID_CHARS} characters"
        )));
    }
    Ok(trimmed.to_string())
}

fn validate_cost_usd(field: &str, cost: f64) -> BridgeResult<f64> {
    if !cost.is_finite() || cost < 0.0 {
        return Err(BridgeError::InvalidInput(format!(
            "{field} must be a finite non-negative number"
        )));
    }
    Ok(cost)
}

fn push_unique_secret(keys: &mut Vec<String>, key: &str) {
    let trimmed = key.trim();
    if !trimmed.is_empty() && !keys.iter().any(|existing| existing == trimmed) {
        keys.push(trimmed.to_string());
    }
}

fn redact_value_with_label(value: &Value, label: &str, secret_keys: &mut Vec<String>) -> Value {
    let before_len = secret_keys.len();
    let redacted = redact_json_value(value, secret_keys);
    if redacted != *value && secret_keys.len() == before_len {
        push_unique_secret(secret_keys, label);
    }
    redacted
}

fn looks_like_secret_key_name(key: &str) -> bool {
    let lower = key.trim().to_ascii_lowercase().replace('-', "_");
    matches!(
        lower.as_str(),
        "secret"
            | "webhook_secret"
            | "api_key"
            | "apikey"
            | "token"
            | "access_token"
            | "auth_token"
            | "password"
            | "passwd"
            | "private_key"
            | "authorization"
    ) || lower.ends_with("_secret")
        || lower.ends_with("_token")
        || lower.ends_with("_api_key")
        || lower.ends_with("_password")
}

/// Redacts hardcoded credentials from `raw_inputs` while keeping `{{secrets.*}}` template
/// expressions visible for the Value Inspector's Raw view.
fn redact_raw_inputs(value: &Value, path: &str, secret_keys: &mut Vec<String>) -> Value {
    match value {
        Value::String(s) => {
            let redacted = redact_secrets(s);
            if redacted != *s {
                let key = if path.is_empty() { "raw_inputs" } else { path };
                push_unique_secret(secret_keys, key);
            }
            Value::String(redacted)
        }
        Value::Array(items) => Value::Array(
            items
                .iter()
                .enumerate()
                .map(|(idx, item)| {
                    let child = if path.is_empty() {
                        format!("[{idx}]")
                    } else {
                        format!("{path}[{idx}]")
                    };
                    redact_raw_inputs(item, &child, secret_keys)
                })
                .collect(),
        ),
        Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len());
            for (k, v) in map {
                let child = if path.is_empty() {
                    k.clone()
                } else {
                    format!("{path}.{k}")
                };
                if looks_like_secret_key_name(k) {
                    match v {
                        Value::Null => {
                            out.insert(k.clone(), Value::Null);
                        }
                        Value::String(s) if s.contains("{{") && s.contains("}}") => {
                            let redacted = redact_secrets(s);
                            if redacted != *s {
                                push_unique_secret(secret_keys, &child);
                            }
                            out.insert(k.clone(), Value::String(redacted));
                        }
                        _ => {
                            push_unique_secret(secret_keys, &child);
                            out.insert(k.clone(), Value::String("***".to_string()));
                        }
                    }
                } else {
                    out.insert(k.clone(), redact_raw_inputs(v, &child, secret_keys));
                }
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

fn redact_error_info(err: &FlowErrorInfo, secret_keys: &mut Vec<String>) -> FlowErrorInfo {
    let message = redact_secrets(&err.message);
    if message != err.message {
        push_unique_secret(secret_keys, "error.message");
    }
    let details = err
        .details
        .as_ref()
        .map(|d| redact_value_with_label(d, "error.details", secret_keys));
    FlowErrorInfo {
        code: err.code.clone(),
        message,
        step_id: err.step_id.clone(),
        retryable: err.retryable,
        details,
    }
}

fn redact_mutation_plan(items: &[MutationPlanItem]) -> Vec<MutationPlanItem> {
    items
        .iter()
        .map(|item| {
            let mut ignored = Vec::new();
            MutationPlanItem {
                step_id: item.step_id.clone(),
                action_id: item.action_id.clone(),
                side_effects: item.side_effects,
                dry_run_mode: item.dry_run_mode,
                target: redact_secrets(&item.target),
                summary: redact_secrets(&item.summary),
                payload_preview: item
                    .payload_preview
                    .as_ref()
                    .map(|p| redact_json_value(p, &mut ignored)),
            }
        })
        .collect()
}

fn build_project_registry(
    conn: &Connection,
    project_slug: &str,
    draft_blocks: &[DraftBlockEntry],
) -> BridgeResult<FlowRegistry> {
    let mut registry = embedded_registry()?.clone();
    if project_slug != HUB_GLOBAL_SKILL_SCOPE {
        let hub_blocks = list_flow_blocks(conn, HUB_GLOBAL_SKILL_SCOPE, None)?;
        registry.overlay_stored_blocks(&hub_blocks);
    }
    let project_blocks = list_flow_blocks(conn, project_slug, None)?;
    registry.overlay_stored_blocks(&project_blocks);
    registry.overlay_draft_blocks(draft_blocks);
    Ok(registry)
}

/// Resolves a single block across layers (`builtin < __hub__ < project_db < draft`).
pub(crate) fn resolve_flow_block_layered(
    conn: &Connection,
    project_slug: &str,
    block_id: &str,
    draft_id: Option<&str>,
) -> BridgeResult<Option<FlowBlockDefinition>> {
    let slug = normalize_project_slug(project_slug)?;
    let id = block_id.trim();
    if id.is_empty() {
        return Ok(None);
    }
    let draft_blocks = match draft_id.map(str::trim).filter(|s| !s.is_empty()) {
        Some(did) => get_flow_draft(conn, did)?.map_or_default(|d| d.draft_blocks),
        None => Vec::new(),
    };
    let registry = build_project_registry(conn, &slug, &draft_blocks)?;
    Ok(registry.get_block(id).cloned())
}

/// Lists all available blocks across layers (`builtin < __hub__ < project_db < draft`).
pub(crate) fn list_layered_flow_blocks(
    conn: &Connection,
    project_slug: &str,
    draft_id: Option<&str>,
    kind: Option<BlockKind>,
) -> BridgeResult<Vec<FlowBlockDefinition>> {
    let slug = normalize_project_slug(project_slug)?;
    let draft_blocks = match draft_id.map(str::trim).filter(|s| !s.is_empty()) {
        Some(did) => get_flow_draft(conn, did)?.map_or_default(|d| d.draft_blocks),
        None => Vec::new(),
    };
    let registry = build_project_registry(conn, &slug, &draft_blocks)?;
    Ok(registry.list_blocks(kind))
}

// --- Row decoders ------------------------------------------------------------------------------

fn row_to_flow(row: &Row<'_>) -> BridgeResult<FlowRecord> {
    let get_str = |idx: usize, col: &str| -> BridgeResult<String> {
        row.get(idx)
            .map_err(|err| map_sqlite_err(&format!("read flows.{col}"), &err))
    };
    let get_opt_str = |idx: usize, col: &str| -> BridgeResult<Option<String>> {
        row.get(idx)
            .map_err(|err| map_sqlite_err(&format!("read flows.{col}"), &err))
    };
    let spec_raw = get_str(5, "spec_json")?;
    let spec: FlowSpec = decode_json("flows.spec_json", &spec_raw)?;
    let source_raw = get_str(6, "source")?;
    let source = parse_stored_enum::<FlowSource>("flows.source", &source_raw)?;
    let enabled_raw: i64 = row
        .get(8)
        .map_err(|err| map_sqlite_err("read flows.enabled", &err))?;
    let last_run_state = get_opt_str(12, "last_run_state")?
        .as_deref()
        .map(|raw| parse_stored_enum::<FlowRunState>("flows.last_run_state", raw))
        .transpose()?;
    let run_count_raw: i64 = row
        .get(14)
        .map_err(|err| map_sqlite_err("read flows.run_count", &err))?;

    Ok(FlowRecord {
        id: get_str(0, "id")?,
        project_slug: get_str(1, "project_slug")?,
        name: get_str(2, "name")?,
        description: get_str(3, "description")?,
        spec_yaml: get_str(4, "spec_yaml")?,
        spec,
        source,
        builtin_id: get_opt_str(7, "builtin_id")?,
        enabled: i64_to_bool(enabled_raw),
        trigger_kind: get_str(9, "trigger_kind")?,
        created_by: get_str(10, "created_by")?,
        last_run_id: get_opt_str(11, "last_run_id")?,
        last_run_state,
        last_run_at: get_opt_str(13, "last_run_at")?,
        run_count: i64_to_u64("flows.run_count", run_count_raw)?,
        usage: None,
        created_at: get_str(15, "created_at")?,
        updated_at: get_str(16, "updated_at")?,
    })
}

fn row_to_flow_block(row: &Row<'_>) -> BridgeResult<StoredFlowBlock> {
    let get_str = |idx: usize, col: &str| -> BridgeResult<String> {
        row.get(idx)
            .map_err(|err| map_sqlite_err(&format!("read flow_blocks.{col}"), &err))
    };
    let kind_raw = get_str(2, "kind")?;
    let markdown = get_str(4, "markdown")?;
    let meta_raw = get_str(5, "metadata_json")?;
    let source_raw = get_str(6, "source")?;
    let source = parse_stored_enum::<BlockLayer>("flow_blocks.source", &source_raw)?;
    let mut definition: FlowBlockDefinition = decode_json("flow_blocks.metadata_json", &meta_raw)?;
    definition.source = source;
    if definition.markdown.is_empty() {
        definition.markdown.clone_from(&markdown);
    }

    Ok(StoredFlowBlock {
        id: get_str(0, "id")?,
        project_slug: get_str(1, "project_slug")?,
        kind: parse_stored_enum::<BlockKind>("flow_blocks.kind", &kind_raw)?,
        version: get_str(3, "version")?,
        markdown,
        definition,
        source,
        created_at: get_str(7, "created_at")?,
        updated_at: get_str(8, "updated_at")?,
    })
}

fn row_to_flow_draft(row: &Row<'_>) -> BridgeResult<FlowDraft> {
    let get_str = |idx: usize, col: &str| -> BridgeResult<String> {
        row.get(idx)
            .map_err(|err| map_sqlite_err(&format!("read flow_drafts.{col}"), &err))
    };
    let get_opt_str = |idx: usize, col: &str| -> BridgeResult<Option<String>> {
        row.get(idx)
            .map_err(|err| map_sqlite_err(&format!("read flow_drafts.{col}"), &err))
    };
    let revision_raw: i64 = row
        .get(3)
        .map_err(|err| map_sqlite_err("read flow_drafts.revision", &err))?;
    let status_raw = get_str(4, "status")?;
    let spec: FlowSpec = decode_json("flow_drafts.spec_json", &get_str(7, "spec_json")?)?;
    let draft_blocks: Vec<DraftBlockEntry> = decode_json(
        "flow_drafts.draft_blocks_json",
        &get_str(8, "draft_blocks_json")?,
    )?;
    let validation: FlowValidationReport = decode_json(
        "flow_drafts.validation_json",
        &get_str(9, "validation_json")?,
    )?;
    let last_patch: Option<FlowDraftPatchSummary> = get_opt_str(10, "last_patch_json")?
        .as_deref()
        .map(|raw| decode_json("flow_drafts.last_patch_json", raw))
        .transpose()?;

    Ok(FlowDraft {
        id: get_str(0, "id")?,
        project_slug: get_str(1, "project_slug")?,
        flow_id: get_opt_str(2, "flow_id")?,
        revision: i64_to_u64("flow_drafts.revision", revision_raw)?,
        status: parse_stored_enum::<FlowDraftStatus>("flow_drafts.status", &status_raw)?,
        thread_id: get_opt_str(5, "thread_id")?,
        assigned_agent_id: get_opt_str(6, "assigned_agent_id")?,
        spec,
        draft_blocks,
        validation,
        last_patch,
        created_by: get_str(11, "created_by")?,
        created_at: get_str(12, "created_at")?,
        updated_at: get_str(13, "updated_at")?,
    })
}

fn row_to_flow_run(row: &Row<'_>) -> BridgeResult<FlowRun> {
    let get_str = |idx: usize, col: &str| -> BridgeResult<String> {
        row.get(idx)
            .map_err(|err| map_sqlite_err(&format!("read flow_runs.{col}"), &err))
    };
    let get_opt_str = |idx: usize, col: &str| -> BridgeResult<Option<String>> {
        row.get(idx)
            .map_err(|err| map_sqlite_err(&format!("read flow_runs.{col}"), &err))
    };
    let status_raw = get_str(3, "status")?;
    let is_dry_run_raw: i64 = row
        .get(4)
        .map_err(|err| map_sqlite_err("read flow_runs.is_dry_run", &err))?;
    let trigger_payload: Value = decode_json(
        "flow_runs.trigger_payload_json",
        &get_str(6, "trigger_payload_json")?,
    )?;
    let mutation_plan: Vec<MutationPlanItem> = decode_json(
        "flow_runs.mutation_plan_json",
        &get_str(7, "mutation_plan_json")?,
    )?;
    let duration_raw: Option<i64> = row
        .get(10)
        .map_err(|err| map_sqlite_err("read flow_runs.duration_ms", &err))?;
    let duration_ms = duration_raw
        .map(|v| i64_to_u64("flow_runs.duration_ms", v))
        .transpose()?;
    let total_tokens_raw: i64 = row
        .get(11)
        .map_err(|err| map_sqlite_err("read flow_runs.total_tokens", &err))?;
    let cost_usd: f64 = row
        .get(12)
        .map_err(|err| map_sqlite_err("read flow_runs.cost_usd", &err))?;
    let error: Option<FlowErrorInfo> = get_opt_str(14, "error_json")?
        .as_deref()
        .map(|raw| decode_json("flow_runs.error_json", raw))
        .transpose()?;

    Ok(FlowRun {
        id: get_str(0, "id")?,
        flow_id: get_str(1, "flow_id")?,
        project_slug: get_str(2, "project_slug")?,
        status: parse_stored_enum::<FlowRunState>("flow_runs.status", &status_raw)?,
        is_dry_run: i64_to_bool(is_dry_run_raw),
        trigger_event_id: get_opt_str(5, "trigger_event_id")?,
        trigger_payload,
        mutation_plan,
        started_at: get_str(8, "started_at")?,
        finished_at: get_opt_str(9, "finished_at")?,
        duration_ms,
        total_tokens: i64_to_u64("flow_runs.total_tokens", total_tokens_raw)?,
        cost_usd,
        failed_step_id: get_opt_str(13, "failed_step_id")?,
        error,
        parent_run_id: get_opt_str(15, "parent_run_id")?,
        forked_from_step_id: get_opt_str(16, "forked_from_step_id")?,
        debug_thread_id: get_opt_str(17, "debug_thread_id")?,
        approval_id: get_opt_str(18, "approval_id")?,
        started_by: get_str(19, "started_by")?,
    })
}

fn row_to_step_event(row: &Row<'_>) -> BridgeResult<FlowStepEvent> {
    let get_str = |idx: usize, col: &str| -> BridgeResult<String> {
        row.get(idx)
            .map_err(|err| map_sqlite_err(&format!("read flow_step_events.{col}"), &err))
    };
    let get_opt_str = |idx: usize, col: &str| -> BridgeResult<Option<String>> {
        row.get(idx)
            .map_err(|err| map_sqlite_err(&format!("read flow_step_events.{col}"), &err))
    };
    let seq: i64 = row
        .get(2)
        .map_err(|err| map_sqlite_err("read flow_step_events.seq", &err))?;
    let state_raw = get_str(5, "state")?;
    let attempt_raw: i64 = row
        .get(6)
        .map_err(|err| map_sqlite_err("read flow_step_events.attempt", &err))?;
    let attempt = u32::try_from(attempt_raw).map_err(|_| {
        BridgeError::Storage(format!(
            "corrupt flow_step_events.attempt value: {attempt_raw}"
        ))
    })?;
    let decode_opt_val = |idx: usize, col: &str| -> BridgeResult<Option<Value>> {
        get_opt_str(idx, col)?
            .as_deref()
            .map(|raw| decode_json(&format!("flow_step_events.{col}"), raw))
            .transpose()
    };
    let error: Option<FlowErrorInfo> = get_opt_str(11, "error_json")?
        .as_deref()
        .map(|raw| decode_json("flow_step_events.error_json", raw))
        .transpose()?;
    let redacted_secrets: Vec<String> = decode_json(
        "flow_step_events.redacted_secrets_json",
        &get_str(12, "redacted_secrets_json")?,
    )?;
    let duration_raw: Option<i64> = row
        .get(13)
        .map_err(|err| map_sqlite_err("read flow_step_events.duration_ms", &err))?;
    let duration_ms = duration_raw
        .map(|v| i64_to_u64("flow_step_events.duration_ms", v))
        .transpose()?;
    let tokens_raw: i64 = row
        .get(14)
        .map_err(|err| map_sqlite_err("read flow_step_events.tokens_used", &err))?;
    let cost_usd: f64 = row
        .get(15)
        .map_err(|err| map_sqlite_err("read flow_step_events.cost_usd", &err))?;

    Ok(FlowStepEvent {
        id: get_str(0, "id")?,
        run_id: get_str(1, "run_id")?,
        seq,
        step_id: get_str(3, "step_id")?,
        block_id: get_str(4, "block_id")?,
        state: parse_stored_enum::<StepState>("flow_step_events.state", &state_raw)?,
        attempt,
        raw_inputs: decode_opt_val(7, "raw_inputs_json")?,
        resolved_inputs: decode_opt_val(8, "resolved_inputs_json")?,
        output: decode_opt_val(9, "output_json")?,
        trace: decode_opt_val(10, "trace_json")?,
        error,
        redacted_secrets,
        duration_ms,
        tokens_used: i64_to_u64("flow_step_events.tokens_used", tokens_raw)?,
        cost_usd,
        child_run_id: get_opt_str(17, "child_run_id")?,
        created_at: get_str(16, "created_at")?,
    })
}

fn row_to_fix_proposal(row: &Row<'_>) -> BridgeResult<FlowFixProposal> {
    let get_str = |idx: usize, col: &str| -> BridgeResult<String> {
        row.get(idx)
            .map_err(|err| map_sqlite_err(&format!("read flow_fix_proposals.{col}"), &err))
    };
    let get_opt_str = |idx: usize, col: &str| -> BridgeResult<Option<String>> {
        row.get(idx)
            .map_err(|err| map_sqlite_err(&format!("read flow_fix_proposals.{col}"), &err))
    };
    let ops: Vec<FlowPatchOp> =
        decode_json("flow_fix_proposals.ops_json", &get_str(8, "ops_json")?)?;
    let status = parse_stored_enum::<FlowFixProposalStatus>(
        "flow_fix_proposals.status",
        &get_str(9, "status")?,
    )?;

    Ok(FlowFixProposal {
        id: get_str(0, "id")?,
        project_slug: get_str(1, "project_slug")?,
        flow_id: get_str(2, "flow_id")?,
        run_id: get_str(3, "run_id")?,
        thread_id: get_opt_str(4, "thread_id")?,
        failed_step_id: get_opt_str(5, "failed_step_id")?,
        title: get_str(6, "title")?,
        diagnosis: get_str(7, "diagnosis")?,
        ops,
        status,
        dry_run_id: get_opt_str(10, "dry_run_id")?,
        dry_run_summary: get_opt_str(11, "dry_run_summary")?,
        applied_run_id: get_opt_str(12, "applied_run_id")?,
        created_by: get_str(13, "created_by")?,
        created_at: get_str(14, "created_at")?,
        updated_at: get_str(15, "updated_at")?,
    })
}

fn row_to_fixture(row: &Row<'_>) -> BridgeResult<FlowTestFixture> {
    let get_str = |idx: usize, col: &str| -> BridgeResult<String> {
        row.get(idx)
            .map_err(|err| map_sqlite_err(&format!("read flow_fixtures.{col}"), &err))
    };
    let get_opt_str = |idx: usize, col: &str| -> BridgeResult<Option<String>> {
        row.get(idx)
            .map_err(|err| map_sqlite_err(&format!("read flow_fixtures.{col}"), &err))
    };
    let trigger_payload: Value = decode_json(
        "flow_fixtures.trigger_payload_json",
        &get_str(7, "trigger_payload_json")?,
    )?;
    let expected_status = parse_stored_enum::<FlowRunState>(
        "flow_fixtures.expected_status",
        &get_str(8, "expected_status")?,
    )?;

    Ok(FlowTestFixture {
        id: get_str(0, "id")?,
        project_slug: get_str(1, "project_slug")?,
        flow_id: get_str(2, "flow_id")?,
        name: get_str(3, "name")?,
        description: get_str(4, "description")?,
        source_run_id: get_opt_str(5, "source_run_id")?,
        trigger_id: get_str(6, "trigger_id")?,
        trigger_payload,
        expected_status,
        created_by: get_str(9, "created_by")?,
        created_at: get_str(10, "created_at")?,
    })
}

fn row_to_trigger_state(row: &Row<'_>) -> BridgeResult<FlowTriggerState> {
    let get_str = |idx: usize, col: &str| -> BridgeResult<String> {
        row.get(idx)
            .map_err(|err| map_sqlite_err(&format!("read flow_trigger_state.{col}"), &err))
    };
    let get_opt_str = |idx: usize, col: &str| -> BridgeResult<Option<String>> {
        row.get(idx)
            .map_err(|err| map_sqlite_err(&format!("read flow_trigger_state.{col}"), &err))
    };
    let cursor: Value = decode_json(
        "flow_trigger_state.cursor_json",
        &get_str(2, "cursor_json")?,
    )?;
    Ok(FlowTriggerState {
        flow_id: get_str(0, "flow_id")?,
        trigger_key: get_str(1, "trigger_key")?,
        cursor,
        last_fired_at: get_opt_str(3, "last_fired_at")?,
        next_fire_at: get_opt_str(4, "next_fire_at")?,
        dedupe_key: get_opt_str(5, "dedupe_key")?,
    })
}

// --- Run stats hydration -----------------------------------------------------------------------

fn load_flow_run_stats_for_project(
    conn: &Connection,
    project_slug: &str,
) -> BridgeResult<BTreeMap<String, FlowRunStats>> {
    let mut stats = BTreeMap::<String, FlowRunStats>::new();
    let mut count_stmt = conn
        .prepare(
            "SELECT flow_id, COUNT(*)
             FROM flow_runs
             WHERE project_slug = ?1
             GROUP BY flow_id",
        )
        .map_err(|err| map_sqlite_err("prepare flow_runs project counts", &err))?;
    let count_rows = count_stmt
        .query_map(params![project_slug], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })
        .map_err(|err| map_sqlite_err("query flow_runs project counts", &err))?;
    for row in count_rows {
        let (flow_id, count_raw) =
            row.map_err(|err| map_sqlite_err("read flow_runs project count row", &err))?;
        stats.insert(
            flow_id,
            FlowRunStats {
                run_count: i64_to_u64("flow_runs.count", count_raw)?,
                ..FlowRunStats::default()
            },
        );
    }

    let mut latest_stmt = conn
        .prepare(
            "SELECT flow_id, id, status, started_at
             FROM flow_runs
             WHERE project_slug = ?1
             ORDER BY started_at DESC, rowid DESC",
        )
        .map_err(|err| map_sqlite_err("prepare flow_runs latest per flow", &err))?;
    let latest_rows = latest_stmt
        .query_map(params![project_slug], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
            ))
        })
        .map_err(|err| map_sqlite_err("query flow_runs latest per flow", &err))?;
    for row in latest_rows {
        let (flow_id, run_id, status_raw, started_at) =
            row.map_err(|err| map_sqlite_err("read flow_runs latest row", &err))?;
        let entry = stats.entry(flow_id).or_default();
        if entry.last_run_id.is_none() {
            entry.last_run_id = Some(run_id);
            entry.last_run_state = Some(parse_stored_enum::<FlowRunState>(
                "flow_runs.status",
                &status_raw,
            )?);
            entry.last_run_at = Some(started_at);
        }
    }
    Ok(stats)
}

fn load_flow_run_stats_for_flow(
    conn: &Connection,
    project_slug: &str,
    flow_id: &str,
) -> BridgeResult<FlowRunStats> {
    let count_raw: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM flow_runs WHERE project_slug = ?1 AND flow_id = ?2",
            params![project_slug, flow_id],
            |row| row.get(0),
        )
        .map_err(|err| map_sqlite_err("count flow_runs for flow", &err))?;
    let latest: Option<(String, String, String)> = conn
        .query_row(
            "SELECT id, status, started_at FROM flow_runs
             WHERE project_slug = ?1 AND flow_id = ?2
             ORDER BY started_at DESC, rowid DESC
             LIMIT 1",
            params![project_slug, flow_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()
        .map_err(|err| map_sqlite_err("query latest flow_run for flow", &err))?;

    let mut stats = FlowRunStats {
        run_count: i64_to_u64("flow_runs.count", count_raw)?,
        ..FlowRunStats::default()
    };
    if let Some((run_id, status_raw, started_at)) = latest {
        stats.last_run_id = Some(run_id);
        stats.last_run_state = Some(parse_stored_enum::<FlowRunState>(
            "flow_runs.status",
            &status_raw,
        )?);
        stats.last_run_at = Some(started_at);
    }
    Ok(stats)
}

fn synthesize_builtin_record(
    project_slug: &str,
    spec: &FlowSpec,
    yaml: &str,
    stats: Option<&FlowRunStats>,
) -> FlowRecord {
    let mut scoped = spec.clone();
    scoped.project_slug = Some(project_slug.to_string());
    scoped.source = FlowSource::Builtin;
    if scoped.builtin_id.is_none() {
        scoped.builtin_id = Some(scoped.id.clone());
    }
    let builtin_id = scoped.builtin_id.clone();
    let trigger_kind = scoped.trigger.use_block.clone();
    let enabled = scoped.enabled;
    let id = scoped.id.clone();
    let name = scoped.name.clone();
    let description = scoped.description.clone();

    FlowRecord {
        id,
        project_slug: project_slug.to_string(),
        name,
        description,
        spec_yaml: yaml.to_string(),
        spec: scoped,
        source: FlowSource::Builtin,
        builtin_id,
        enabled,
        trigger_kind,
        created_by: SYSTEM_AUTHOR_ID.to_string(),
        last_run_id: stats.and_then(|s| s.last_run_id.clone()),
        last_run_state: stats.and_then(|s| s.last_run_state),
        last_run_at: stats.and_then(|s| s.last_run_at.clone()),
        run_count: stats.map_or(0, |s| s.run_count),
        usage: None,
        created_at: BUILTIN_DEFAULT_TIMESTAMP.to_string(),
        updated_at: BUILTIN_DEFAULT_TIMESTAMP.to_string(),
    }
}

fn project_legacy_autopilot_record(
    rule: &bridge_core::AutopilotRule,
    stats: Option<&FlowRunStats>,
) -> BridgeResult<FlowRecord> {
    let spec = autopilot_rule_to_flow_spec(rule);
    let spec_yaml = render_flow_yaml(&spec)?;
    let last_run_at = stats
        .and_then(|s| s.last_run_at.clone())
        .or_else(|| rule.last_fired_at.clone());
    let run_count = stats.map_or(rule.fire_count, |s| s.run_count.max(rule.fire_count));

    Ok(FlowRecord {
        id: spec.id.clone(),
        project_slug: rule.project_slug.clone(),
        name: rule.name.clone(),
        description: rule.description.clone(),
        spec_yaml,
        trigger_kind: spec.trigger.use_block.clone(),
        spec,
        source: FlowSource::LegacyAutopilot,
        builtin_id: None,
        enabled: rule.enabled,
        created_by: rule.created_by.clone(),
        last_run_id: stats.and_then(|s| s.last_run_id.clone()),
        last_run_state: stats.and_then(|s| s.last_run_state),
        last_run_at,
        run_count,
        usage: None,
        created_at: rule.created_at.clone(),
        updated_at: rule.updated_at.clone(),
    })
}

fn get_persisted_flow(
    conn: &Connection,
    project_slug: &str,
    flow_id: &str,
) -> BridgeResult<Option<FlowRecord>> {
    conn.query_row(
        &format!("SELECT {FLOW_COLUMNS} FROM flows WHERE project_slug = ?1 AND id = ?2"),
        params![project_slug, flow_id],
        |row| Ok(row_to_flow(row)),
    )
    .optional()
    .map_err(|err| map_sqlite_err("query flows by project and id", &err))?
    .transpose()
}

fn list_persisted_flows(conn: &Connection, project_slug: &str) -> BridgeResult<Vec<FlowRecord>> {
    let mut stmt = conn
        .prepare(&format!(
            "SELECT {FLOW_COLUMNS} FROM flows WHERE project_slug = ?1 ORDER BY updated_at DESC, id ASC"
        ))
        .map_err(|err| map_sqlite_err("prepare list_persisted_flows", &err))?;
    let rows = stmt
        .query_map(params![project_slug], |row| Ok(row_to_flow(row)))
        .map_err(|err| map_sqlite_err("query list_persisted_flows", &err))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|err| map_sqlite_err("read flows row", &err))??);
    }
    Ok(out)
}

// --- Flows CRUD --------------------------------------------------------------------------------

fn compute_cooldown_remaining_secs(
    last_real_run_at: Option<&str>,
    cooldown_secs: u64,
    now: jiff::Timestamp,
) -> u64 {
    if cooldown_secs == 0 {
        return 0;
    }
    let Some(last_ts) = last_real_run_at.and_then(|raw| parse_timestamp(raw).ok()) else {
        return 0;
    };
    let elapsed_i64 = now.as_second().saturating_sub(last_ts.as_second());
    if elapsed_i64 < 0 {
        return cooldown_secs;
    }
    let elapsed = u64::try_from(elapsed_i64).unwrap_or(u64::MAX);
    cooldown_secs.saturating_sub(elapsed)
}

fn build_usage_summary(
    raw: Option<&RawDailyUsage>,
    limits: &FlowLimitsConfig,
    now: jiff::Timestamp,
) -> FlowUsageSummary {
    let runs_today = raw.map_or(0, |r| r.runs_today);
    let cost_today_usd = raw.map_or(0.0, |r| r.cost_today_usd);
    let last_run_at = raw.and_then(|r| r.last_real_run_at.clone());
    let cooldown_remaining =
        compute_cooldown_remaining_secs(last_run_at.as_deref(), limits.cooldown_secs, now);
    FlowUsageSummary::compute(
        runs_today,
        cost_today_usd,
        last_run_at,
        cooldown_remaining,
        limits,
    )
}

fn load_daily_usage_for_project(
    conn: &Connection,
    project_slug: &str,
    day_start: &str,
) -> BridgeResult<BTreeMap<String, RawDailyUsage>> {
    let mut map = BTreeMap::<String, RawDailyUsage>::new();

    let mut today_stmt = conn
        .prepare(
            "SELECT flow_id, COUNT(*), COALESCE(SUM(cost_usd), 0.0)
             FROM flow_runs
             WHERE project_slug = ?1
               AND is_dry_run = 0
               AND started_at >= ?2
             GROUP BY flow_id",
        )
        .map_err(|err| map_sqlite_err("prepare daily flow usage for project", &err))?;
    let today_rows = today_stmt
        .query_map(params![project_slug, day_start], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, f64>(2)?,
            ))
        })
        .map_err(|err| map_sqlite_err("query daily flow usage for project", &err))?;
    for row in today_rows {
        let (flow_id, count_raw, cost_raw) =
            row.map_err(|err| map_sqlite_err("read daily flow usage row", &err))?;
        let count_u64 = i64_to_u64("flow_runs.daily_count", count_raw)?;
        let runs_today = u32::try_from(count_u64).unwrap_or(u32::MAX);
        let cost_today_usd = if cost_raw.is_finite() {
            cost_raw.max(0.0)
        } else {
            0.0
        };
        map.insert(
            flow_id,
            RawDailyUsage {
                runs_today,
                cost_today_usd,
                last_real_run_at: None,
            },
        );
    }

    let mut last_stmt = conn
        .prepare(
            "SELECT flow_id, MAX(started_at)
             FROM flow_runs
             WHERE project_slug = ?1
               AND is_dry_run = 0
             GROUP BY flow_id",
        )
        .map_err(|err| map_sqlite_err("prepare latest real flow_run for project", &err))?;
    let last_rows = last_stmt
        .query_map(params![project_slug], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
        })
        .map_err(|err| map_sqlite_err("query latest real flow_run for project", &err))?;
    for row in last_rows {
        let (flow_id, last_ts) =
            row.map_err(|err| map_sqlite_err("read latest real flow_run row", &err))?;
        let entry = map.entry(flow_id).or_default();
        entry.last_real_run_at = last_ts;
    }

    Ok(map)
}

fn load_daily_usage_for_flow(
    conn: &Connection,
    project_slug: &str,
    flow_id: &str,
    day_start: &str,
) -> BridgeResult<RawDailyUsage> {
    let (count_raw, cost_raw): (i64, f64) = conn
        .query_row(
            "SELECT COUNT(*), COALESCE(SUM(cost_usd), 0.0)
             FROM flow_runs
             WHERE project_slug = ?1
               AND flow_id = ?2
               AND is_dry_run = 0
               AND started_at >= ?3",
            params![project_slug, flow_id, day_start],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(|err| map_sqlite_err("query daily flow usage", &err))?;
    let last_real_run_at: Option<String> = conn
        .query_row(
            "SELECT started_at
             FROM flow_runs
             WHERE project_slug = ?1
               AND flow_id = ?2
               AND is_dry_run = 0
             ORDER BY started_at DESC, rowid DESC
             LIMIT 1",
            params![project_slug, flow_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(|err| map_sqlite_err("query latest real flow run", &err))?;

    let count_u64 = i64_to_u64("flow_runs.daily_count", count_raw)?;
    Ok(RawDailyUsage {
        runs_today: u32::try_from(count_u64).unwrap_or(u32::MAX),
        cost_today_usd: if cost_raw.is_finite() {
            cost_raw.max(0.0)
        } else {
            0.0
        },
        last_real_run_at,
    })
}

fn hydrate_single_flow_usage(conn: &Connection, record: &mut FlowRecord) -> BridgeResult<()> {
    let now = now_utc();
    let day_start = start_of_utc_day(now);
    let raw = load_daily_usage_for_flow(conn, &record.project_slug, &record.id, &day_start)?;
    record.usage = Some(build_usage_summary(Some(&raw), &record.spec.limits, now));
    Ok(())
}

fn merge_legacy_autopilots_into_map(
    conn: &Connection,
    slug: &str,
    registry: &FlowRegistry,
    run_stats: &BTreeMap<String, FlowRunStats>,
    persisted_ids: &BTreeSet<String>,
    merged: &mut BTreeMap<String, FlowRecord>,
) -> BridgeResult<()> {
    let legacy_rules = crate::autopilots::list_autopilot_rules(conn, Some(slug))?;
    let mut builtin_overlays = BTreeMap::<String, LegacyBuiltinOverlay>::new();
    for rule in &legacy_rules {
        if let Some(builtin_id) = match_legacy_autopilot_builtin_id(rule, registry) {
            builtin_overlays
                .entry(builtin_id)
                .or_default()
                .merge_rule(rule);
            continue;
        }
        let legacy_id = format!("autopilot-{}", rule.id);
        if merged.contains_key(&legacy_id) {
            continue;
        }
        let record = project_legacy_autopilot_record(rule, run_stats.get(&legacy_id))?;
        merged.insert(record.id.clone(), record);
    }

    for (builtin_id, overlay) in &builtin_overlays {
        if let Some(rec) = merged.get_mut(builtin_id) {
            let has_persisted = persisted_ids.contains(&rec.id);
            apply_legacy_overlay_to_builtin(rec, overlay, has_persisted);
        } else if let Some(rec) = merged.values_mut().find(|rec| {
            rec.source == FlowSource::Builtin && rec.builtin_id.as_deref() == Some(builtin_id)
        }) {
            let has_persisted = persisted_ids.contains(&rec.id);
            apply_legacy_overlay_to_builtin(rec, overlay, has_persisted);
        }
    }
    Ok(())
}

pub(crate) fn list_flows(
    conn: &Connection,
    project_slug: &str,
    filter: FlowListFilter,
) -> BridgeResult<Vec<FlowRecord>> {
    let slug = normalize_project_slug(project_slug)?;
    let registry = embedded_registry()?;
    let persisted = list_persisted_flows(conn, &slug)?;
    let run_stats = load_flow_run_stats_for_project(conn, &slug)?;
    let now = now_utc();
    let day_start = start_of_utc_day(now);
    let daily_usage = load_daily_usage_for_project(conn, &slug, &day_start)?;

    let mut merged: BTreeMap<String, FlowRecord> = BTreeMap::new();
    let mut persisted_ids = BTreeSet::new();
    let mut overridden_builtins = BTreeSet::new();
    for mut rec in persisted {
        normalize_persisted_builtin(&mut rec, registry);
        persisted_ids.insert(rec.id.clone());
        if rec.source == FlowSource::Builtin {
            overridden_builtins.insert(rec.id.clone());
            if let Some(ref bid) = rec.builtin_id {
                overridden_builtins.insert(bid.clone());
            }
        }
        if let Some(stats) = run_stats.get(&rec.id)
            && stats.run_count > rec.run_count
        {
            rec.run_count = stats.run_count;
            rec.last_run_id.clone_from(&stats.last_run_id);
            rec.last_run_state = stats.last_run_state;
            rec.last_run_at.clone_from(&stats.last_run_at);
        }
        merged.insert(rec.id.clone(), rec);
    }

    if filter != FlowListFilter::User {
        for (spec, yaml) in registry.builtin_flows() {
            if merged.contains_key(&spec.id) || overridden_builtins.contains(&spec.id) {
                continue;
            }
            let record = synthesize_builtin_record(&slug, &spec, &yaml, run_stats.get(&spec.id));
            merged.insert(record.id.clone(), record);
        }

        merge_legacy_autopilots_into_map(
            conn,
            &slug,
            registry,
            &run_stats,
            &persisted_ids,
            &mut merged,
        )?;
    }

    let mut results: Vec<FlowRecord> = merged
        .into_values()
        .filter(|flow| match filter {
            FlowListFilter::All => true,
            FlowListFilter::User => flow.source == FlowSource::User,
            FlowListFilter::Builtin => {
                matches!(
                    flow.source,
                    FlowSource::Builtin | FlowSource::LegacyAutopilot
                )
            }
        })
        .map(|mut flow| {
            flow.usage = Some(build_usage_summary(
                daily_usage.get(&flow.id),
                &flow.spec.limits,
                now,
            ));
            flow
        })
        .collect();

    results.sort_by(|a, b| {
        let rank = |s: FlowSource| match s {
            FlowSource::User => 0_u8,
            FlowSource::LegacyAutopilot => 1_u8,
            FlowSource::Builtin => 2_u8,
        };
        let ord = rank(a.source).cmp(&rank(b.source));
        if ord != std::cmp::Ordering::Equal {
            return ord;
        }
        match a.source {
            FlowSource::Builtin => a.id.cmp(&b.id),
            FlowSource::User | FlowSource::LegacyAutopilot => b
                .updated_at
                .cmp(&a.updated_at)
                .then_with(|| a.id.cmp(&b.id)),
        }
    });

    Ok(results)
}

fn get_flow_unhydrated(
    conn: &Connection,
    slug: &str,
    id: &str,
) -> BridgeResult<Option<FlowRecord>> {
    let registry = embedded_registry()?;
    if let Some(mut rec) = get_persisted_flow(conn, slug, id)? {
        normalize_persisted_builtin(&mut rec, registry);
        let stats = load_flow_run_stats_for_flow(conn, slug, id)?;
        if stats.run_count > rec.run_count {
            rec.run_count = stats.run_count;
            rec.last_run_id = stats.last_run_id;
            rec.last_run_state = stats.last_run_state;
            rec.last_run_at = stats.last_run_at;
        }
        if rec.source == FlowSource::Builtin {
            let bid = rec.builtin_id.as_deref().unwrap_or(&rec.id).to_string();
            if let Some(overlay) = load_legacy_overlay_for_builtin(conn, slug, &bid, registry)? {
                apply_legacy_overlay_to_builtin(&mut rec, &overlay, true);
            }
        }
        return Ok(Some(rec));
    }

    if let Some((spec, yaml)) = registry.get_builtin_flow(id) {
        let stats = load_flow_run_stats_for_flow(conn, slug, id)?;
        let mut rec = synthesize_builtin_record(slug, spec, yaml, Some(&stats));
        if let Some(overlay) = load_legacy_overlay_for_builtin(conn, slug, &rec.id, registry)? {
            apply_legacy_overlay_to_builtin(&mut rec, &overlay, false);
        }
        return Ok(Some(rec));
    }

    if let Some(rule_id) = id.strip_prefix("autopilot-")
        && let Some(rule) = crate::autopilots::get_autopilot_rule(conn, rule_id)?
        && rule.project_slug.eq_ignore_ascii_case(slug)
    {
        let stats = load_flow_run_stats_for_flow(conn, slug, id)?;
        return Ok(Some(project_legacy_autopilot_record(&rule, Some(&stats))?));
    }

    Ok(None)
}

pub(crate) fn get_flow(
    conn: &Connection,
    project_slug: &str,
    flow_id: &str,
) -> BridgeResult<Option<FlowRecord>> {
    let slug = normalize_project_slug(project_slug)?;
    let id = flow_id.trim();
    if id.is_empty() {
        return Ok(None);
    }
    let Some(mut rec) = get_flow_unhydrated(conn, &slug, id)? else {
        return Ok(None);
    };
    hydrate_single_flow_usage(conn, &mut rec)?;
    Ok(Some(rec))
}

struct PreparedFlowUpsert {
    id: String,
    project_slug: String,
    name: String,
    description: String,
    spec_yaml: String,
    spec_json: String,
    source: FlowSource,
    builtin_id: Option<String>,
    enabled: bool,
    trigger_kind: String,
    created_by: String,
}

fn resolve_upsert_flow_id(input: &UpsertFlowInput) -> BridgeResult<String> {
    let raw_id = input
        .id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let trimmed = input.spec.id.trim();
            (!trimmed.is_empty()).then_some(trimmed)
        });
    match raw_id {
        Some(explicit) => validate_identifier("flow_id", explicit),
        None => Ok(format!("flow-{}", Uuid::new_v4())),
    }
}

fn prepare_flow_upsert(
    input: &UpsertFlowInput,
    project_slug: String,
    id: String,
    prev: Option<&FlowRecord>,
    is_embedded_builtin: bool,
) -> BridgeResult<PreparedFlowUpsert> {
    let created_by = require_non_empty("created_by", &input.created_by)?.to_string();

    let mut spec = input.spec.clone();
    spec.id.clone_from(&id);
    spec.project_slug = Some(project_slug.clone());

    let name = input
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| spec.name.trim());
    let name = require_non_empty("name", name)?.to_string();
    spec.name.clone_from(&name);

    let description = input
        .description
        .as_deref()
        .map_or_else(|| spec.description.trim(), str::trim)
        .to_string();
    spec.description.clone_from(&description);

    let enabled = input.enabled.unwrap_or(spec.enabled);
    spec.enabled = enabled;

    // Never allow upserting over a built-in flow to flip its source from `Builtin` to `User`.
    let preserve_builtin =
        is_embedded_builtin || prev.is_some_and(|p| p.source == FlowSource::Builtin);
    let effective_source = if preserve_builtin {
        FlowSource::Builtin
    } else {
        input.source
    };
    spec.source = effective_source;

    let builtin_id = if preserve_builtin {
        prev.and_then(|p| p.builtin_id.clone())
            .or_else(|| {
                input
                    .builtin_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
            })
            .or_else(|| spec.builtin_id.clone())
            .or_else(|| Some(id.clone()))
    } else {
        input
            .builtin_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .or_else(|| spec.builtin_id.clone())
            .or_else(|| (effective_source == FlowSource::Builtin).then(|| id.clone()))
    };
    spec.builtin_id.clone_from(&builtin_id);

    let trigger_kind = require_non_empty("trigger.use", &spec.trigger.use_block)?.to_string();
    let spec_yaml = if preserve_builtin && input.source != FlowSource::Builtin {
        render_flow_yaml(&spec)?
    } else {
        match input
            .spec_yaml
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(yaml) => yaml.to_string(),
            None => render_flow_yaml(&spec)?,
        }
    };
    let spec_json = encode_json("flows.spec_json", &spec)?;

    Ok(PreparedFlowUpsert {
        id,
        project_slug,
        name,
        description,
        spec_yaml,
        spec_json,
        source: effective_source,
        builtin_id,
        enabled,
        trigger_kind,
        created_by,
    })
}

fn upsert_flow_in_tx(conn: &Connection, input: &UpsertFlowInput) -> BridgeResult<FlowRecord> {
    let project_slug = normalize_project_slug(&input.project_slug)?;
    let id = resolve_upsert_flow_id(input)?;
    let registry = embedded_registry()?;
    let prev = get_persisted_flow(conn, &project_slug, &id)?;
    let is_embedded_builtin = registry.get_builtin_flow(&id).is_some();
    let p = prepare_flow_upsert(input, project_slug, id, prev.as_ref(), is_embedded_builtin)?;
    let now = now_rfc3339();

    let (created_at, kept_created_by, last_run_id, last_run_state, last_run_at, run_count) =
        if let Some(prev) = prev {
            (
                prev.created_at,
                prev.created_by,
                prev.last_run_id,
                prev.last_run_state,
                prev.last_run_at,
                prev.run_count,
            )
        } else {
            let stats = load_flow_run_stats_for_flow(conn, &p.project_slug, &p.id)?;
            (
                now.clone(),
                p.created_by,
                stats.last_run_id,
                stats.last_run_state,
                stats.last_run_at,
                stats.run_count,
            )
        };

    conn.execute(
        "INSERT INTO flows (
            id, project_slug, name, description, spec_yaml, spec_json, source, builtin_id,
            enabled, trigger_kind, created_by, last_run_id, last_run_state, last_run_at,
            run_count, created_at, updated_at
         ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8,
            ?9, ?10, ?11, ?12, ?13, ?14,
            ?15, ?16, ?17
         )
         ON CONFLICT(project_slug, id) DO UPDATE SET
            name = excluded.name,
            description = excluded.description,
            spec_yaml = excluded.spec_yaml,
            spec_json = excluded.spec_json,
            source = excluded.source,
            builtin_id = excluded.builtin_id,
            enabled = excluded.enabled,
            trigger_kind = excluded.trigger_kind,
            updated_at = excluded.updated_at",
        params![
            p.id,
            p.project_slug,
            p.name,
            p.description,
            p.spec_yaml,
            p.spec_json,
            p.source.as_str(),
            p.builtin_id,
            bool_to_i64(p.enabled),
            p.trigger_kind,
            kept_created_by,
            last_run_id,
            last_run_state.map(FlowRunState::as_str),
            last_run_at,
            u64_to_i64("flows.run_count", run_count)?,
            created_at,
            now,
        ],
    )
    .map_err(|err| map_sqlite_err("upsert flows", &err))?;

    if p.source == FlowSource::Builtin && input.enabled.is_some() {
        let bid = p.builtin_id.as_deref().unwrap_or(&p.id);
        sync_matching_legacy_autopilots_enabled(conn, &p.project_slug, bid, p.enabled, registry)?;
    }

    let mut saved = get_persisted_flow(conn, &p.project_slug, &p.id)?
        .ok_or_else(|| BridgeError::Storage("flow row vanished after upsert".to_string()))?;
    if saved.source == FlowSource::Builtin {
        let bid = saved.builtin_id.as_deref().unwrap_or(&saved.id).to_string();
        if let Some(overlay) =
            load_legacy_overlay_for_builtin(conn, &saved.project_slug, &bid, registry)?
        {
            apply_legacy_overlay_to_builtin(&mut saved, &overlay, true);
        }
    }
    hydrate_single_flow_usage(conn, &mut saved)?;
    Ok(saved)
}

pub(crate) fn upsert_flow(
    conn: &mut Connection,
    input: &UpsertFlowInput,
) -> BridgeResult<FlowRecord> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin upsert_flow tx", &err))?;
    let record = upsert_flow_in_tx(&tx, input)?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit upsert_flow tx", &err))?;
    Ok(record)
}

pub(crate) fn set_flow_enabled(
    conn: &mut Connection,
    project_slug: &str,
    flow_id: &str,
    enabled: bool,
) -> BridgeResult<FlowRecord> {
    let slug = normalize_project_slug(project_slug)?;
    let id = validate_identifier("flow_id", flow_id)?;
    let registry = embedded_registry()?;

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin set_flow_enabled tx", &err))?;

    let mut updated = if let Some(mut existing) = get_persisted_flow(&tx, &slug, &id)? {
        normalize_persisted_builtin(&mut existing, registry);
        let is_builtin = existing.source == FlowSource::Builtin;
        existing.enabled = enabled;
        existing.spec.enabled = enabled;
        let spec_json = encode_json("flows.spec_json", &existing.spec)?;
        let spec_yaml = render_flow_yaml(&existing.spec)?;
        let now = now_rfc3339();
        tx.execute(
            "UPDATE flows
             SET enabled = ?3,
                 spec_json = ?4,
                 spec_yaml = ?5,
                 source = ?6,
                 builtin_id = ?7,
                 updated_at = ?8
             WHERE project_slug = ?1 AND id = ?2",
            params![
                slug,
                id,
                bool_to_i64(enabled),
                spec_json,
                spec_yaml,
                existing.source.as_str(),
                existing.builtin_id,
                now,
            ],
        )
        .map_err(|err| map_sqlite_err("update flows.enabled", &err))?;
        let mut reloaded = get_persisted_flow(&tx, &slug, &id)?
            .ok_or_else(|| BridgeError::Storage("flow row vanished after toggle".to_string()))?;
        if is_builtin {
            let bid = reloaded
                .builtin_id
                .as_deref()
                .unwrap_or(&reloaded.id)
                .to_string();
            sync_matching_legacy_autopilots_enabled(&tx, &slug, &bid, enabled, registry)?;
            if let Some(overlay) = load_legacy_overlay_for_builtin(&tx, &slug, &bid, registry)? {
                apply_legacy_overlay_to_builtin(&mut reloaded, &overlay, true);
            }
        }
        reloaded
    } else if let Some((spec, _yaml)) = registry.get_builtin_flow(&id) {
        let mut override_spec = spec.clone();
        override_spec.enabled = enabled;
        override_spec.source = FlowSource::Builtin;
        override_spec.builtin_id = Some(spec.id.clone());
        upsert_flow_in_tx(
            &tx,
            &UpsertFlowInput {
                id: Some(spec.id.clone()),
                project_slug: slug.clone(),
                name: Some(override_spec.name.clone()),
                description: Some(override_spec.description.clone()),
                spec_yaml: None,
                spec: override_spec,
                source: FlowSource::Builtin,
                builtin_id: Some(spec.id.clone()),
                enabled: Some(enabled),
                created_by: SYSTEM_AUTHOR_ID.to_string(),
            },
        )?
    } else if let Some(rule_id) = id.strip_prefix("autopilot-")
        && let Some(rule) = crate::autopilots::get_autopilot_rule(&tx, rule_id)?
        && rule.project_slug.eq_ignore_ascii_case(&slug)
    {
        let toggled_rule = crate::autopilots::update_autopilot_rule(
            &tx,
            rule_id,
            &UpdateAutopilotRule {
                enabled: Some(enabled),
                ..UpdateAutopilotRule::default()
            },
        )?;
        let stats = load_flow_run_stats_for_flow(&tx, &slug, &id)?;
        project_legacy_autopilot_record(&toggled_rule, Some(&stats))?
    } else {
        return Err(BridgeError::NotFound(format!(
            "flow '{id}' in project '{slug}'"
        )));
    };

    hydrate_single_flow_usage(&tx, &mut updated)?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit set_flow_enabled tx", &err))?;
    Ok(updated)
}

pub(crate) fn delete_flow(
    conn: &Connection,
    project_slug: &str,
    flow_id: &str,
) -> BridgeResult<bool> {
    let slug = normalize_project_slug(project_slug)?;
    let id = validate_identifier("flow_id", flow_id)?;
    let deleted = conn
        .execute(
            "DELETE FROM flows WHERE project_slug = ?1 AND id = ?2",
            params![slug, id],
        )
        .map_err(|err| map_sqlite_err("delete flows", &err))?;
    Ok(deleted > 0)
}

pub(crate) fn clone_builtin_flow(
    conn: &mut Connection,
    project_slug: &str,
    builtin_id: &str,
    new_name: Option<&str>,
    new_id: Option<&str>,
    created_by: &str,
) -> BridgeResult<FlowRecord> {
    let slug = normalize_project_slug(project_slug)?;
    let source_id = validate_identifier("builtin_id", builtin_id)?;
    let actor = require_non_empty("created_by", created_by)?.to_string();

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin clone_builtin_flow tx", &err))?;

    let base_spec = if let Some((spec, _)) = embedded_registry()?.get_builtin_flow(&source_id) {
        spec.clone()
    } else if let Some(existing) = get_flow(&tx, &slug, &source_id)? {
        existing.spec
    } else {
        return Err(BridgeError::NotFound(format!(
            "built-in flow '{source_id}'"
        )));
    };

    let target_id = if let Some(explicit) = new_id.map(str::trim).filter(|s| !s.is_empty()) {
        let valid = validate_identifier("new_id", explicit)?;
        if get_persisted_flow(&tx, &slug, &valid)?.is_some()
            || embedded_registry()?.get_builtin_flow(&valid).is_some()
        {
            return Err(BridgeError::Conflict(format!(
                "flow '{valid}' already exists in project '{slug}'"
            )));
        }
        valid
    } else {
        let candidate = format!("{source_id}-custom");
        if get_persisted_flow(&tx, &slug, &candidate)?.is_none() {
            candidate
        } else {
            let short = Uuid::new_v4().to_string();
            let suffix = short.get(..8).unwrap_or(short.as_str());
            format!("{source_id}-{suffix}")
        }
    };

    let target_name = new_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(|| format!("{} (Copy)", base_spec.name), ToString::to_string);

    let mut cloned = base_spec;
    cloned.id.clone_from(&target_id);
    cloned.name.clone_from(&target_name);
    cloned.project_slug = Some(slug.clone());
    cloned.source = FlowSource::User;
    cloned.builtin_id = Some(source_id.clone());
    cloned.enabled = true;

    let created = upsert_flow_in_tx(
        &tx,
        &UpsertFlowInput {
            id: Some(target_id),
            project_slug: slug,
            name: Some(target_name),
            description: Some(cloned.description.clone()),
            spec_yaml: None,
            spec: cloned,
            source: FlowSource::User,
            builtin_id: Some(source_id),
            enabled: Some(true),
            created_by: actor,
        },
    )?;

    tx.commit()
        .map_err(|err| map_sqlite_err("commit clone_builtin_flow tx", &err))?;
    Ok(created)
}

// --- Custom Flow Blocks ------------------------------------------------------------------------

pub(crate) fn list_flow_blocks(
    conn: &Connection,
    project_slug: &str,
    kind: Option<BlockKind>,
) -> BridgeResult<Vec<StoredFlowBlock>> {
    let slug = normalize_project_slug(project_slug)?;
    let mut out = Vec::new();
    if let Some(k) = kind {
        let mut stmt = conn
            .prepare(&format!(
                "SELECT {FLOW_BLOCK_COLUMNS} FROM flow_blocks
                 WHERE project_slug = ?1 AND kind = ?2
                 ORDER BY id ASC"
            ))
            .map_err(|err| map_sqlite_err("prepare list_flow_blocks by kind", &err))?;
        let rows = stmt
            .query_map(params![slug, k.as_str()], |row| Ok(row_to_flow_block(row)))
            .map_err(|err| map_sqlite_err("query list_flow_blocks by kind", &err))?;
        for row in rows {
            out.push(row.map_err(|err| map_sqlite_err("read flow_blocks row", &err))??);
        }
    } else {
        let mut stmt = conn
            .prepare(&format!(
                "SELECT {FLOW_BLOCK_COLUMNS} FROM flow_blocks
                 WHERE project_slug = ?1
                 ORDER BY kind ASC, id ASC"
            ))
            .map_err(|err| map_sqlite_err("prepare list_flow_blocks", &err))?;
        let rows = stmt
            .query_map(params![slug], |row| Ok(row_to_flow_block(row)))
            .map_err(|err| map_sqlite_err("query list_flow_blocks", &err))?;
        for row in rows {
            out.push(row.map_err(|err| map_sqlite_err("read flow_blocks row", &err))??);
        }
    }
    Ok(out)
}

pub(crate) fn get_flow_block(
    conn: &Connection,
    project_slug: &str,
    block_id: &str,
) -> BridgeResult<Option<StoredFlowBlock>> {
    let slug = normalize_project_slug(project_slug)?;
    let id = block_id.trim();
    if id.is_empty() {
        return Ok(None);
    }
    conn.query_row(
        &format!(
            "SELECT {FLOW_BLOCK_COLUMNS} FROM flow_blocks WHERE project_slug = ?1 AND id = ?2"
        ),
        params![slug, id],
        |row| Ok(row_to_flow_block(row)),
    )
    .optional()
    .map_err(|err| map_sqlite_err("query flow_blocks by id", &err))?
    .transpose()
}

pub(crate) fn upsert_flow_block(
    conn: &mut Connection,
    input: &UpsertFlowBlockInput,
) -> BridgeResult<StoredFlowBlock> {
    let slug = normalize_project_slug(&input.project_slug)?;
    let markdown = require_non_empty("markdown", &input.markdown)?.to_string();
    validate_block_id(&input.definition.id)?;
    let block_id = input.definition.id.trim().to_string();
    let _ = require_non_empty("definition.name", &input.definition.name)?;

    let source = input.source.unwrap_or(BlockLayer::ProjectDb);
    if source != BlockLayer::Builtin
        && let Some(builtin) = embedded_registry()?.get_block(&block_id)
        && builtin.sealed
    {
        return Err(BridgeError::InvalidInput(format!(
            "cannot override sealed built-in flow block '{block_id}'"
        )));
    }

    let mut definition = input.definition.clone();
    definition.id.clone_from(&block_id);
    definition.source = source;
    definition.markdown.clone_from(&markdown);

    let version = if definition.version.trim().is_empty() {
        "1.0.0".to_string()
    } else {
        definition.version.trim().to_string()
    };
    definition.version.clone_from(&version);

    let metadata_json = encode_json("flow_blocks.metadata_json", &definition)?;
    let now = now_rfc3339();

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin upsert_flow_block tx", &err))?;

    tx.execute(
        "INSERT INTO flow_blocks (
            id, project_slug, kind, version, markdown, metadata_json, source, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)
         ON CONFLICT(project_slug, id) DO UPDATE SET
            kind = excluded.kind,
            version = excluded.version,
            markdown = excluded.markdown,
            metadata_json = excluded.metadata_json,
            source = excluded.source,
            updated_at = excluded.updated_at",
        params![
            block_id,
            slug,
            definition.kind.as_str(),
            version,
            markdown,
            metadata_json,
            source.as_str(),
            now,
        ],
    )
    .map_err(|err| map_sqlite_err("upsert flow_blocks", &err))?;

    let saved = get_flow_block(&tx, &slug, &block_id)?
        .ok_or_else(|| BridgeError::Storage("flow_block row vanished after upsert".to_string()))?;

    tx.commit()
        .map_err(|err| map_sqlite_err("commit upsert_flow_block tx", &err))?;
    Ok(saved)
}

pub(crate) fn delete_flow_block(
    conn: &mut Connection,
    project_slug: &str,
    block_id: &str,
) -> BridgeResult<Option<BlockKind>> {
    let slug = normalize_project_slug(project_slug)?;
    let id = block_id.trim();
    if id.is_empty() {
        return Ok(None);
    }

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin delete_flow_block tx", &err))?;

    let existing = get_flow_block(&tx, &slug, id)?;
    let Some(block) = existing else {
        return Ok(None);
    };
    tx.execute(
        "DELETE FROM flow_blocks WHERE project_slug = ?1 AND id = ?2",
        params![slug, id],
    )
    .map_err(|err| map_sqlite_err("delete flow_blocks", &err))?;

    tx.commit()
        .map_err(|err| map_sqlite_err("commit delete_flow_block tx", &err))?;
    Ok(Some(block.kind))
}

// --- Conversational Flow Drafts ----------------------------------------------------------------

pub(crate) fn get_flow_draft(conn: &Connection, draft_id: &str) -> BridgeResult<Option<FlowDraft>> {
    let id = draft_id.trim();
    if id.is_empty() {
        return Ok(None);
    }
    conn.query_row(
        &format!("SELECT {FLOW_DRAFT_COLUMNS} FROM flow_drafts WHERE id = ?1"),
        params![id],
        |row| Ok(row_to_flow_draft(row)),
    )
    .optional()
    .map_err(|err| map_sqlite_err("query flow_drafts by id", &err))?
    .transpose()
}

pub(crate) fn list_active_flow_drafts(
    conn: &Connection,
    project_slug: &str,
) -> BridgeResult<Vec<FlowDraft>> {
    let slug = normalize_project_slug(project_slug)?;
    let mut stmt = conn
        .prepare(&format!(
            "SELECT {FLOW_DRAFT_COLUMNS} FROM flow_drafts
             WHERE project_slug = ?1 AND status = 'active'
             ORDER BY updated_at DESC, id ASC"
        ))
        .map_err(|err| map_sqlite_err("prepare list_active_flow_drafts", &err))?;
    let rows = stmt
        .query_map(params![slug], |row| Ok(row_to_flow_draft(row)))
        .map_err(|err| map_sqlite_err("query list_active_flow_drafts", &err))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|err| map_sqlite_err("read flow_drafts row", &err))??);
    }
    Ok(out)
}

pub(crate) fn create_flow_draft(
    conn: &mut Connection,
    input: &CreateFlowDraftInput,
) -> BridgeResult<FlowDraft> {
    let slug = normalize_project_slug(&input.project_slug)?;
    let created_by = require_non_empty("created_by", &input.created_by)?.to_string();
    let id = format!("draft-{}", Uuid::new_v4());
    let now = now_rfc3339();

    let mut spec = input.spec.clone();
    spec.project_slug = Some(slug.clone());

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin create_flow_draft tx", &err))?;

    let registry = build_project_registry(&tx, &slug, &input.draft_blocks)?;
    let validation = validate_flow_spec(&spec, registry.blocks_map());

    let spec_json = encode_json("flow_drafts.spec_json", &spec)?;
    let draft_blocks_json = encode_json("flow_drafts.draft_blocks_json", &input.draft_blocks)?;
    let validation_json = encode_json("flow_drafts.validation_json", &validation)?;

    let flow_id = input
        .flow_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let thread_id = input
        .thread_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let assigned_agent_id = input
        .assigned_agent_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    tx.execute(
        "INSERT INTO flow_drafts (
            id, project_slug, flow_id, revision, status, thread_id, assigned_agent_id,
            spec_json, draft_blocks_json, validation_json, last_patch_json,
            created_by, created_at, updated_at
         ) VALUES (
            ?1, ?2, ?3, 1, 'active', ?4, ?5,
            ?6, ?7, ?8, NULL,
            ?9, ?10, ?10
         )",
        params![
            id,
            slug,
            flow_id,
            thread_id,
            assigned_agent_id,
            spec_json,
            draft_blocks_json,
            validation_json,
            created_by,
            now,
        ],
    )
    .map_err(|err| map_sqlite_err("insert flow_drafts", &err))?;

    let created = get_flow_draft(&tx, &id)?
        .ok_or_else(|| BridgeError::Storage("flow_draft row vanished after insert".to_string()))?;

    tx.commit()
        .map_err(|err| map_sqlite_err("commit create_flow_draft tx", &err))?;
    Ok(created)
}

pub(crate) fn apply_flow_draft_patch(
    conn: &mut Connection,
    draft_id: &str,
    base_revision: u64,
    ops: &[FlowPatchOp],
    actor_kind: DraftActorKind,
    actor_id: &str,
) -> BridgeResult<(FlowDraft, FlowDraftPatchSummary)> {
    let id = validate_identifier("draft_id", draft_id)?;
    let actor = require_non_empty("actor_id", actor_id)?;

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin apply_flow_draft_patch tx", &err))?;

    let current = get_flow_draft(&tx, &id)?
        .ok_or_else(|| BridgeError::NotFound(format!("flow draft '{id}'")))?;

    if current.status != FlowDraftStatus::Active {
        return Err(BridgeError::Conflict(format!(
            "flow draft '{id}' has status '{}' and cannot be patched",
            current.status
        )));
    }
    if current.revision != base_revision {
        return Err(BridgeError::Conflict(format!(
            "flow draft '{id}' revision conflict: expected base_revision {base_revision}, current revision is {}",
            current.revision
        )));
    }

    let (mut next_spec, next_blocks, summary) = apply_flow_patch(
        &current.spec,
        &current.draft_blocks,
        ops,
        current.revision,
        actor_kind,
        actor,
    )?;
    next_spec.project_slug = Some(current.project_slug.clone());

    let registry = build_project_registry(&tx, &current.project_slug, &next_blocks)?;
    let validation = validate_flow_spec(&next_spec, registry.blocks_map());

    let spec_json = encode_json("flow_drafts.spec_json", &next_spec)?;
    let draft_blocks_json = encode_json("flow_drafts.draft_blocks_json", &next_blocks)?;
    let validation_json = encode_json("flow_drafts.validation_json", &validation)?;
    let last_patch_json = encode_json("flow_drafts.last_patch_json", &summary)?;
    let now = now_rfc3339();

    let updated_rows = tx
        .execute(
            "UPDATE flow_drafts
             SET revision = ?2,
                 spec_json = ?3,
                 draft_blocks_json = ?4,
                 validation_json = ?5,
                 last_patch_json = ?6,
                 updated_at = ?7
             WHERE id = ?1 AND revision = ?8 AND status = 'active'",
            params![
                id,
                u64_to_i64("flow_drafts.revision", summary.to_revision)?,
                spec_json,
                draft_blocks_json,
                validation_json,
                last_patch_json,
                now,
                u64_to_i64("flow_drafts.base_revision", base_revision)?,
            ],
        )
        .map_err(|err| map_sqlite_err("update flow_drafts on patch", &err))?;

    if updated_rows != 1 {
        return Err(BridgeError::Conflict(format!(
            "flow draft '{id}' was concurrently modified (base_revision {base_revision})"
        )));
    }

    let updated = get_flow_draft(&tx, &id)?
        .ok_or_else(|| BridgeError::Storage("flow_draft row vanished after patch".to_string()))?;

    tx.commit()
        .map_err(|err| map_sqlite_err("commit apply_flow_draft_patch tx", &err))?;
    Ok((updated, summary))
}

pub(crate) fn update_flow_draft_status(
    conn: &mut Connection,
    draft_id: &str,
    status: FlowDraftStatus,
    flow_id: Option<&str>,
) -> BridgeResult<FlowDraft> {
    let id = validate_identifier("draft_id", draft_id)?;
    let next_flow_id = flow_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| validate_identifier("flow_id", s))
        .transpose()?;

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin update_flow_draft_status tx", &err))?;

    let existing = get_flow_draft(&tx, &id)?
        .ok_or_else(|| BridgeError::NotFound(format!("flow draft '{id}'")))?;
    let merged_flow_id = next_flow_id.or(existing.flow_id);
    let now = now_rfc3339();

    tx.execute(
        "UPDATE flow_drafts
         SET status = ?2, flow_id = ?3, updated_at = ?4
         WHERE id = ?1",
        params![id, status.as_str(), merged_flow_id, now],
    )
    .map_err(|err| map_sqlite_err("update flow_drafts.status", &err))?;

    let updated = get_flow_draft(&tx, &id)?.ok_or_else(|| {
        BridgeError::Storage("flow_draft row vanished after status update".to_string())
    })?;

    tx.commit()
        .map_err(|err| map_sqlite_err("commit update_flow_draft_status tx", &err))?;
    Ok(updated)
}

pub(crate) fn set_flow_draft_thread_id(
    conn: &mut Connection,
    draft_id: &str,
    thread_id: &str,
) -> BridgeResult<FlowDraft> {
    let id = validate_identifier("draft_id", draft_id)?;
    let tid = validate_identifier("thread_id", thread_id)?;

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin set_flow_draft_thread_id tx", &err))?;

    let _ = get_flow_draft(&tx, &id)?
        .ok_or_else(|| BridgeError::NotFound(format!("flow draft '{id}'")))?;
    let now = now_rfc3339();

    tx.execute(
        "UPDATE flow_drafts SET thread_id = ?2, updated_at = ?3 WHERE id = ?1",
        params![id, tid, now],
    )
    .map_err(|err| map_sqlite_err("update flow_drafts.thread_id", &err))?;

    let updated = get_flow_draft(&tx, &id)?.ok_or_else(|| {
        BridgeError::Storage("flow_draft row vanished after thread update".to_string())
    })?;

    tx.commit()
        .map_err(|err| map_sqlite_err("commit set_flow_draft_thread_id tx", &err))?;
    Ok(updated)
}

// --- Flow Runs & Step Events -------------------------------------------------------------------

fn get_flow_run_by_id(conn: &Connection, run_id: &str) -> BridgeResult<Option<FlowRun>> {
    conn.query_row(
        &format!("SELECT {FLOW_RUN_COLUMNS} FROM flow_runs WHERE id = ?1"),
        params![run_id],
        |row| Ok(row_to_flow_run(row)),
    )
    .optional()
    .map_err(|err| map_sqlite_err("query flow_runs by id", &err))?
    .transpose()
}

pub(crate) fn create_flow_run(
    conn: &mut Connection,
    input: &CreateFlowRunInput,
) -> BridgeResult<FlowRun> {
    let slug = normalize_project_slug(&input.project_slug)?;
    let flow_id = validate_identifier("flow_id", &input.flow_id)?;
    let id = match input.id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(explicit) => validate_identifier("run_id", explicit)?,
        None => format!("frun-{}", Uuid::new_v4()),
    };

    let mut redacted_keys = Vec::new();
    let redacted_payload = redact_value_with_label(
        &input.trigger_payload,
        "trigger_payload",
        &mut redacted_keys,
    );
    let trigger_payload_json = encode_json("flow_runs.trigger_payload_json", &redacted_payload)?;
    let trigger_event_id = input
        .trigger_event_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let parent_run_id = input
        .parent_run_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let forked_from_step_id = input
        .forked_from_step_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let started_by = input.started_by.trim().to_string();
    let started_at = now_rfc3339();

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin create_flow_run tx", &err))?;

    tx.execute(
        "INSERT INTO flow_runs (
            id, flow_id, project_slug, status, is_dry_run, trigger_event_id,
            trigger_payload_json, mutation_plan_json, started_at, finished_at,
            duration_ms, total_tokens, cost_usd, failed_step_id, error_json,
            parent_run_id, forked_from_step_id, debug_thread_id, approval_id, started_by
         ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6,
            ?7, '[]', ?8, NULL,
            NULL, 0, 0.0, NULL, NULL,
            ?9, ?10, NULL, NULL, ?11
         )",
        params![
            id,
            flow_id,
            slug,
            input.status.as_str(),
            bool_to_i64(input.is_dry_run),
            trigger_event_id,
            trigger_payload_json,
            started_at,
            parent_run_id,
            forked_from_step_id,
            started_by,
        ],
    )
    .map_err(|err| {
        if is_unique_violation(&err) {
            BridgeError::Conflict(format!("flow run '{id}' already exists"))
        } else {
            map_sqlite_err("insert flow_runs", &err)
        }
    })?;

    tx.execute(
        "UPDATE flows
         SET last_run_id = ?3,
             last_run_state = ?4,
             last_run_at = ?5,
             run_count = run_count + 1
         WHERE project_slug = ?1 AND id = ?2",
        params![slug, flow_id, id, input.status.as_str(), started_at],
    )
    .map_err(|err| map_sqlite_err("update flows run stats on create_flow_run", &err))?;

    let created = get_flow_run_by_id(&tx, &id)?
        .ok_or_else(|| BridgeError::Storage("flow_run row vanished after insert".to_string()))?;

    tx.commit()
        .map_err(|err| map_sqlite_err("commit create_flow_run tx", &err))?;
    Ok(created)
}

fn merge_opt_trimmed(patch: Option<&Option<String>>, current: Option<String>) -> Option<String> {
    match patch {
        Some(opt) => opt
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string),
        None => current,
    }
}

fn apply_flow_run_patch(current: FlowRun, patch: &UpdateFlowRunInput) -> FlowRun {
    let status = patch.status.unwrap_or(current.status);
    let mutation_plan = patch
        .mutation_plan
        .as_deref()
        .map(redact_mutation_plan)
        .unwrap_or(current.mutation_plan);
    let finished_at = match patch.finished_at.as_deref() {
        Some(ts) => Some(ts.trim().to_string()),
        None if status.is_terminal() && current.finished_at.is_none() => Some(now_rfc3339()),
        None => current.finished_at,
    };
    let duration_ms = patch.duration_ms.or(current.duration_ms).or_else(|| {
        finished_at
            .as_deref()
            .and_then(|fin| compute_duration_ms(&current.started_at, fin))
            .and_then(|ms| u64::try_from(ms).ok())
    });
    let error = match patch.error {
        Some(ref opt) => opt.as_ref().map(|err| {
            let mut ignored = Vec::new();
            redact_error_info(err, &mut ignored)
        }),
        None => current.error,
    };

    FlowRun {
        status,
        mutation_plan,
        finished_at,
        duration_ms,
        total_tokens: patch.total_tokens.unwrap_or(current.total_tokens),
        cost_usd: patch.cost_usd.unwrap_or(current.cost_usd),
        failed_step_id: merge_opt_trimmed(patch.failed_step_id.as_ref(), current.failed_step_id),
        error,
        debug_thread_id: merge_opt_trimmed(patch.debug_thread_id.as_ref(), current.debug_thread_id),
        approval_id: merge_opt_trimmed(patch.approval_id.as_ref(), current.approval_id),
        ..current
    }
}

pub(crate) fn update_flow_run(
    conn: &mut Connection,
    run_id: &str,
    patch: &UpdateFlowRunInput,
) -> BridgeResult<FlowRun> {
    let id = validate_identifier("run_id", run_id)?;
    if let Some(cost) = patch.cost_usd {
        validate_cost_usd("cost_usd", cost)?;
    }

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin update_flow_run tx", &err))?;

    let current = get_flow_run_by_id(&tx, &id)?
        .ok_or_else(|| BridgeError::NotFound(format!("flow run '{id}'")))?;
    let next = apply_flow_run_patch(current, patch);

    let mutation_plan_json = encode_json("flow_runs.mutation_plan_json", &next.mutation_plan)?;
    let error_json = next
        .error
        .as_ref()
        .map(|err| encode_json("flow_runs.error_json", err))
        .transpose()?;
    let duration_i64 = next
        .duration_ms
        .map(|ms| u64_to_i64("flow_runs.duration_ms", ms))
        .transpose()?;
    let tokens_i64 = u64_to_i64("flow_runs.total_tokens", next.total_tokens)?;

    tx.execute(
        "UPDATE flow_runs
         SET status = ?2,
             mutation_plan_json = ?3,
             finished_at = ?4,
             duration_ms = ?5,
             total_tokens = ?6,
             cost_usd = ?7,
             failed_step_id = ?8,
             error_json = ?9,
             debug_thread_id = ?10,
             approval_id = ?11
         WHERE id = ?1",
        params![
            id,
            next.status.as_str(),
            mutation_plan_json,
            next.finished_at,
            duration_i64,
            tokens_i64,
            next.cost_usd,
            next.failed_step_id,
            error_json,
            next.debug_thread_id,
            next.approval_id,
        ],
    )
    .map_err(|err| map_sqlite_err("update flow_runs", &err))?;

    tx.execute(
        "UPDATE flows
         SET last_run_state = ?3
         WHERE project_slug = ?1 AND id = ?2 AND last_run_id = ?4",
        params![next.project_slug, next.flow_id, next.status.as_str(), id],
    )
    .map_err(|err| map_sqlite_err("sync flows.last_run_state", &err))?;

    let updated = get_flow_run_by_id(&tx, &id)?
        .ok_or_else(|| BridgeError::Storage("flow_run row vanished after update".to_string()))?;

    tx.commit()
        .map_err(|err| map_sqlite_err("commit update_flow_run tx", &err))?;
    Ok(updated)
}

pub(crate) fn list_flow_runs(
    conn: &Connection,
    filter: &FlowRunFilter,
) -> BridgeResult<Vec<FlowRun>> {
    if filter.limit == Some(0) {
        return Ok(Vec::new());
    }
    let limit = filter
        .limit
        .unwrap_or(DEFAULT_FLOW_RUN_LIMIT)
        .clamp(1, MAX_FLOW_RUN_LIMIT);

    let mut sql = format!("SELECT {FLOW_RUN_COLUMNS} FROM flow_runs WHERE 1 = 1");
    let mut values: Vec<SqlValue> = Vec::new();

    if let Some(slug) = filter
        .project_slug
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        sql.push_str(" AND project_slug = ?");
        values.push(SqlValue::Text(slug.to_ascii_lowercase()));
    }
    if let Some(flow_id) = filter
        .flow_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        sql.push_str(" AND flow_id = ?");
        values.push(SqlValue::Text(flow_id.to_string()));
    }
    if let Some(status) = filter.status {
        sql.push_str(" AND status = ?");
        values.push(SqlValue::Text(status.as_str().to_string()));
    }
    if let Some(is_dry_run) = filter.is_dry_run {
        sql.push_str(" AND is_dry_run = ?");
        values.push(SqlValue::Integer(bool_to_i64(is_dry_run)));
    }

    sql.push_str(" ORDER BY started_at DESC, rowid DESC LIMIT ?");
    values.push(SqlValue::Integer(usize_to_i64("limit", limit)?));

    let mut stmt = conn
        .prepare(&sql)
        .map_err(|err| map_sqlite_err("prepare list_flow_runs", &err))?;
    let rows = stmt
        .query_map(params_from_iter(values), |row| Ok(row_to_flow_run(row)))
        .map_err(|err| map_sqlite_err("query list_flow_runs", &err))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|err| map_sqlite_err("read flow_runs row", &err))??);
    }
    Ok(out)
}

fn list_step_events_for_run(conn: &Connection, run_id: &str) -> BridgeResult<Vec<FlowStepEvent>> {
    let mut stmt = conn
        .prepare(&format!(
            "SELECT {FLOW_STEP_EVENT_COLUMNS} FROM flow_step_events
             WHERE run_id = ?1
             ORDER BY seq ASC, rowid ASC"
        ))
        .map_err(|err| map_sqlite_err("prepare list_step_events_for_run", &err))?;
    let rows = stmt
        .query_map(params![run_id], |row| Ok(row_to_step_event(row)))
        .map_err(|err| map_sqlite_err("query list_step_events_for_run", &err))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|err| map_sqlite_err("read flow_step_events row", &err))??);
    }
    Ok(out)
}

pub(crate) fn get_flow_run_with_events(
    conn: &Connection,
    run_id: &str,
) -> BridgeResult<Option<FlowRunWithEvents>> {
    let id = run_id.trim();
    if id.is_empty() {
        return Ok(None);
    }
    let Some(run) = get_flow_run_by_id(conn, id)? else {
        return Ok(None);
    };
    let events = list_step_events_for_run(conn, id)?;
    Ok(Some(FlowRunWithEvents { run, events }))
}

struct PreparedStepEvent {
    run_id: String,
    step_id: String,
    block_id: String,
    attempt: u32,
    raw_inputs: Option<Value>,
    resolved_inputs: Option<Value>,
    output: Option<Value>,
    trace: Option<Value>,
    error: Option<FlowErrorInfo>,
    redacted_secrets: Vec<String>,
    raw_inputs_json: Option<String>,
    resolved_inputs_json: Option<String>,
    output_json: Option<String>,
    trace_json: Option<String>,
    error_json: Option<String>,
    redacted_secrets_json: String,
    duration_i64: Option<i64>,
    tokens_i64: i64,
    cost_usd: f64,
    child_run_id: Option<String>,
}

fn prepare_step_event(input: &AppendFlowStepEventInput) -> BridgeResult<PreparedStepEvent> {
    let run_id = validate_identifier("run_id", &input.run_id)?;
    let step_id = validate_identifier("step_id", &input.step_id)?;
    let block_id = validate_identifier("block_id", &input.block_id)?;
    let cost_usd = validate_cost_usd("cost_usd", input.cost_usd)?;
    let child_run_id = input
        .child_run_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| validate_identifier("child_run_id", s))
        .transpose()?;
    let attempt = input.attempt.max(1);
    if let Some(seq) = input.seq
        && seq < 1
    {
        return Err(BridgeError::InvalidInput(
            "flow step event seq must be >= 1".to_string(),
        ));
    }

    let mut redacted_secrets = Vec::new();
    for key in &input.redacted_secrets {
        push_unique_secret(&mut redacted_secrets, key);
    }

    let raw_inputs = input
        .raw_inputs
        .as_ref()
        .map(|v| redact_raw_inputs(v, "", &mut redacted_secrets));
    let resolved_inputs = input
        .resolved_inputs
        .as_ref()
        .map(|v| redact_value_with_label(v, "resolved_inputs", &mut redacted_secrets));
    let output = input
        .output
        .as_ref()
        .map(|v| redact_value_with_label(v, "output", &mut redacted_secrets));
    let trace = input
        .trace
        .as_ref()
        .map(|v| redact_value_with_label(v, "trace", &mut redacted_secrets));
    let error = input
        .error
        .as_ref()
        .map(|e| redact_error_info(e, &mut redacted_secrets));

    let raw_inputs_json = raw_inputs
        .as_ref()
        .map(|v| encode_json("flow_step_events.raw_inputs_json", v))
        .transpose()?;
    let resolved_inputs_json = resolved_inputs
        .as_ref()
        .map(|v| encode_json("flow_step_events.resolved_inputs_json", v))
        .transpose()?;
    let output_json = output
        .as_ref()
        .map(|v| encode_json("flow_step_events.output_json", v))
        .transpose()?;
    let trace_json = trace
        .as_ref()
        .map(|v| encode_json("flow_step_events.trace_json", v))
        .transpose()?;
    let error_json = error
        .as_ref()
        .map(|e| encode_json("flow_step_events.error_json", e))
        .transpose()?;
    let redacted_secrets_json =
        encode_json("flow_step_events.redacted_secrets_json", &redacted_secrets)?;
    let duration_i64 = input
        .duration_ms
        .map(|ms| u64_to_i64("flow_step_events.duration_ms", ms))
        .transpose()?;
    let tokens_i64 = u64_to_i64("flow_step_events.tokens_used", input.tokens_used)?;

    Ok(PreparedStepEvent {
        run_id,
        step_id,
        block_id,
        attempt,
        raw_inputs,
        resolved_inputs,
        output,
        trace,
        error,
        redacted_secrets,
        raw_inputs_json,
        resolved_inputs_json,
        output_json,
        trace_json,
        error_json,
        redacted_secrets_json,
        duration_i64,
        tokens_i64,
        cost_usd,
        child_run_id,
    })
}

pub(crate) fn append_flow_step_event(
    conn: &mut Connection,
    input: &AppendFlowStepEventInput,
) -> BridgeResult<(FlowStepEvent, String, String)> {
    let p = prepare_step_event(input)?;

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin append_flow_step_event tx", &err))?;

    let run = get_flow_run_by_id(&tx, &p.run_id)?
        .ok_or_else(|| BridgeError::NotFound(format!("flow run '{}'", p.run_id)))?;

    let seq = if let Some(explicit) = input.seq {
        explicit
    } else {
        let max_seq: i64 = tx
            .query_row(
                "SELECT COALESCE(MAX(seq), 0) FROM flow_step_events WHERE run_id = ?1",
                params![p.run_id],
                |row| row.get(0),
            )
            .map_err(|err| map_sqlite_err("read max flow_step_events seq", &err))?;
        max_seq.saturating_add(1)
    };

    let event_id = format!("fevt-{}", Uuid::new_v4());
    let created_at = now_rfc3339();

    tx.execute(
        "INSERT INTO flow_step_events (
            id, run_id, seq, step_id, block_id, state, attempt,
            raw_inputs_json, resolved_inputs_json, output_json, trace_json, error_json,
            redacted_secrets_json, duration_ms, tokens_used, cost_usd, created_at, child_run_id
         ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6, ?7,
            ?8, ?9, ?10, ?11, ?12,
            ?13, ?14, ?15, ?16, ?17, ?18
         )",
        params![
            event_id,
            p.run_id,
            seq,
            p.step_id,
            p.block_id,
            input.state.as_str(),
            i64::from(p.attempt),
            p.raw_inputs_json,
            p.resolved_inputs_json,
            p.output_json,
            p.trace_json,
            p.error_json,
            p.redacted_secrets_json,
            p.duration_i64,
            p.tokens_i64,
            p.cost_usd,
            created_at,
            p.child_run_id,
        ],
    )
    .map_err(|err| {
        if is_unique_violation(&err) {
            BridgeError::Conflict(format!(
                "flow step event sequence {seq} already exists for run '{}'",
                p.run_id
            ))
        } else {
            map_sqlite_err("insert flow_step_events", &err)
        }
    })?;

    if input.tokens_used > 0 || p.cost_usd > 0.0 {
        tx.execute(
            "UPDATE flow_runs
             SET total_tokens = total_tokens + ?2,
                 cost_usd = cost_usd + ?3
             WHERE id = ?1",
            params![p.run_id, p.tokens_i64, p.cost_usd],
        )
        .map_err(|err| map_sqlite_err("accumulate flow_runs token/cost totals", &err))?;
    }

    let event = FlowStepEvent {
        id: event_id,
        run_id: p.run_id,
        seq,
        step_id: p.step_id,
        block_id: p.block_id,
        state: input.state,
        attempt: p.attempt,
        raw_inputs: p.raw_inputs,
        resolved_inputs: p.resolved_inputs,
        output: p.output,
        trace: p.trace,
        error: p.error,
        redacted_secrets: p.redacted_secrets,
        duration_ms: input.duration_ms,
        tokens_used: input.tokens_used,
        cost_usd: p.cost_usd,
        child_run_id: p.child_run_id,
        created_at,
    };

    tx.commit()
        .map_err(|err| map_sqlite_err("commit append_flow_step_event tx", &err))?;
    Ok((event, run.project_slug, run.flow_id))
}

pub(crate) fn set_flow_run_debug_thread(
    conn: &mut Connection,
    run_id: &str,
    thread_id: &str,
) -> BridgeResult<FlowRun> {
    let id = validate_identifier("run_id", run_id)?;
    let tid = validate_identifier("thread_id", thread_id)?;

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin set_flow_run_debug_thread tx", &err))?;

    let _ = get_flow_run_by_id(&tx, &id)?
        .ok_or_else(|| BridgeError::NotFound(format!("flow run '{id}'")))?;

    tx.execute(
        "UPDATE flow_runs SET debug_thread_id = ?2 WHERE id = ?1",
        params![id, tid],
    )
    .map_err(|err| map_sqlite_err("update flow_runs.debug_thread_id", &err))?;

    let updated = get_flow_run_by_id(&tx, &id)?.ok_or_else(|| {
        BridgeError::Storage("flow_run row vanished after debug_thread update".to_string())
    })?;

    tx.commit()
        .map_err(|err| map_sqlite_err("commit set_flow_run_debug_thread tx", &err))?;
    Ok(updated)
}

pub(crate) fn build_flow_run_debug_context(
    conn: &Connection,
    run_id: &str,
    step_id: Option<&str>,
) -> BridgeResult<FlowDebugContext> {
    let id = validate_identifier("run_id", run_id)?;
    let Some(FlowRunWithEvents { run, events }) = get_flow_run_with_events(conn, &id)? else {
        return Err(BridgeError::NotFound(format!("flow run '{id}'")));
    };

    let (flow_name, raw_spec_yaml, flow_spec_opt, draft_blocks) =
        if let Some(flow) = get_flow(conn, &run.project_slug, &run.flow_id)? {
            (flow.name, flow.spec_yaml, Some(flow.spec), Vec::new())
        } else if let Some(draft) = get_flow_draft(conn, &run.flow_id)? {
            let yaml = render_flow_yaml(&draft.spec).unwrap_or_default();
            (
                draft.spec.name.clone(),
                yaml,
                Some(draft.spec),
                draft.draft_blocks,
            )
        } else {
            (run.flow_id.clone(), String::new(), None, Vec::new())
        };

    let target_step_id = step_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| run.failed_step_id.clone())
        .or_else(|| {
            events
                .iter()
                .rev()
                .find(|ev| ev.state == StepState::Failed || ev.error.is_some())
                .map(|ev| ev.step_id.clone())
        })
        .or_else(|| events.last().map(|ev| ev.step_id.clone()))
        .unwrap_or_else(|| "unknown".to_string());

    let failed_event = events
        .iter()
        .rev()
        .find(|ev| ev.step_id == target_step_id && ev.state == StepState::Failed)
        .or_else(|| events.iter().rev().find(|ev| ev.step_id == target_step_id))
        .cloned();

    let failed_step_spec = flow_spec_opt
        .as_ref()
        .and_then(|spec| find_step(&spec.steps, &target_step_id).cloned());

    let failed_block_id = failed_event
        .as_ref()
        .map(|ev| ev.block_id.clone())
        .or_else(|| failed_step_spec.as_ref().map(|step| step.use_block.clone()));

    let failed_block_markdown = match failed_block_id.as_deref() {
        Some(bid) => {
            let registry = build_project_registry(conn, &run.project_slug, &draft_blocks)?;
            registry
                .get_block(bid)
                .map(|block| redact_secrets(&block.markdown))
        }
        None => None,
    };

    let mut extra_redacted = Vec::new();
    let mut upstream_outputs = BTreeMap::new();
    let failed_seq_cutoff = failed_event.as_ref().map(|ev| ev.seq);

    for ev in &events {
        if ev.step_id == target_step_id {
            continue;
        }
        if let Some(cutoff) = failed_seq_cutoff
            && ev.seq > cutoff
        {
            continue;
        }
        if matches!(ev.state, StepState::Succeeded | StepState::Simulated)
            && let Some(ref output) = ev.output
        {
            let clean = redact_value_with_label(output, &ev.step_id, &mut extra_redacted);
            upstream_outputs.insert(ev.step_id.clone(), clean);
        }
    }

    let event_redacted_total: usize = events.iter().map(|ev| ev.redacted_secrets.len()).sum();
    let flow_spec_yaml = redact_secrets(&raw_spec_yaml);

    Ok(FlowDebugContext {
        run,
        flow_name,
        flow_spec_yaml,
        failed_step_id: target_step_id,
        failed_step_spec,
        failed_block_id,
        failed_block_markdown,
        failed_event,
        upstream_outputs,
        all_events: events,
        redacted_secrets_count: event_redacted_total.saturating_add(extra_redacted.len()),
    })
}

// --- Trigger State & Deduplication -------------------------------------------------------------

pub(crate) fn get_flow_trigger_state(
    conn: &Connection,
    flow_id: &str,
    trigger_key: &str,
) -> BridgeResult<Option<FlowTriggerState>> {
    let fid = flow_id.trim();
    let key = trigger_key.trim();
    if fid.is_empty() || key.is_empty() {
        return Ok(None);
    }
    conn.query_row(
        &format!(
            "SELECT {FLOW_TRIGGER_STATE_COLUMNS} FROM flow_trigger_state
             WHERE flow_id = ?1 AND trigger_key = ?2"
        ),
        params![fid, key],
        |row| Ok(row_to_trigger_state(row)),
    )
    .optional()
    .map_err(|err| map_sqlite_err("query flow_trigger_state", &err))?
    .transpose()
}

pub(crate) fn upsert_flow_trigger_state(
    conn: &mut Connection,
    state: &FlowTriggerState,
) -> BridgeResult<FlowTriggerState> {
    let flow_id = validate_identifier("flow_id", &state.flow_id)?;
    let trigger_key = validate_identifier("trigger_key", &state.trigger_key)?;
    let cursor_json = encode_json("flow_trigger_state.cursor_json", &state.cursor)?;
    let last_fired_at = state
        .last_fired_at
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let next_fire_at = state
        .next_fire_at
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let dedupe_key = state
        .dedupe_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin upsert_flow_trigger_state tx", &err))?;

    tx.execute(
        "INSERT INTO flow_trigger_state (
            flow_id, trigger_key, cursor_json, last_fired_at, next_fire_at, dedupe_key
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(flow_id, trigger_key) DO UPDATE SET
            cursor_json = excluded.cursor_json,
            last_fired_at = excluded.last_fired_at,
            next_fire_at = excluded.next_fire_at,
            dedupe_key = excluded.dedupe_key",
        params![
            flow_id,
            trigger_key,
            cursor_json,
            last_fired_at,
            next_fire_at,
            dedupe_key,
        ],
    )
    .map_err(|err| map_sqlite_err("upsert flow_trigger_state", &err))?;

    if let Some(ref dk) = dedupe_key {
        let fired_at = last_fired_at.clone().unwrap_or_else(now_rfc3339);
        tx.execute(
            "INSERT OR IGNORE INTO flow_trigger_fired_dedupes (flow_id, dedupe_key, fired_at)
             VALUES (?1, ?2, ?3)",
            params![flow_id, dk, fired_at],
        )
        .map_err(|err| map_sqlite_err("insert flow_trigger_fired_dedupes", &err))?;
    }

    let saved = get_flow_trigger_state(&tx, &flow_id, &trigger_key)?.ok_or_else(|| {
        BridgeError::Storage("flow_trigger_state row vanished after upsert".to_string())
    })?;

    tx.commit()
        .map_err(|err| map_sqlite_err("commit upsert_flow_trigger_state tx", &err))?;
    Ok(saved)
}

pub(crate) fn has_fired_flow_dedupe_key(
    conn: &Connection,
    flow_id: &str,
    dedupe_key: &str,
) -> BridgeResult<bool> {
    let fid = flow_id.trim();
    let dk = dedupe_key.trim();
    if fid.is_empty() || dk.is_empty() {
        return Ok(false);
    }
    let exists: i64 = conn
        .query_row(
            "SELECT EXISTS(
                SELECT 1 FROM flow_trigger_fired_dedupes
                WHERE flow_id = ?1 AND dedupe_key = ?2
             ) OR EXISTS(
                SELECT 1 FROM flow_trigger_state
                WHERE flow_id = ?1 AND dedupe_key = ?2
             )",
            params![fid, dk],
            |row| row.get(0),
        )
        .map_err(|err| map_sqlite_err("check flow dedupe key", &err))?;
    Ok(exists != 0)
}

// --- Needs-You Badge Counts --------------------------------------------------------------------

pub(crate) fn count_needs_you_flows(
    conn: &Connection,
    project_slug: Option<&str>,
) -> BridgeResult<FlowNeedsYouCounts> {
    let slug = project_slug
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(normalize_project_slug)
        .transpose()?;

    let (waiting_raw, failed_raw): (i64, i64) = if let Some(slug) = slug {
        let waiting: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM flow_runs
                 WHERE project_slug = ?1
                   AND is_dry_run = 0
                   AND status = 'waiting_approval'",
                params![slug],
                |row| row.get(0),
            )
            .map_err(|err| map_sqlite_err("count waiting_approval flow runs", &err))?;
        let failed: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM flow_runs r
                 WHERE r.project_slug = ?1
                   AND r.is_dry_run = 0
                   AND r.status = 'failed'
                   AND r.debug_thread_id IS NULL
                   AND NOT EXISTS (
                       SELECT 1 FROM flows f
                       WHERE f.project_slug = r.project_slug
                         AND f.id = r.flow_id
                         AND f.enabled = 0
                   )
                   AND NOT EXISTS (
                       SELECT 1 FROM flow_runs newer
                       WHERE newer.project_slug = r.project_slug
                         AND newer.flow_id = r.flow_id
                         AND newer.is_dry_run = 0
                         AND newer.status = 'succeeded'
                         AND (
                             newer.started_at > r.started_at
                             OR (newer.started_at = r.started_at AND newer.rowid > r.rowid)
                         )
                   )",
                params![slug],
                |row| row.get(0),
            )
            .map_err(|err| map_sqlite_err("count unacknowledged failed flow runs", &err))?;
        (waiting, failed)
    } else {
        let waiting: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM flow_runs
                 WHERE is_dry_run = 0
                   AND status = 'waiting_approval'",
                [],
                |row| row.get(0),
            )
            .map_err(|err| map_sqlite_err("count global waiting_approval flow runs", &err))?;
        let failed: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM flow_runs r
                 WHERE r.is_dry_run = 0
                   AND r.status = 'failed'
                   AND r.debug_thread_id IS NULL
                   AND NOT EXISTS (
                       SELECT 1 FROM flows f
                       WHERE f.project_slug = r.project_slug
                         AND f.id = r.flow_id
                         AND f.enabled = 0
                   )
                   AND NOT EXISTS (
                       SELECT 1 FROM flow_runs newer
                       WHERE newer.project_slug = r.project_slug
                         AND newer.flow_id = r.flow_id
                         AND newer.is_dry_run = 0
                         AND newer.status = 'succeeded'
                         AND (
                             newer.started_at > r.started_at
                             OR (newer.started_at = r.started_at AND newer.rowid > r.rowid)
                         )
                   )",
                [],
                |row| row.get(0),
            )
            .map_err(|err| map_sqlite_err("count global unacknowledged failed flow runs", &err))?;
        (waiting, failed)
    };

    let waiting_approval = i64_to_u64("waiting_approval", waiting_raw)?;
    let failed_runs = i64_to_u64("failed_runs", failed_raw)?;
    Ok(FlowNeedsYouCounts {
        waiting_approval,
        failed_runs,
        total: waiting_approval.saturating_add(failed_runs),
    })
}

// --- Daily Budget Usage, Last Real Trigger Event & Live Streaming Trace ------------------------

pub(crate) fn get_flow_daily_usage(
    conn: &Connection,
    project_slug: &str,
    flow_id: &str,
) -> BridgeResult<FlowUsageSummary> {
    let slug = normalize_project_slug(project_slug)?;
    let id = validate_identifier("flow_id", flow_id)?;
    let now = now_utc();
    let day_start = start_of_utc_day(now);
    let raw = load_daily_usage_for_flow(conn, &slug, &id, &day_start)?;
    let limits = get_flow_unhydrated(conn, &slug, &id)?
        .map_or_else(FlowLimitsConfig::default, |rec| rec.spec.limits);
    Ok(build_usage_summary(Some(&raw), &limits, now))
}

fn collect_flow_ids_for_trigger(
    conn: &Connection,
    project_slug: &str,
    trigger_id: &str,
) -> BridgeResult<BTreeSet<String>> {
    let mut matching = BTreeSet::new();
    let mut overridden_builtins = BTreeSet::new();
    let registry = embedded_registry()?;

    for mut rec in list_persisted_flows(conn, project_slug)? {
        normalize_persisted_builtin(&mut rec, registry);
        if rec.source == FlowSource::Builtin {
            overridden_builtins.insert(rec.id.clone());
            if let Some(ref bid) = rec.builtin_id {
                overridden_builtins.insert(bid.clone());
            }
        }
        if rec.trigger_kind == trigger_id {
            matching.insert(rec.id);
        }
    }

    for (spec, _) in registry.builtin_flows() {
        if overridden_builtins.contains(&spec.id) {
            continue;
        }
        if spec.trigger.use_block == trigger_id {
            matching.insert(spec.id);
        }
    }

    for rule in crate::autopilots::list_autopilot_rules(conn, Some(project_slug))? {
        let spec = autopilot_rule_to_flow_spec(&rule);
        if spec.trigger.use_block == trigger_id {
            matching.insert(spec.id);
        }
    }

    Ok(matching)
}

pub(crate) fn get_last_real_trigger_event(
    conn: &Connection,
    project_slug: &str,
    flow_id: &str,
    trigger_id: &str,
) -> BridgeResult<Option<FlowLastTriggerEvent>> {
    let slug = normalize_project_slug(project_slug)?;
    let fid = flow_id.trim();
    let tid = trigger_id.trim();

    if !fid.is_empty() {
        let direct: Option<(String, String, String, String)> = conn
            .query_row(
                "SELECT id, flow_id, started_at, trigger_payload_json
                 FROM flow_runs
                 WHERE project_slug = ?1
                   AND flow_id = ?2
                   AND is_dry_run = 0
                 ORDER BY started_at DESC, rowid DESC
                 LIMIT 1",
                params![slug, fid],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()
            .map_err(|err| map_sqlite_err("query last real trigger event by flow", &err))?;

        if let Some((run_id, matched_flow_id, fired_at, payload_json)) = direct {
            let resolved_trigger = if tid.is_empty() {
                get_flow_unhydrated(conn, &slug, &matched_flow_id)?
                    .map_or_else(|| "unknown".to_string(), |rec| rec.trigger_kind)
            } else {
                tid.to_string()
            };
            let payload: Value = decode_json("flow_runs.trigger_payload_json", &payload_json)?;
            return Ok(Some(FlowLastTriggerEvent {
                run_id,
                flow_id: matched_flow_id,
                trigger_id: resolved_trigger,
                fired_at,
                payload,
            }));
        }
    }

    if tid.is_empty() {
        return Ok(None);
    }

    let matching_flow_ids = collect_flow_ids_for_trigger(conn, &slug, tid)?;
    if matching_flow_ids.is_empty() {
        return Ok(None);
    }

    let placeholders = vec!["?"; matching_flow_ids.len()].join(", ");
    let sql = format!(
        "SELECT id, flow_id, started_at, trigger_payload_json
         FROM flow_runs
         WHERE project_slug = ?
           AND is_dry_run = 0
           AND flow_id IN ({placeholders})
         ORDER BY started_at DESC, rowid DESC
         LIMIT 1"
    );
    let mut values: Vec<SqlValue> = Vec::with_capacity(matching_flow_ids.len() + 1);
    values.push(SqlValue::Text(slug));
    for candidate_id in matching_flow_ids {
        values.push(SqlValue::Text(candidate_id));
    }

    let fallback: Option<(String, String, String, String)> = conn
        .query_row(&sql, params_from_iter(values), |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })
        .optional()
        .map_err(|err| map_sqlite_err("query last real trigger event by trigger_id", &err))?;

    match fallback {
        Some((run_id, matched_flow_id, fired_at, payload_json)) => {
            let payload: Value = decode_json("flow_runs.trigger_payload_json", &payload_json)?;
            Ok(Some(FlowLastTriggerEvent {
                run_id,
                flow_id: matched_flow_id,
                trigger_id: tid.to_string(),
                fired_at,
                payload,
            }))
        }
        None => Ok(None),
    }
}

pub(crate) fn append_flow_step_trace(
    conn: &mut Connection,
    run_id: &str,
    step_id: &str,
    entry: &Value,
) -> BridgeResult<(String, String, Value)> {
    let rid = validate_identifier("run_id", run_id)?;
    let sid = validate_identifier("step_id", step_id)?;

    let mut new_redacted = Vec::new();
    let redacted_entry = redact_value_with_label(entry, "trace", &mut new_redacted);

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin append_flow_step_trace tx", &err))?;

    let run = get_flow_run_by_id(&tx, &rid)?
        .ok_or_else(|| BridgeError::NotFound(format!("flow run '{rid}'")))?;

    let latest_event: Option<(String, Option<String>, String)> = tx
        .query_row(
            "SELECT id, trace_json, redacted_secrets_json
             FROM flow_step_events
             WHERE run_id = ?1 AND step_id = ?2
             ORDER BY seq DESC, rowid DESC
             LIMIT 1",
            params![rid, sid],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()
        .map_err(|err| map_sqlite_err("find latest flow_step_event for trace", &err))?;

    if let Some((event_id, existing_trace_raw, existing_secrets_raw)) = latest_event {
        let mut entries: Vec<Value> = match existing_trace_raw.as_deref() {
            None => Vec::new(),
            Some(raw) => match decode_json::<Value>("flow_step_events.trace_json", raw)? {
                Value::Null => Vec::new(),
                Value::Array(arr) => arr,
                other => vec![other],
            },
        };
        entries.push(redacted_entry.clone());

        let mut secrets: Vec<String> = decode_json(
            "flow_step_events.redacted_secrets_json",
            &existing_secrets_raw,
        )?;
        for key in &new_redacted {
            push_unique_secret(&mut secrets, key);
        }

        let next_trace_json = encode_json("flow_step_events.trace_json", &entries)?;
        let next_secrets_json = encode_json("flow_step_events.redacted_secrets_json", &secrets)?;
        tx.execute(
            "UPDATE flow_step_events
             SET trace_json = ?2, redacted_secrets_json = ?3
             WHERE id = ?1",
            params![event_id, next_trace_json, next_secrets_json],
        )
        .map_err(|err| map_sqlite_err("append trace entry to flow_step_events", &err))?;
    }

    tx.commit()
        .map_err(|err| map_sqlite_err("commit append_flow_step_trace tx", &err))?;
    Ok((run.project_slug, run.flow_id, redacted_entry))
}

// --- Closed-Loop Agent Fix Proposals -----------------------------------------------------------

fn redact_patch_ops(ops: &[FlowPatchOp]) -> BridgeResult<Vec<FlowPatchOp>> {
    let raw = serde_json::to_value(ops).map_err(|err| {
        BridgeError::Storage(format!("serialize flow_fix_proposals.ops_json: {err}"))
    })?;
    let mut ignored = Vec::new();
    let redacted = redact_raw_inputs(&raw, "", &mut ignored);
    serde_json::from_value(redacted).map_err(|err| {
        BridgeError::Storage(format!(
            "decode redacted flow_fix_proposals.ops_json: {err}"
        ))
    })
}

pub(crate) fn create_flow_fix_proposal(
    conn: &mut Connection,
    input: &CreateFlowFixProposalInput,
) -> BridgeResult<FlowFixProposal> {
    let project_slug = normalize_project_slug(&input.project_slug)?;
    let flow_id = validate_identifier("flow_id", &input.flow_id)?;
    let run_id = validate_identifier("run_id", &input.run_id)?;
    let id = match input.id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(explicit) => validate_identifier("proposal_id", explicit)?,
        None => format!("fprop-{}", Uuid::new_v4()),
    };
    let title = redact_secrets(require_non_empty("title", &input.title)?);
    let diagnosis = redact_secrets(input.diagnosis.trim());
    let thread_id = input
        .thread_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| validate_identifier("thread_id", s))
        .transpose()?;
    let failed_step_id = input
        .failed_step_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| validate_identifier("failed_step_id", s))
        .transpose()?;
    let clean_ops = redact_patch_ops(&input.ops)?;
    let ops_json = encode_json("flow_fix_proposals.ops_json", &clean_ops)?;
    let created_by = input.created_by.trim().to_string();
    let now = now_rfc3339();

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin create_flow_fix_proposal tx", &err))?;

    tx.execute(
        "INSERT INTO flow_fix_proposals (
            id, project_slug, flow_id, run_id, thread_id, failed_step_id,
            title, diagnosis, ops_json, status, dry_run_id, dry_run_summary,
            applied_run_id, created_by, created_at, updated_at
         ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6,
            ?7, ?8, ?9, 'proposed', NULL, NULL,
            NULL, ?10, ?11, ?11
         )",
        params![
            id,
            project_slug,
            flow_id,
            run_id,
            thread_id,
            failed_step_id,
            title,
            diagnosis,
            ops_json,
            created_by,
            now,
        ],
    )
    .map_err(|err| {
        if is_unique_violation(&err) {
            BridgeError::Conflict(format!("flow fix proposal '{id}' already exists"))
        } else {
            map_sqlite_err("insert flow_fix_proposals", &err)
        }
    })?;

    let created = get_flow_fix_proposal(&tx, &id)?.ok_or_else(|| {
        BridgeError::Storage("flow_fix_proposals row vanished after insert".to_string())
    })?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit create_flow_fix_proposal tx", &err))?;
    Ok(created)
}

pub(crate) fn get_flow_fix_proposal(
    conn: &Connection,
    proposal_id: &str,
) -> BridgeResult<Option<FlowFixProposal>> {
    let id = proposal_id.trim();
    if id.is_empty() {
        return Ok(None);
    }
    conn.query_row(
        &format!("SELECT {FLOW_FIX_PROPOSAL_COLUMNS} FROM flow_fix_proposals WHERE id = ?1"),
        params![id],
        |row| Ok(row_to_fix_proposal(row)),
    )
    .optional()
    .map_err(|err| map_sqlite_err("query flow_fix_proposals by id", &err))?
    .transpose()
}

pub(crate) fn list_flow_fix_proposals(
    conn: &Connection,
    project_slug: &str,
    flow_id: Option<&str>,
    run_id: Option<&str>,
) -> BridgeResult<Vec<FlowFixProposal>> {
    let slug = normalize_project_slug(project_slug)?;
    let mut sql = format!(
        "SELECT {FLOW_FIX_PROPOSAL_COLUMNS} FROM flow_fix_proposals WHERE project_slug = ?"
    );
    let mut values: Vec<SqlValue> = vec![SqlValue::Text(slug)];

    if let Some(fid) = flow_id.map(str::trim).filter(|s| !s.is_empty()) {
        sql.push_str(" AND flow_id = ?");
        values.push(SqlValue::Text(fid.to_string()));
    }
    if let Some(rid) = run_id.map(str::trim).filter(|s| !s.is_empty()) {
        sql.push_str(" AND run_id = ?");
        values.push(SqlValue::Text(rid.to_string()));
    }
    sql.push_str(" ORDER BY created_at DESC, rowid DESC");

    let mut stmt = conn
        .prepare(&sql)
        .map_err(|err| map_sqlite_err("prepare list_flow_fix_proposals", &err))?;
    let rows = stmt
        .query_map(params_from_iter(values), |row| Ok(row_to_fix_proposal(row)))
        .map_err(|err| map_sqlite_err("query list_flow_fix_proposals", &err))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|err| map_sqlite_err("read flow_fix_proposals row", &err))??);
    }
    Ok(out)
}

pub(crate) fn update_flow_fix_proposal(
    conn: &mut Connection,
    proposal_id: &str,
    patch: &UpdateFlowFixProposalInput,
) -> BridgeResult<FlowFixProposal> {
    let id = validate_identifier("proposal_id", proposal_id)?;

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin update_flow_fix_proposal tx", &err))?;

    let current = get_flow_fix_proposal(&tx, &id)?
        .ok_or_else(|| BridgeError::NotFound(format!("flow fix proposal '{id}'")))?;

    let status = patch.status.unwrap_or(current.status);
    let dry_run_id = merge_opt_trimmed(patch.dry_run_id.as_ref(), current.dry_run_id);
    let dry_run_summary =
        merge_opt_trimmed(patch.dry_run_summary.as_ref(), current.dry_run_summary)
            .map(|summary| redact_secrets(&summary));
    let applied_run_id = merge_opt_trimmed(patch.applied_run_id.as_ref(), current.applied_run_id);
    let now = now_rfc3339();

    tx.execute(
        "UPDATE flow_fix_proposals
         SET status = ?2,
             dry_run_id = ?3,
             dry_run_summary = ?4,
             applied_run_id = ?5,
             updated_at = ?6
         WHERE id = ?1",
        params![
            id,
            status.as_str(),
            dry_run_id,
            dry_run_summary,
            applied_run_id,
            now,
        ],
    )
    .map_err(|err| map_sqlite_err("update flow_fix_proposals", &err))?;

    let updated = get_flow_fix_proposal(&tx, &id)?.ok_or_else(|| {
        BridgeError::Storage("flow_fix_proposals row vanished after update".to_string())
    })?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit update_flow_fix_proposal tx", &err))?;
    Ok(updated)
}

// --- Pinned Test Fixtures ----------------------------------------------------------------------

pub(crate) fn create_flow_fixture(
    conn: &mut Connection,
    input: &CreateFlowFixtureInput,
) -> BridgeResult<FlowTestFixture> {
    let project_slug = normalize_project_slug(&input.project_slug)?;
    let flow_id = validate_identifier("flow_id", &input.flow_id)?;
    let trigger_id = validate_identifier("trigger_id", &input.trigger_id)?;
    let name = redact_secrets(require_non_empty("name", &input.name)?);
    let description = redact_secrets(input.description.trim());
    let id = match input.id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(explicit) => validate_identifier("fixture_id", explicit)?,
        None => format!("ffix-{}", Uuid::new_v4()),
    };
    let source_run_id = input
        .source_run_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| validate_identifier("source_run_id", s))
        .transpose()?;

    let mut redacted_keys = Vec::new();
    let redacted_payload = redact_value_with_label(
        &input.trigger_payload,
        "trigger_payload",
        &mut redacted_keys,
    );
    let trigger_payload_json =
        encode_json("flow_fixtures.trigger_payload_json", &redacted_payload)?;
    let created_by = input.created_by.trim().to_string();
    let created_at = now_rfc3339();

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin create_flow_fixture tx", &err))?;

    tx.execute(
        "INSERT INTO flow_fixtures (
            id, project_slug, flow_id, name, description, source_run_id,
            trigger_id, trigger_payload_json, expected_status, created_by, created_at
         ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6,
            ?7, ?8, ?9, ?10, ?11
         )",
        params![
            id,
            project_slug,
            flow_id,
            name,
            description,
            source_run_id,
            trigger_id,
            trigger_payload_json,
            input.expected_status.as_str(),
            created_by,
            created_at,
        ],
    )
    .map_err(|err| {
        if is_unique_violation(&err) {
            BridgeError::Conflict(format!("flow fixture '{id}' already exists"))
        } else {
            map_sqlite_err("insert flow_fixtures", &err)
        }
    })?;

    let created = get_flow_fixture(&tx, &id)?.ok_or_else(|| {
        BridgeError::Storage("flow_fixtures row vanished after insert".to_string())
    })?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit create_flow_fixture tx", &err))?;
    Ok(created)
}

pub(crate) fn list_flow_fixtures(
    conn: &Connection,
    project_slug: &str,
    flow_id: &str,
) -> BridgeResult<Vec<FlowTestFixture>> {
    let slug = normalize_project_slug(project_slug)?;
    let fid = flow_id.trim();
    if fid.is_empty() {
        return Ok(Vec::new());
    }
    let mut stmt = conn
        .prepare(&format!(
            "SELECT {FLOW_FIXTURE_COLUMNS} FROM flow_fixtures
             WHERE project_slug = ?1 AND flow_id = ?2
             ORDER BY created_at DESC, rowid DESC"
        ))
        .map_err(|err| map_sqlite_err("prepare list_flow_fixtures", &err))?;
    let rows = stmt
        .query_map(params![slug, fid], |row| Ok(row_to_fixture(row)))
        .map_err(|err| map_sqlite_err("query list_flow_fixtures", &err))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|err| map_sqlite_err("read flow_fixtures row", &err))??);
    }
    Ok(out)
}

pub(crate) fn get_flow_fixture(
    conn: &Connection,
    fixture_id: &str,
) -> BridgeResult<Option<FlowTestFixture>> {
    let id = fixture_id.trim();
    if id.is_empty() {
        return Ok(None);
    }
    conn.query_row(
        &format!("SELECT {FLOW_FIXTURE_COLUMNS} FROM flow_fixtures WHERE id = ?1"),
        params![id],
        |row| Ok(row_to_fixture(row)),
    )
    .optional()
    .map_err(|err| map_sqlite_err("query flow_fixtures by id", &err))?
    .transpose()
}

pub(crate) fn delete_flow_fixture(conn: &Connection, fixture_id: &str) -> BridgeResult<bool> {
    let id = fixture_id.trim();
    if id.is_empty() {
        return Ok(false);
    }
    let deleted = conn
        .execute("DELETE FROM flow_fixtures WHERE id = ?1", params![id])
        .map_err(|err| map_sqlite_err("delete flow_fixtures", &err))?;
    Ok(deleted > 0)
}

// --- Crystallization Samples & Nested Child Runs -----------------------------------------------

pub(crate) fn list_block_execution_samples(
    conn: &Connection,
    project_slug: &str,
    block_id: &str,
    limit: usize,
) -> BridgeResult<Vec<BlockExecutionSample>> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let slug = normalize_project_slug(project_slug)?;
    let bid = block_id.trim();
    if bid.is_empty() {
        return Ok(Vec::new());
    }
    let clamped = limit.clamp(1, MAX_FLOW_RUN_LIMIT);

    let mut stmt = conn
        .prepare(
            "SELECT e.run_id, e.step_id, e.resolved_inputs_json, e.output_json,
                    e.duration_ms, e.tokens_used, e.cost_usd, e.created_at
             FROM flow_step_events e
             INNER JOIN flow_runs r ON r.id = e.run_id
             WHERE r.project_slug = ?1
               AND r.is_dry_run = 0
               AND e.block_id = ?2
               AND e.state = 'succeeded'
               AND e.output_json IS NOT NULL
             ORDER BY e.created_at DESC, e.rowid DESC
             LIMIT ?3",
        )
        .map_err(|err| map_sqlite_err("prepare list_block_execution_samples", &err))?;

    let rows = stmt
        .query_map(params![slug, bid, usize_to_i64("limit", clamped)?], |row| {
            let run_id: String = row.get(0)?;
            let step_id: String = row.get(1)?;
            let resolved_raw: Option<String> = row.get(2)?;
            let output_raw: String = row.get(3)?;
            let duration_raw: Option<i64> = row.get(4)?;
            let tokens_raw: i64 = row.get(5)?;
            let cost_usd: f64 = row.get(6)?;
            let created_at: String = row.get(7)?;
            Ok((
                run_id,
                step_id,
                resolved_raw,
                output_raw,
                duration_raw,
                tokens_raw,
                cost_usd,
                created_at,
            ))
        })
        .map_err(|err| map_sqlite_err("query list_block_execution_samples", &err))?;

    let mut out = Vec::new();
    for row in rows {
        let (
            run_id,
            step_id,
            resolved_raw,
            output_raw,
            duration_raw,
            tokens_raw,
            cost_usd,
            created_at,
        ) = row.map_err(|err| map_sqlite_err("read block_execution_sample row", &err))?;

        let resolved_inputs = match resolved_raw.as_deref() {
            Some(raw) => decode_json::<Value>("flow_step_events.resolved_inputs_json", raw)?,
            None => Value::Null,
        };
        let output: Value = decode_json("flow_step_events.output_json", &output_raw)?;
        let duration_ms = duration_raw
            .map(|ms| i64_to_u64("flow_step_events.duration_ms", ms))
            .transpose()?;
        let tokens_used = i64_to_u64("flow_step_events.tokens_used", tokens_raw)?;

        out.push(BlockExecutionSample {
            run_id,
            step_id,
            resolved_inputs,
            output,
            duration_ms,
            tokens_used,
            cost_usd,
            created_at,
        });
    }
    Ok(out)
}

pub(crate) fn list_child_flow_runs(
    conn: &Connection,
    parent_run_id: &str,
) -> BridgeResult<Vec<FlowRun>> {
    let pid = parent_run_id.trim();
    if pid.is_empty() {
        return Ok(Vec::new());
    }
    let mut stmt = conn
        .prepare(&format!(
            "SELECT {FLOW_RUN_COLUMNS} FROM flow_runs
             WHERE parent_run_id = ?1
             ORDER BY started_at ASC, rowid ASC"
        ))
        .map_err(|err| map_sqlite_err("prepare list_child_flow_runs", &err))?;
    let rows = stmt
        .query_map(params![pid], |row| Ok(row_to_flow_run(row)))
        .map_err(|err| map_sqlite_err("query list_child_flow_runs", &err))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|err| map_sqlite_err("read child flow_runs row", &err))??);
    }
    Ok(out)
}
