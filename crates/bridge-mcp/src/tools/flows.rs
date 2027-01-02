//! MCP tool handlers for Bridge Flows (`bridge_flow_*`).
//!
//! Reads require project `Viewer` visibility; writes, runs, replays, debugging, and draft
//! mutations require [`require_owner_config_authority`] (matching Bridge's skill & autopilot
//! governance).

use std::collections::BTreeMap;

use bridge_core::{
    AgentRole, BlockCategory, BlockKind, BlockLayer, BridgeError, BridgeResult,
    CreateFlowDraftInput, CreateFlowFixProposalInput, CreateFlowFixtureInput, CreateThread,
    DraftActorKind, DraftBlockPromoteTarget, FlowDraft, FlowDraftStatus, FlowListFilter, FlowPack,
    FlowPackImportResult, FlowPatchOp, FlowRegistry, FlowRunState, FlowSource, FlowSpec,
    FlowStepNode, FlowTriggerSpec, MemberRole, MessageSource, PostMessage, SYSTEM_AUTHOR_ID,
    THREAD_CATEGORY_FLOWS, THREAD_TAG_FLOW_DRAFT, UpsertFlowBlockInput, UpsertFlowInput,
    diff_flow_runs, export_flow_pack, format_fix_proposal_marker, parse_block_markdown,
    parse_flow_yaml, render_block_markdown, render_flow_yaml, thread_channel, validate_flow_pack,
    validate_flow_spec,
};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::hooks::{CrystallizeBlockHookOptions, FlowDraftDryRunHookOptions, FlowRunHookOptions};
use crate::state::{McpCaller, McpState};
use crate::tools::config_authority::{
    infer_project, project_required, require_existing_project, require_owner_config_authority,
    require_readable_project,
};
use crate::tools::{parse_args, require_non_empty};

/// Normalizes flexible JSON patch operations (supporting both canonical [`FlowPatchOp`] and
/// frontend UI aliases like `index`, `to_index`, `lane`, `markdown`, `use`, `with`) against
/// `current_spec` into strict [`FlowPatchOp`] variants.
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] if an operation is malformed or unknown.
#[allow(clippy::too_many_lines)]
pub fn normalize_flow_patch_ops(
    raw_ops: &[Value],
    current_spec: &FlowSpec,
) -> BridgeResult<Vec<FlowPatchOp>> {
    let mut normalized = Vec::with_capacity(raw_ops.len());
    // Track a lightweight mutable mirror of `current_spec` so sequential `index` / `to_index`
    // operations within the same batch compute exact `after_step_id` anchors.
    let mut sim_spec = current_spec.clone();
    let mut sim_blocks = Vec::new();

    for raw in raw_ops {
        let Some(obj) = raw.as_object() else {
            return Err(BridgeError::InvalidInput(
                "each FlowPatchOp must be a JSON object".to_string(),
            ));
        };
        let op_name = obj
            .get("op")
            .and_then(Value::as_str)
            .map_or_default(str::trim);

        let parsed_op = match op_name {
            "set_trigger" => {
                let mut cloned = obj.clone();
                if !cloned.contains_key("trigger_id") && !cloned.contains_key("use") {
                    cloned.insert(
                        "trigger_id".to_string(),
                        Value::String(sim_spec.trigger.use_block.clone()),
                    );
                }
                serde_json::from_value::<FlowPatchOp>(Value::Object(cloned)).map_err(|err| {
                    BridgeError::InvalidInput(format!("invalid set_trigger: {err}"))
                })?
            }
            "insert_step" => {
                let step_val = obj.get("step").cloned().ok_or_else(|| {
                    BridgeError::InvalidInput("insert_step requires 'step'".to_string())
                })?;
                let step: FlowStepNode = serde_json::from_value(step_val)
                    .map_err(|err| BridgeError::InvalidInput(format!("invalid step: {err}")))?;
                let parent_step_id = opt_str(obj.get("parent_step_id"));
                let branch = opt_str(obj.get("branch")).or_else(|| opt_str(obj.get("lane")));
                let after_step_id = if let Some(after) = obj.get("after_step_id") {
                    after.as_str().map(ToString::to_string)
                } else if let Some(idx) = obj.get("index").and_then(Value::as_u64) {
                    let lane = lookup_lane(
                        &sim_spec.steps,
                        parent_step_id.as_deref(),
                        branch.as_deref(),
                    );
                    index_to_after_step_id(lane, usize::try_from(idx).unwrap_or(usize::MAX))
                } else {
                    None
                };
                FlowPatchOp::InsertStep {
                    step: Box::new(step),
                    parent_step_id,
                    branch,
                    after_step_id,
                }
            }
            "move_step" => {
                let step_id = opt_str(obj.get("step_id")).ok_or_else(|| {
                    BridgeError::InvalidInput("move_step requires 'step_id'".to_string())
                })?;
                let target_parent_id = opt_str(obj.get("target_parent_id"))
                    .or_else(|| opt_str(obj.get("parent_step_id")));
                let branch = opt_str(obj.get("branch")).or_else(|| opt_str(obj.get("lane")));
                let after_step_id = if let Some(after) = obj.get("after_step_id") {
                    after.as_str().map(ToString::to_string)
                } else if let Some(idx) = obj.get("to_index").and_then(Value::as_u64) {
                    let lane = lookup_lane(
                        &sim_spec.steps,
                        target_parent_id.as_deref(),
                        branch.as_deref(),
                    );
                    let remaining: Vec<&FlowStepNode> =
                        lane.iter().filter(|s| s.id != step_id).collect();
                    let target_idx = usize::try_from(idx).unwrap_or(usize::MAX);
                    if target_idx == 0 {
                        Some(String::new())
                    } else {
                        remaining
                            .get(target_idx.saturating_sub(1))
                            .map(|s| s.id.clone())
                    }
                } else {
                    None
                };
                FlowPatchOp::MoveStep {
                    step_id,
                    target_parent_id,
                    branch,
                    after_step_id,
                }
            }
            "upsert_draft_block" => {
                let block_markdown = opt_str(obj.get("block_markdown"))
                    .or_else(|| opt_str(obj.get("markdown")))
                    .or_else(|| {
                        obj.get("block").and_then(|b| {
                            serde_json::from_value::<bridge_core::FlowBlockDefinition>(b.clone())
                                .ok()
                                .and_then(|def| bridge_core::render_block_markdown(&def).ok())
                        })
                    })
                    .ok_or_else(|| {
                        BridgeError::InvalidInput(
                            "upsert_draft_block requires 'block_markdown' or 'markdown'"
                                .to_string(),
                        )
                    })?;
                let promote_target = obj
                    .get("promote_target")
                    .cloned()
                    .map(serde_json::from_value::<DraftBlockPromoteTarget>)
                    .transpose()
                    .map_err(|err| {
                        BridgeError::InvalidInput(format!("invalid promote_target: {err}"))
                    })?;
                FlowPatchOp::UpsertDraftBlock {
                    block_markdown,
                    promote_target,
                }
            }
            _ => serde_json::from_value::<FlowPatchOp>(raw.clone())
                .map_err(|err| BridgeError::InvalidInput(format!("invalid FlowPatchOp: {err}")))?,
        };

        if let Ok((next_spec, next_blocks, _)) = bridge_core::apply_flow_patch(
            &sim_spec,
            &sim_blocks,
            std::slice::from_ref(&parsed_op),
            1,
            DraftActorKind::System,
            SYSTEM_AUTHOR_ID,
        ) {
            sim_spec = next_spec;
            sim_blocks = next_blocks;
        }
        normalized.push(parsed_op);
    }
    Ok(normalized)
}

fn opt_str(val: Option<&Value>) -> Option<String> {
    val.and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn index_to_after_step_id(lane: &[FlowStepNode], index: usize) -> Option<String> {
    if index == 0 {
        Some(String::new())
    } else {
        lane.get(index.saturating_sub(1)).map(|s| s.id.clone())
    }
}

fn lookup_lane<'a>(
    root: &'a [FlowStepNode],
    parent_step_id: Option<&str>,
    branch: Option<&str>,
) -> &'a [FlowStepNode] {
    let Some(parent_id) = parent_step_id else {
        return root;
    };
    let Some(parent) = bridge_core::find_step(root, parent_id) else {
        return &[];
    };
    let lane_key = branch.map_or("then", str::trim);
    match lane_key {
        "body" => &parent.body,
        "try" => &parent.try_steps,
        "catch" => &parent.catch_steps,
        "finally" => &parent.finally_steps,
        "default" => &parent.default_branch,
        other => {
            if let Some(case_name) = other.strip_prefix("case:") {
                parent.cases.get(case_name).map_or(&[], Vec::as_slice)
            } else {
                let branch_name = other.strip_prefix("branch:").unwrap_or(other);
                parent.branches.get(branch_name).map_or(&[], Vec::as_slice)
            }
        }
    }
}

async fn load_registry_for_project(
    state: &McpState,
    project_slug: &str,
    draft: Option<&FlowDraft>,
) -> BridgeResult<FlowRegistry> {
    let mut reg = FlowRegistry::load_embedded()?;
    let stored = state.store.list_flow_blocks(project_slug, None).await?;
    reg.overlay_stored_blocks(&stored);
    if let Some(d) = draft {
        reg.overlay_draft_blocks(&d.draft_blocks);
    }
    Ok(reg)
}

// ---------------------------------------------------------------------------
// 1. bridge_flow_list
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct FlowListArgs {
    #[serde(default, alias = "project_slug")]
    project: Option<String>,
    #[serde(default)]
    filter: Option<String>,
}

pub(crate) async fn handle_flow_list(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: FlowListArgs = parse_args(raw)?;
    let slug = infer_project(state, caller, args.project.as_deref())
        .await?
        .ok_or_else(project_required)?;
    require_readable_project(state, caller, &slug).await?;
    let filter = args
        .filter
        .as_deref()
        .map_or(Ok(FlowListFilter::All), str::parse)?;
    let flows = state.store.list_flows(&slug, filter).await?;
    let drafts = state.store.list_active_flow_drafts(&slug).await?;
    let needs_you = state.store.count_needs_you_flows(Some(&slug)).await?;
    Ok(json!({
        "project_slug": slug,
        "filter": filter.as_str(),
        "count": flows.len(),
        "flows": flows,
        "drafts": drafts,
        "needs_you": needs_you,
    }))
}

// ---------------------------------------------------------------------------
// 2. bridge_flow_get
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct FlowGetArgs {
    #[serde(default, alias = "project_slug")]
    project: Option<String>,
    #[serde(default, alias = "id")]
    flow_id: Option<String>,
}

pub(crate) async fn handle_flow_get(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: FlowGetArgs = parse_args(raw)?;
    let slug = infer_project(state, caller, args.project.as_deref())
        .await?
        .ok_or_else(project_required)?;
    require_readable_project(state, caller, &slug).await?;
    let flow_id = require_non_empty("flow_id", args.flow_id.as_deref().unwrap_or_default())?;
    let flow = state
        .store
        .get_flow(&slug, &flow_id)
        .await?
        .ok_or_else(|| BridgeError::NotFound(format!("flow '{flow_id}' in project '{slug}'")))?;
    Ok(json!({ "flow": flow }))
}

// ---------------------------------------------------------------------------
// 3. bridge_flow_upsert
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct FlowUpsertArgs {
    #[serde(default, alias = "project_slug")]
    project: Option<String>,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    spec: Option<FlowSpec>,
    #[serde(default)]
    spec_yaml: Option<String>,
    #[serde(default)]
    enabled: Option<bool>,
}

pub(crate) async fn handle_flow_upsert(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: FlowUpsertArgs = parse_args(raw)?;
    let slug = infer_project(state, caller, args.project.as_deref())
        .await?
        .ok_or_else(project_required)?;
    require_owner_config_authority(state, caller, Some(&slug)).await?;
    require_existing_project(state, &slug).await?;

    let mut spec = match (args.spec, args.spec_yaml.as_deref()) {
        (Some(spec), _) => spec,
        (None, Some(yaml)) => parse_flow_yaml(yaml)?,
        (None, None) => {
            return Err(BridgeError::InvalidInput(
                "either 'spec' or 'spec_yaml' is required".to_string(),
            ));
        }
    };
    if let Some(id) = args.id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        spec.id = id.to_string();
    }
    if let Some(name) = args
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        spec.name = name.to_string();
    }
    if let Some(desc) = args.description.as_deref() {
        spec.description = desc.trim().to_string();
    }
    if let Some(enabled) = args.enabled {
        spec.enabled = enabled;
    }
    spec.project_slug = Some(slug.clone());

    let reg = load_registry_for_project(state, &slug, None).await?;
    let validation = validate_flow_spec(&spec, reg.blocks_map());
    let spec_yaml = args.spec_yaml.unwrap_or(render_flow_yaml(&spec)?);
    let flow = state
        .store
        .upsert_flow(UpsertFlowInput {
            id: Some(spec.id.clone()),
            project_slug: slug,
            name: Some(spec.name.clone()),
            description: Some(spec.description.clone()),
            spec_yaml: Some(spec_yaml),
            spec,
            source: FlowSource::User,
            builtin_id: None,
            enabled: args.enabled,
            created_by: require_non_empty("created_by", &caller.agent_id)?,
        })
        .await?;
    Ok(json!({ "flow": flow, "validation": validation }))
}

// ---------------------------------------------------------------------------
// 4. bridge_flow_run
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct FlowRunArgs {
    #[serde(default, alias = "project_slug")]
    project: Option<String>,
    #[serde(default, alias = "id")]
    flow_id: Option<String>,
    #[serde(default)]
    dry_run: bool,
    #[serde(default)]
    inputs: Option<Value>,
    #[serde(default)]
    use_last_real_event: bool,
    #[serde(default)]
    replay_trigger_from_run_id: Option<String>,
    #[serde(default)]
    override_budget: bool,
}

pub(crate) async fn handle_flow_run(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: FlowRunArgs = parse_args(raw)?;
    let slug = infer_project(state, caller, args.project.as_deref())
        .await?
        .ok_or_else(project_required)?;
    require_owner_config_authority(state, caller, Some(&slug)).await?;
    require_existing_project(state, &slug).await?;
    let flow_id = require_non_empty("flow_id", args.flow_id.as_deref().unwrap_or_default())?;
    let result = state
        .flow_hooks()
        .run_flow(
            &slug,
            &flow_id,
            &caller.agent_id,
            FlowRunHookOptions {
                dry_run: args.dry_run,
                inputs: args.inputs.unwrap_or_else(|| json!({})),
                use_last_real_event: args.use_last_real_event,
                replay_trigger_from_run_id: args.replay_trigger_from_run_id,
                override_budget: args.override_budget,
            },
        )
        .await?;
    Ok(run_detail_json(&result))
}

// ---------------------------------------------------------------------------
// 5. bridge_flow_run_inspect
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FlowRunInspectArgs {
    run_id: String,
    #[serde(default)]
    step_id: Option<String>,
}

pub(crate) async fn handle_flow_run_inspect(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: FlowRunInspectArgs = parse_args(raw)?;
    let run_id = require_non_empty("run_id", &args.run_id)?;
    let detail = state
        .store
        .get_flow_run_with_events(&run_id)
        .await?
        .ok_or_else(|| BridgeError::NotFound(format!("flow run '{run_id}'")))?;
    if !caller
        .reach(MemberRole::Viewer)
        .includes(&detail.run.project_slug)
    {
        return Err(BridgeError::Forbidden);
    }
    let events = match args
        .step_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(target_step) => detail
            .events
            .into_iter()
            .filter(|ev| ev.step_id == target_step)
            .collect(),
        None => detail.events,
    };
    Ok(json!({
        "run": detail.run,
        "events": events,
    }))
}

// ---------------------------------------------------------------------------
// 6. bridge_flow_run_replay
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FlowRunReplayArgs {
    run_id: String,
    from_step_id: String,
    #[serde(default)]
    input_overrides: Option<Value>,
    #[serde(default)]
    dry_run: bool,
}

pub(crate) async fn handle_flow_run_replay(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: FlowRunReplayArgs = parse_args(raw)?;
    let run_id = require_non_empty("run_id", &args.run_id)?;
    let from_step_id = require_non_empty("from_step_id", &args.from_step_id)?;
    let existing = state
        .store
        .get_flow_run_with_events(&run_id)
        .await?
        .ok_or_else(|| BridgeError::NotFound(format!("flow run '{run_id}'")))?;
    require_owner_config_authority(state, caller, Some(&existing.run.project_slug)).await?;
    let result = state
        .flow_hooks()
        .replay_flow_run(
            &run_id,
            &from_step_id,
            args.input_overrides,
            args.dry_run,
            &caller.agent_id,
        )
        .await?;
    Ok(json!({
        "run": result.run,
        "events": result.events,
    }))
}

// ---------------------------------------------------------------------------
// 7. bridge_flow_run_debug ("Debug with Agent")
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FlowRunDebugArgs {
    run_id: String,
    #[serde(default)]
    step_id: Option<String>,
    #[serde(default)]
    agent_id: Option<String>,
    #[serde(default)]
    force_new: bool,
    #[serde(default)]
    note: Option<String>,
}

pub(crate) async fn handle_flow_run_debug(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: FlowRunDebugArgs = parse_args(raw)?;
    let run_id = require_non_empty("run_id", &args.run_id)?;
    let existing = state
        .store
        .get_flow_run_with_events(&run_id)
        .await?
        .ok_or_else(|| BridgeError::NotFound(format!("flow run '{run_id}'")))?;
    require_owner_config_authority(state, caller, Some(&existing.run.project_slug)).await?;

    state
        .flow_hooks()
        .debug_flow_run(
            &run_id,
            args.step_id.as_deref(),
            args.agent_id.as_deref(),
            args.force_new,
            args.note.as_deref(),
            &caller.agent_id,
        )
        .await
}

// ---------------------------------------------------------------------------
// 8. bridge_flow_block_list
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct FlowBlockListArgs {
    #[serde(default, alias = "project_slug")]
    project: Option<String>,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    category: Option<String>,
    #[serde(default)]
    draft_id: Option<String>,
}

pub(crate) async fn handle_flow_block_list(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: FlowBlockListArgs = parse_args(raw)?;
    let slug = infer_project(state, caller, args.project.as_deref()).await?;
    if let Some(ref project) = slug {
        require_readable_project(state, caller, project).await?;
    }
    let kind = args
        .kind
        .as_deref()
        .map(str::parse::<BlockKind>)
        .transpose()?;
    let category_filter = args
        .category
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);

    let draft = if let Some(ref did) = args.draft_id {
        let found = state.store.get_flow_draft(did).await?;
        if let Some(ref d) = found {
            require_readable_project(state, caller, &d.project_slug).await?;
            if let Some(ref project) = slug
                && d.project_slug != *project
            {
                return Err(BridgeError::Forbidden);
            }
        }
        found
    } else {
        None
    };

    let mut reg = FlowRegistry::load_embedded()?;
    if let Some(ref project) = slug {
        let stored = state.store.list_flow_blocks(project, None).await?;
        reg.overlay_stored_blocks(&stored);
    }
    if let Some(ref d) = draft {
        reg.overlay_draft_blocks(&d.draft_blocks);
    }

    let mut blocks = reg.list_blocks(kind);
    if let Some(ref cat) = category_filter {
        blocks.retain(|b| b.category.as_str() == cat);
    }
    Ok(json!({
        "count": blocks.len(),
        "blocks": blocks,
    }))
}

// ---------------------------------------------------------------------------
// 9. bridge_flow_block_upsert
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FlowBlockUpsertArgs {
    #[serde(default, alias = "project_slug")]
    project: Option<String>,
    markdown: String,
}

pub(crate) async fn handle_flow_block_upsert(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: FlowBlockUpsertArgs = parse_args(raw)?;
    let slug = infer_project(state, caller, args.project.as_deref())
        .await?
        .ok_or_else(project_required)?;
    require_owner_config_authority(state, caller, Some(&slug)).await?;
    require_existing_project(state, &slug).await?;

    let mut def = parse_block_markdown(&args.markdown)?;
    let embedded = FlowRegistry::load_embedded()?;
    if embedded.get_block(&def.id).is_some_and(|b| b.sealed) {
        return Err(BridgeError::Forbidden);
    }
    def.source = BlockLayer::ProjectDb;
    let stored = state
        .store
        .upsert_flow_block(UpsertFlowBlockInput {
            project_slug: slug,
            markdown: args.markdown,
            definition: def,
            source: Some(BlockLayer::ProjectDb),
        })
        .await?;
    Ok(json!({
        "block": stored.definition,
        "stored": stored,
    }))
}

// ---------------------------------------------------------------------------
// 10. bridge_flow_block_test
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct FlowBlockTestArgs {
    #[serde(default, alias = "project_slug")]
    project: Option<String>,
    #[serde(default)]
    block_id: Option<String>,
    #[serde(default)]
    markdown: Option<String>,
    #[serde(default)]
    inputs: Option<Value>,
    #[serde(default = "default_true")]
    dry_run: bool,
}

const fn default_true() -> bool {
    true
}

pub(crate) async fn handle_flow_block_test(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: FlowBlockTestArgs = parse_args(raw)?;
    let slug = infer_project(state, caller, args.project.as_deref())
        .await?
        .unwrap_or_else(|| "default".to_string());
    require_owner_config_authority(state, caller, Some(&slug)).await?;
    state
        .flow_hooks()
        .test_flow_block(
            &slug,
            args.block_id.as_deref(),
            args.markdown.as_deref(),
            args.inputs.unwrap_or_else(|| json!({})),
            args.dry_run,
            &caller.agent_id,
        )
        .await
}

// ---------------------------------------------------------------------------
// 11. bridge_flow_draft_create
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct FlowDraftCreateArgs {
    #[serde(default, alias = "project_slug")]
    project: Option<String>,
    #[serde(default)]
    flow_id: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    prompt: Option<String>,
    #[serde(default)]
    agent_id: Option<String>,
    #[serde(default)]
    spec: Option<FlowSpec>,
}

#[allow(clippy::too_many_lines)]
pub(crate) async fn handle_flow_draft_create(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: FlowDraftCreateArgs = parse_args(raw)?;
    let slug = infer_project(state, caller, args.project.as_deref())
        .await?
        .ok_or_else(project_required)?;
    require_owner_config_authority(state, caller, Some(&slug)).await?;
    require_existing_project(state, &slug).await?;

    let spec = if let Some(mut provided) = args.spec {
        provided.project_slug = Some(slug.clone());
        provided
    } else if let Some(ref fid) = args.flow_id {
        let existing = state
            .store
            .get_flow(&slug, fid)
            .await?
            .ok_or_else(|| BridgeError::NotFound(format!("flow '{fid}'")))?;
        let mut s = existing.spec;
        if let Some(n) = args
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            s.name = n.to_string();
        }
        s
    } else {
        let draft_slug = format!("flow-{}", &Uuid::new_v4().simple().to_string()[..8]);
        let name = args
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Untitled Flow")
            .to_string();
        FlowSpec {
            schema: bridge_core::FLOW_SCHEMA_V1.to_string(),
            id: draft_slug,
            version: "1.0.0".to_string(),
            name,
            description: args.prompt.clone().unwrap_or_default(),
            project_slug: Some(slug.clone()),
            enabled: true,
            source: FlowSource::User,
            builtin_id: None,
            category: Some(BlockCategory::Custom),
            toolchain: None,
            tags: Vec::new(),
            concurrency: bridge_core::FlowConcurrencyConfig::default(),
            limits: bridge_core::FlowLimitsConfig::default(),
            trigger: FlowTriggerSpec {
                use_block: "manual.run".to_string(),
                with: BTreeMap::new(),
            },
            steps: Vec::new(),
        }
    };

    let mut draft = state
        .store
        .create_flow_draft(CreateFlowDraftInput {
            project_slug: slug.clone(),
            flow_id: args.flow_id.clone(),
            thread_id: None,
            assigned_agent_id: args.agent_id.clone(),
            spec: spec.clone(),
            draft_blocks: Vec::new(),
            created_by: require_non_empty("created_by", &caller.agent_id)?,
        })
        .await?;

    let thread_title = format!("Flow Draft: {}", spec.name);
    let thread_body = args
        .prompt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(
            || {
                format!(
                    "Conversational drafting session for Flow `{}` (`{}`).",
                    spec.name, draft.id
                )
            },
            ToString::to_string,
        );
    let thread = state
        .store
        .create_thread(CreateThread {
            project_slug: slug.clone(),
            title: thread_title,
            body: thread_body.clone(),
            category: Some(THREAD_CATEGORY_FLOWS.to_string()),
            author_id: caller.agent_id.clone(),
            author_model: caller.model.clone(),
            tags: vec![THREAD_TAG_FLOW_DRAFT.to_string(), draft.id.clone()],
            pinned: false,
        })
        .await?;
    draft = state
        .store
        .set_flow_draft_thread_id(&draft.id, &thread.id)
        .await?;

    let mut message_seq = None;
    if let Some(prompt) = args
        .prompt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let mention_prefix = args
            .agent_id
            .as_deref()
            .map(str::trim)
            .filter(|a| !a.is_empty())
            .map_or_else(String::new, |a| format!("@{} ", a.trim_start_matches('@')));
        let mentions = args
            .agent_id
            .as_deref()
            .map(str::trim)
            .filter(|a| !a.is_empty())
            .map_or_default(|a| vec![a.trim_start_matches('@').to_string()]);
        let body = format!(
            "{mention_prefix}[Flow Draft `{}` · r{}] {prompt}\n\nUse `bridge_flow_block_list` and `bridge_flow_draft_patch(draft_id=\"{}\", base_revision={})` to construct and refine this Flow.",
            draft.id, draft.revision, draft.id, draft.revision
        );
        let msg = state
            .store
            .post_message(PostMessage {
                project_slug: slug,
                channel: thread_channel(&thread.id),
                author_id: caller.agent_id.clone(),
                author_display: None,
                author_role: Some(caller.role),
                body,
                mentions,
                source: caller.message_source(),
                external_ref: Some(format!("flow-draft-init:{}", draft.id)),
            })
            .await?;
        message_seq = Some(msg.seq);
    }

    Ok(json!({
        "draft": draft,
        "thread_id": thread.id,
        "message_seq": message_seq,
    }))
}

// ---------------------------------------------------------------------------
// 12. bridge_flow_draft_get
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FlowDraftGetArgs {
    draft_id: String,
}

pub(crate) async fn handle_flow_draft_get(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: FlowDraftGetArgs = parse_args(raw)?;
    let draft_id = require_non_empty("draft_id", &args.draft_id)?;
    let draft = state
        .store
        .get_flow_draft(&draft_id)
        .await?
        .ok_or_else(|| BridgeError::NotFound(format!("flow draft '{draft_id}'")))?;
    if !caller
        .reach(MemberRole::Viewer)
        .includes(&draft.project_slug)
    {
        return Err(BridgeError::Forbidden);
    }
    Ok(json!({ "draft": draft }))
}

// ---------------------------------------------------------------------------
// 13. bridge_flow_draft_patch
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FlowDraftPatchArgs {
    draft_id: String,
    base_revision: u64,
    ops: Vec<Value>,
    #[serde(default)]
    source: Option<DraftActorKind>,
}

pub(crate) async fn handle_flow_draft_patch(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: FlowDraftPatchArgs = parse_args(raw)?;
    let draft_id = require_non_empty("draft_id", &args.draft_id)?;
    let existing = state
        .store
        .get_flow_draft(&draft_id)
        .await?
        .ok_or_else(|| BridgeError::NotFound(format!("flow draft '{draft_id}'")))?;
    require_owner_config_authority(state, caller, Some(&existing.project_slug)).await?;

    let ops = normalize_flow_patch_ops(&args.ops, &existing.spec)?;
    let actor_kind = args.source.unwrap_or(DraftActorKind::Agent);
    let (draft, summary) = state
        .store
        .apply_flow_draft_patch(
            &draft_id,
            args.base_revision,
            &ops,
            actor_kind,
            &caller.agent_id,
        )
        .await?;

    if actor_kind == DraftActorKind::Human
        && let Some(ref thread_id) = draft.thread_id
    {
        let note = bridge_core::format_canvas_edit_note(&summary);
        let _ = state
            .store
            .post_message(PostMessage {
                project_slug: draft.project_slug.clone(),
                channel: thread_channel(thread_id),
                author_id: SYSTEM_AUTHOR_ID.to_string(),
                author_display: Some("Flow Canvas".to_string()),
                author_role: Some(AgentRole::Agent),
                body: note,
                mentions: Vec::new(),
                source: MessageSource::System,
                external_ref: Some(format!(
                    "{}{}:r{}",
                    bridge_core::FLOW_DRAFT_EDIT_EXTERNAL_REF_PREFIX,
                    draft.id,
                    draft.revision
                )),
            })
            .await;
    }

    Ok(json!({
        "draft": draft,
        "patch_summary": summary,
    }))
}

// ---------------------------------------------------------------------------
// 14. bridge_flow_draft_dry_run
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FlowDraftDryRunArgs {
    draft_id: String,
    #[serde(default)]
    inputs: Option<Value>,
    #[serde(default)]
    use_last_real_event: bool,
    #[serde(default)]
    replay_trigger_from_run_id: Option<String>,
}

pub(crate) async fn handle_flow_draft_dry_run(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: FlowDraftDryRunArgs = parse_args(raw)?;
    let draft_id = require_non_empty("draft_id", &args.draft_id)?;
    let existing = state
        .store
        .get_flow_draft(&draft_id)
        .await?
        .ok_or_else(|| BridgeError::NotFound(format!("flow draft '{draft_id}'")))?;
    require_owner_config_authority(state, caller, Some(&existing.project_slug)).await?;

    let result = state
        .flow_hooks()
        .dry_run_draft(
            &draft_id,
            &caller.agent_id,
            FlowDraftDryRunHookOptions {
                inputs: args.inputs.unwrap_or_else(|| json!({})),
                use_last_real_event: args.use_last_real_event,
                replay_trigger_from_run_id: args.replay_trigger_from_run_id,
            },
        )
        .await?;
    Ok(run_detail_json(&result))
}

fn run_detail_json(result: &bridge_core::FlowRunWithEvents) -> Value {
    let meta = result.run.trigger_payload.get("_meta");
    let replayed_from = meta
        .and_then(|m| m.get("replayed_from_run_id"))
        .and_then(Value::as_str);
    let replayed_at = meta
        .and_then(|m| m.get("replayed_event_at"))
        .and_then(Value::as_str);
    let mut obj = serde_json::Map::new();
    obj.insert(
        "run".to_string(),
        serde_json::to_value(&result.run).unwrap_or(Value::Null),
    );
    obj.insert(
        "events".to_string(),
        serde_json::to_value(&result.events).unwrap_or_else(|_| json!([])),
    );
    if let Some(rid) = replayed_from {
        obj.insert(
            "replayed_from_run_id".to_string(),
            Value::String(rid.to_string()),
        );
    }
    if let Some(at) = replayed_at {
        obj.insert(
            "replayed_event_at".to_string(),
            Value::String(at.to_string()),
        );
    }
    Value::Object(obj)
}

// ---------------------------------------------------------------------------
// 15. bridge_flow_draft_publish
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FlowDraftPublishArgs {
    draft_id: String,
    #[serde(default = "default_true")]
    enable: bool,
    #[serde(default = "default_true")]
    promote_blocks: bool,
}

pub(crate) async fn handle_flow_draft_publish(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: FlowDraftPublishArgs = parse_args(raw)?;
    let draft_id = require_non_empty("draft_id", &args.draft_id)?;
    let draft = state
        .store
        .get_flow_draft(&draft_id)
        .await?
        .ok_or_else(|| BridgeError::NotFound(format!("flow draft '{draft_id}'")))?;
    require_owner_config_authority(state, caller, Some(&draft.project_slug)).await?;
    if draft.status != FlowDraftStatus::Active {
        return Err(BridgeError::Conflict(format!(
            "draft '{draft_id}' cannot be published from status '{}'",
            draft.status
        )));
    }

    let reg = load_registry_for_project(state, &draft.project_slug, Some(&draft)).await?;
    let report = validate_flow_spec(&draft.spec, reg.blocks_map());
    if !report.valid {
        let errs: Vec<String> = report
            .diagnostics
            .iter()
            .filter(|d| d.severity == bridge_core::DiagnosticSeverity::Error)
            .map(|d| format!("[{}] {}", d.code, d.message))
            .collect();
        return Err(BridgeError::InvalidInput(format!(
            "cannot publish invalid draft '{draft_id}': {}",
            errs.join("; ")
        )));
    }

    let mut promoted_blocks = Vec::new();
    if args.promote_blocks {
        for entry in &draft.draft_blocks {
            if entry.promote_target != DraftBlockPromoteTarget::KeepInline {
                let mut def = entry.definition.clone();
                def.source = BlockLayer::ProjectDb;
                state
                    .store
                    .upsert_flow_block(UpsertFlowBlockInput {
                        project_slug: draft.project_slug.clone(),
                        markdown: entry.markdown.clone(),
                        definition: def,
                        source: Some(BlockLayer::ProjectDb),
                    })
                    .await?;
                promoted_blocks.push(entry.block_id.clone());
            }
        }
    }

    let mut spec = draft.spec.clone();
    spec.enabled = args.enable;
    spec.project_slug = Some(draft.project_slug.clone());
    spec.source = FlowSource::User;
    let flow_id = draft.flow_id.clone().unwrap_or_else(|| spec.id.clone());
    spec.id.clone_from(&flow_id);
    let spec_yaml = render_flow_yaml(&spec)?;

    let flow = state
        .store
        .upsert_flow(UpsertFlowInput {
            id: Some(flow_id.clone()),
            project_slug: draft.project_slug.clone(),
            name: Some(spec.name.clone()),
            description: Some(spec.description.clone()),
            spec_yaml: Some(spec_yaml),
            spec,
            source: FlowSource::User,
            builtin_id: None,
            enabled: Some(args.enable),
            created_by: caller.agent_id.clone(),
        })
        .await?;

    let published_draft = state
        .store
        .update_flow_draft_status(&draft_id, FlowDraftStatus::Published, Some(&flow.id))
        .await?;

    Ok(json!({
        "flow": flow,
        "draft": published_draft,
        "promoted_blocks": promoted_blocks,
    }))
}

// ---------------------------------------------------------------------------
// 16. bridge_flow_draft_discard
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FlowDraftDiscardArgs {
    draft_id: String,
}

pub(crate) async fn handle_flow_draft_discard(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: FlowDraftDiscardArgs = parse_args(raw)?;
    let draft_id = require_non_empty("draft_id", &args.draft_id)?;
    let existing = state
        .store
        .get_flow_draft(&draft_id)
        .await?
        .ok_or_else(|| BridgeError::NotFound(format!("flow draft '{draft_id}'")))?;
    require_owner_config_authority(state, caller, Some(&existing.project_slug)).await?;
    let draft = state
        .store
        .update_flow_draft_status(&draft_id, FlowDraftStatus::Discarded, None)
        .await?;
    Ok(json!({
        "discarded": true,
        "draft": draft,
    }))
}

// ---------------------------------------------------------------------------
// 17. bridge_flow_fix_propose
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FlowFixProposeArgs {
    run_id: String,
    title: String,
    #[serde(default)]
    diagnosis: String,
    ops: Vec<Value>,
    #[serde(default)]
    failed_step_id: Option<String>,
    #[serde(default)]
    thread_id: Option<String>,
    #[serde(default = "default_true")]
    post_to_thread: bool,
}

pub(crate) async fn handle_flow_fix_propose(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: FlowFixProposeArgs = parse_args(raw)?;
    let run_id = require_non_empty("run_id", &args.run_id)?;
    let title = require_non_empty("title", &args.title)?;
    let detail = state
        .store
        .get_flow_run_with_events(&run_id)
        .await?
        .ok_or_else(|| BridgeError::NotFound(format!("flow run '{run_id}'")))?;
    require_owner_config_authority(state, caller, Some(&detail.run.project_slug)).await?;

    let flow = state
        .store
        .get_flow(&detail.run.project_slug, &detail.run.flow_id)
        .await?
        .ok_or_else(|| {
            BridgeError::NotFound(format!(
                "flow '{}' in project '{}'",
                detail.run.flow_id, detail.run.project_slug
            ))
        })?;
    let ops = normalize_flow_patch_ops(&args.ops, &flow.spec)?;
    if ops.is_empty() {
        return Err(BridgeError::InvalidInput(
            "ops must contain at least one FlowPatchOp".to_string(),
        ));
    }

    let thread_id = args
        .thread_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| detail.run.debug_thread_id.clone());
    let failed_step_id = args
        .failed_step_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| detail.run.failed_step_id.clone());

    let proposal = state
        .store
        .create_flow_fix_proposal(CreateFlowFixProposalInput {
            id: None,
            project_slug: detail.run.project_slug.clone(),
            flow_id: detail.run.flow_id.clone(),
            run_id: detail.run.id.clone(),
            thread_id: thread_id.clone(),
            failed_step_id,
            title,
            diagnosis: args.diagnosis.trim().to_string(),
            ops,
            created_by: require_non_empty("created_by", &caller.agent_id)?,
        })
        .await?;

    let mut message_seq = None;
    if args.post_to_thread
        && let Some(ref tid) = thread_id
    {
        let marker = format_fix_proposal_marker(&proposal);
        let body = if proposal.diagnosis.is_empty() {
            format!("Proposed Flow fix: **{}**\n\n{marker}", proposal.title)
        } else {
            format!(
                "Proposed Flow fix: **{}**\n\n{}\n\n{marker}",
                proposal.title, proposal.diagnosis
            )
        };
        let msg = state
            .store
            .post_message(PostMessage {
                project_slug: detail.run.project_slug.clone(),
                channel: thread_channel(tid),
                author_id: caller.agent_id.clone(),
                author_display: None,
                author_role: Some(caller.role),
                body,
                mentions: Vec::new(),
                source: MessageSource::Mcp,
                external_ref: Some(format!("flow-proposal:{}", proposal.id)),
            })
            .await?;
        message_seq = Some(msg.seq);
    }

    Ok(json!({
        "proposal": proposal,
        "message_seq": message_seq,
    }))
}

// ---------------------------------------------------------------------------
// 18. bridge_flow_block_crystallize
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FlowBlockCrystallizeArgs {
    #[serde(default, alias = "project_slug")]
    project: Option<String>,
    block_id: String,
    #[serde(default)]
    handler: Option<String>,
    #[serde(default)]
    markdown: Option<String>,
    #[serde(default)]
    dry_run_only: bool,
    #[serde(default)]
    force: bool,
}

pub(crate) async fn handle_flow_block_crystallize(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: FlowBlockCrystallizeArgs = parse_args(raw)?;
    let slug = infer_project(state, caller, args.project.as_deref())
        .await?
        .ok_or_else(project_required)?;
    require_owner_config_authority(state, caller, Some(&slug)).await?;
    require_existing_project(state, &slug).await?;
    let block_id = require_non_empty("block_id", &args.block_id)?;
    let result = state
        .flow_hooks()
        .crystallize_block(
            &slug,
            &block_id,
            &caller.agent_id,
            CrystallizeBlockHookOptions {
                handler: args.handler,
                markdown: args.markdown,
                dry_run_only: args.dry_run_only,
                force: args.force,
            },
        )
        .await?;
    serde_json::to_value(result).map_err(|err| BridgeError::Storage(err.to_string()))
}

// ---------------------------------------------------------------------------
// 19. bridge_flow_fixture_pin
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FlowFixturePinArgs {
    #[serde(default, alias = "project_slug")]
    project: Option<String>,
    flow_id: String,
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    source_run_id: Option<String>,
    #[serde(default)]
    trigger_payload: Option<Value>,
    #[serde(default)]
    expected_status: Option<String>,
}

pub(crate) async fn handle_flow_fixture_pin(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: FlowFixturePinArgs = parse_args(raw)?;
    let slug = infer_project(state, caller, args.project.as_deref())
        .await?
        .ok_or_else(project_required)?;
    require_owner_config_authority(state, caller, Some(&slug)).await?;
    require_existing_project(state, &slug).await?;
    let flow_id = require_non_empty("flow_id", &args.flow_id)?;
    let name = require_non_empty("name", &args.name)?;
    let flow = state
        .store
        .get_flow(&slug, &flow_id)
        .await?
        .ok_or_else(|| BridgeError::NotFound(format!("flow '{flow_id}' in project '{slug}'")))?;

    let mut trigger_payload = args.trigger_payload.unwrap_or_else(|| json!({}));
    let mut expected_status = args
        .expected_status
        .as_deref()
        .map(str::parse::<FlowRunState>)
        .transpose()?
        .unwrap_or(FlowRunState::Succeeded);
    let source_run_id = args
        .source_run_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    if let Some(ref rid) = source_run_id {
        let run_detail = state
            .store
            .get_flow_run_with_events(rid)
            .await?
            .ok_or_else(|| BridgeError::NotFound(format!("flow run '{rid}'")))?;
        if run_detail.run.project_slug != slug {
            return Err(BridgeError::Forbidden);
        }
        let mut payload = run_detail.run.trigger_payload;
        if let Value::Object(ref mut map) = payload {
            map.remove("_meta");
        }
        trigger_payload = payload;
        if args.expected_status.is_none() {
            expected_status = if run_detail.run.status == FlowRunState::Simulated {
                FlowRunState::Succeeded
            } else {
                run_detail.run.status
            };
        }
    }

    let fixture = state
        .store
        .create_flow_fixture(CreateFlowFixtureInput {
            id: None,
            project_slug: slug,
            flow_id: flow.id,
            name,
            description: args.description.trim().to_string(),
            source_run_id,
            trigger_id: flow.spec.trigger.use_block,
            trigger_payload,
            expected_status,
            created_by: require_non_empty("created_by", &caller.agent_id)?,
        })
        .await?;
    Ok(json!({ "fixture": fixture }))
}

// ---------------------------------------------------------------------------
// 20. bridge_flow_fixtures_run
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct FlowFixturesRunArgs {
    #[serde(default, alias = "project_slug")]
    project: Option<String>,
    #[serde(default)]
    flow_id: Option<String>,
    #[serde(default)]
    draft_id: Option<String>,
}

pub(crate) async fn handle_flow_fixtures_run(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: FlowFixturesRunArgs = parse_args(raw)?;
    let draft_id = args
        .draft_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    let (slug, flow_id) = if let Some(ref did) = draft_id {
        let draft = state
            .store
            .get_flow_draft(did)
            .await?
            .ok_or_else(|| BridgeError::NotFound(format!("flow draft '{did}'")))?;
        let fid = draft
            .flow_id
            .clone()
            .unwrap_or_else(|| draft.spec.id.clone());
        (draft.project_slug, fid)
    } else {
        let slug = infer_project(state, caller, args.project.as_deref())
            .await?
            .ok_or_else(project_required)?;
        let fid = require_non_empty("flow_id", args.flow_id.as_deref().unwrap_or_default())?;
        (slug, fid)
    };

    require_owner_config_authority(state, caller, Some(&slug)).await?;
    let suite = state
        .flow_hooks()
        .run_flow_fixtures(&slug, &flow_id, draft_id.as_deref(), &caller.agent_id)
        .await?;
    serde_json::to_value(suite).map_err(|err| BridgeError::Storage(err.to_string()))
}

// ---------------------------------------------------------------------------
// 21. bridge_flow_run_diff
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FlowRunDiffArgs {
    base_run_id: String,
    target_run_id: String,
}

pub(crate) async fn handle_flow_run_diff(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: FlowRunDiffArgs = parse_args(raw)?;
    let base_id = require_non_empty("base_run_id", &args.base_run_id)?;
    let target_id = require_non_empty("target_run_id", &args.target_run_id)?;
    let base = state
        .store
        .get_flow_run_with_events(&base_id)
        .await?
        .ok_or_else(|| BridgeError::NotFound(format!("flow run '{base_id}'")))?;
    let target = state
        .store
        .get_flow_run_with_events(&target_id)
        .await?
        .ok_or_else(|| BridgeError::NotFound(format!("flow run '{target_id}'")))?;
    require_owner_config_authority(state, caller, Some(&base.run.project_slug)).await?;
    require_owner_config_authority(state, caller, Some(&target.run.project_slug)).await?;
    let diff = diff_flow_runs(&base, &target);
    Ok(json!({ "diff": diff }))
}

// ---------------------------------------------------------------------------
// 22. bridge_flow_pack_export
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct FlowPackExportArgs {
    #[serde(default, alias = "project_slug")]
    project: Option<String>,
    #[serde(default, alias = "id")]
    flow_id: Option<String>,
}

pub(crate) async fn handle_flow_pack_export(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: FlowPackExportArgs = parse_args(raw)?;
    let slug = infer_project(state, caller, args.project.as_deref())
        .await?
        .ok_or_else(project_required)?;
    require_readable_project(state, caller, &slug).await?;
    let flow_id = require_non_empty("flow_id", args.flow_id.as_deref().unwrap_or_default())?;
    let flow = state
        .store
        .get_flow(&slug, &flow_id)
        .await?
        .ok_or_else(|| BridgeError::NotFound(format!("flow '{flow_id}' in project '{slug}'")))?;
    let reg = load_registry_for_project(state, &slug, None).await?;
    let pack = export_flow_pack(&flow.spec, Some(&flow.spec_yaml), &reg)?;
    Ok(json!({ "pack": pack }))
}

// ---------------------------------------------------------------------------
// 23. bridge_flow_pack_import
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FlowPackImportArgs {
    #[serde(default, alias = "project_slug")]
    project: Option<String>,
    pack: FlowPack,
    #[serde(default)]
    new_flow_id: Option<String>,
    #[serde(default)]
    new_flow_name: Option<String>,
    #[serde(default)]
    enable: Option<bool>,
}

pub(crate) async fn handle_flow_pack_import(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: FlowPackImportArgs = parse_args(raw)?;
    let slug = infer_project(state, caller, args.project.as_deref())
        .await?
        .ok_or_else(project_required)?;
    require_owner_config_authority(state, caller, Some(&slug)).await?;
    require_existing_project(state, &slug).await?;

    let reg = load_registry_for_project(state, &slug, None).await?;
    let validated = validate_flow_pack(&args.pack, &reg)?;
    let mut imported_blocks = Vec::with_capacity(validated.blocks.len());
    for mut block in validated.blocks {
        block.source = BlockLayer::ProjectDb;
        let markdown = if block.markdown.trim().is_empty() {
            render_block_markdown(&block)?
        } else {
            block.markdown.clone()
        };
        let saved = state
            .store
            .upsert_flow_block(UpsertFlowBlockInput {
                project_slug: slug.clone(),
                markdown,
                definition: block,
                source: Some(BlockLayer::ProjectDb),
            })
            .await?;
        imported_blocks.push(saved.definition);
    }

    let mut spec = validated.spec;
    if let Some(id) = args
        .new_flow_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        spec.id = id.to_string();
    }
    if let Some(name) = args
        .new_flow_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        spec.name = name.to_string();
    }
    if let Some(enabled) = args.enable {
        spec.enabled = enabled;
    }
    spec.project_slug = Some(slug.clone());
    spec.source = FlowSource::User;
    let spec_yaml = render_flow_yaml(&spec)?;
    let flow = state
        .store
        .upsert_flow(UpsertFlowInput {
            id: Some(spec.id.clone()),
            project_slug: slug,
            name: Some(spec.name.clone()),
            description: Some(spec.description.clone()),
            spec_yaml: Some(spec_yaml),
            spec,
            source: FlowSource::User,
            builtin_id: None,
            enabled: args.enable,
            created_by: require_non_empty("created_by", &caller.agent_id)?,
        })
        .await?;

    let result = FlowPackImportResult {
        flow,
        imported_blocks,
        skipped_blocks: Vec::new(),
        warnings: validated.warnings,
    };
    serde_json::to_value(result).map_err(|err| BridgeError::Storage(err.to_string()))
}
