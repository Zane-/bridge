//! Unified structured [`FlowPatchOp`] protocol for bidirectional conversational agent
//! drafting and manual visual canvas editing with `[Canvas Edit rN → rN+1]` sync summaries.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::parser::parse_block_markdown;
use super::types::{
    BlockLayer, DraftActorKind, DraftBlockEntry, DraftBlockPromoteTarget, DryRunMode,
    FlowConcurrencyConfig, FlowDraftPatchSummary, FlowLimitsConfig, FlowRetryPolicy, FlowSpec,
    FlowStepNode,
};
use crate::{BridgeError, BridgeResult};

/// Atomic mutation operation applied to a [`super::FlowDraft`] against an optimistic `base_revision`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum FlowPatchOp {
    /// Update top-level metadata (`name`, `description`, `concurrency`, `limits`, `tags`).
    SetMeta {
        /// Updated Flow name.
        #[serde(default)]
        name: Option<String>,
        /// Updated description.
        #[serde(default)]
        description: Option<String>,
        /// Updated concurrency policy.
        #[serde(default)]
        concurrency: Option<FlowConcurrencyConfig>,
        /// Updated execution limits.
        #[serde(default)]
        limits: Option<FlowLimitsConfig>,
        /// Updated tags.
        #[serde(default)]
        tags: Option<Vec<String>>,
    },
    /// Replace or update the Flow's trigger block and its configuration inputs.
    SetTrigger {
        /// Trigger block ID (e.g. `"github.pr_event"`).
        #[serde(alias = "use")]
        trigger_id: String,
        /// Trigger inputs map.
        #[serde(default, alias = "with")]
        config: BTreeMap<String, Value>,
    },
    /// Insert a new step into the top-level lane or a nested control-flow lane.
    InsertStep {
        /// Step node to insert.
        step: Box<FlowStepNode>,
        /// Optional parent control-flow step ID (`None` = top-level `steps`).
        #[serde(default)]
        parent_step_id: Option<String>,
        /// Target lane inside parent (`"then"`, `"else"`, `"body"`, `"try"`, `"catch"`, `"finally"`,
        /// `"default"`, `"case:<name>"`, or `"branch:<name>"`).
        #[serde(default)]
        branch: Option<String>,
        /// Insert immediately after this step ID (`None` = append to lane end, `Some("")` = prepend).
        #[serde(default)]
        after_step_id: Option<String>,
    },
    /// Patch fields or inputs on an existing step anywhere in the tree.
    UpdateStep {
        /// Target step ID.
        step_id: String,
        /// Updated display name.
        #[serde(default)]
        name: Option<String>,
        /// Updated/merged input fields.
        #[serde(default, alias = "with")]
        inputs: Option<BTreeMap<String, Value>>,
        /// Updated retry policy.
        #[serde(default)]
        retry_policy: Option<FlowRetryPolicy>,
        /// Updated dry-run mode override.
        #[serde(default)]
        dry_run_override: Option<DryRunMode>,
        /// Updated inline guard expression.
        #[serde(default)]
        when: Option<Option<String>>,
    },
    /// Move an existing step to a new position or lane.
    MoveStep {
        /// Step ID to move.
        step_id: String,
        /// Target parent control-flow step ID (`None` = top-level `steps`).
        #[serde(default)]
        target_parent_id: Option<String>,
        /// Target lane inside parent.
        #[serde(default)]
        branch: Option<String>,
        /// Place immediately after this step ID (`None` = append, `Some("")` = prepend).
        #[serde(default)]
        after_step_id: Option<String>,
    },
    /// Remove a step anywhere in the tree.
    RemoveStep {
        /// Step ID to remove.
        step_id: String,
    },
    /// Create or update an ephemeral custom YAML+Markdown block in `draft://<draft_id>` scope.
    UpsertDraftBlock {
        /// Complete `bridge-flow-trigger/v1` or `bridge-flow-action/v1` YAML+Markdown document.
        block_markdown: String,
        /// Optional publish promotion target (`project_db` by default).
        #[serde(default)]
        promote_target: Option<DraftBlockPromoteTarget>,
    },
    /// Remove a draft-scoped custom block.
    RemoveDraftBlock {
        /// Block ID to remove from the draft.
        block_id: String,
    },
}

/// Applies `ops` atomically to `(spec, draft_blocks)`, returning the updated spec, draft blocks,
/// and structured [`FlowDraftPatchSummary`] (`from_revision -> from_revision + 1`).
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] or [`BridgeError::NotFound`] if any operation is invalid.
#[allow(clippy::too_many_lines)]
pub fn apply_flow_patch(
    spec: &FlowSpec,
    draft_blocks: &[DraftBlockEntry],
    ops: &[FlowPatchOp],
    from_revision: u64,
    actor_kind: DraftActorKind,
    actor_id: &str,
) -> BridgeResult<(FlowSpec, Vec<DraftBlockEntry>, FlowDraftPatchSummary)> {
    if ops.is_empty() {
        return Err(BridgeError::InvalidInput(
            "patch must contain at least one FlowPatchOp".to_string(),
        ));
    }

    let mut next_spec = spec.clone();
    let mut next_blocks = draft_blocks.to_vec();
    let mut summary = FlowDraftPatchSummary {
        from_revision,
        to_revision: from_revision.saturating_add(1),
        actor_kind,
        actor_id: actor_id.trim().to_string(),
        ..FlowDraftPatchSummary::default()
    };
    let mut notes = Vec::new();

    for op in ops {
        match op {
            FlowPatchOp::SetMeta {
                name,
                description,
                concurrency,
                limits,
                tags,
            } => {
                if let Some(n) = name {
                    next_spec.name = n.trim().to_string();
                    notes.push(format!("renamed flow to '{}'", next_spec.name));
                }
                if let Some(d) = description {
                    next_spec.description = d.trim().to_string();
                    notes.push("updated description".to_string());
                }
                if let Some(c) = concurrency {
                    next_spec.concurrency = c.clone();
                    notes.push("updated concurrency policy".to_string());
                }
                if let Some(l) = limits {
                    next_spec.limits = l.clone();
                    notes.push("updated limits".to_string());
                }
                if let Some(t) = tags {
                    next_spec.tags.clone_from(t);
                    notes.push("updated tags".to_string());
                }
                summary.trigger_or_meta_changed = true;
            }
            FlowPatchOp::SetTrigger { trigger_id, config } => {
                let clean = trigger_id.trim();
                if clean.is_empty() {
                    return Err(BridgeError::InvalidInput(
                        "set_trigger requires non-empty trigger_id".to_string(),
                    ));
                }
                next_spec.trigger.use_block = clean.to_string();
                next_spec.trigger.with = config.clone();
                summary.trigger_or_meta_changed = true;
                notes.push(format!("updated trigger {clean}"));
            }
            FlowPatchOp::InsertStep {
                step,
                parent_step_id,
                branch,
                after_step_id,
            } => {
                if step.id.trim().is_empty() {
                    return Err(BridgeError::InvalidInput(
                        "insert_step requires non-empty step.id".to_string(),
                    ));
                }
                let lane = resolve_lane_mut(
                    &mut next_spec.steps,
                    parent_step_id.as_deref(),
                    branch.as_deref(),
                )?;
                insert_into_lane(lane, (**step).clone(), after_step_id.as_deref());
                summary.added_steps.push(step.id.clone());
                notes.push(format!("added step '{}' ({})", step.id, step.use_block));
            }
            FlowPatchOp::UpdateStep {
                step_id,
                name,
                inputs,
                retry_policy,
                dry_run_override,
                when,
            } => {
                let target = find_step_mut(&mut next_spec.steps, step_id).ok_or_else(|| {
                    BridgeError::NotFound(format!("flow step '{step_id}' not found"))
                })?;
                if let Some(n) = name {
                    target.name.clone_from(n);
                }
                if let Some(patch_inputs) = inputs {
                    for (k, v) in patch_inputs {
                        target.with.insert(k.clone(), v.clone());
                    }
                }
                if let Some(rp) = retry_policy {
                    target.retry_policy = Some(rp.clone());
                }
                if let Some(dr) = dry_run_override {
                    target.dry_run_override = Some(*dr);
                }
                if let Some(w) = when {
                    target.when.clone_from(w);
                }
                summary.updated_steps.push(step_id.clone());
                notes.push(format!("updated step '{step_id}'"));
            }
            FlowPatchOp::MoveStep {
                step_id,
                target_parent_id,
                branch,
                after_step_id,
            } => {
                let removed = take_step(&mut next_spec.steps, step_id).ok_or_else(|| {
                    BridgeError::NotFound(format!("flow step '{step_id}' not found"))
                })?;
                let lane = resolve_lane_mut(
                    &mut next_spec.steps,
                    target_parent_id.as_deref(),
                    branch.as_deref(),
                )?;
                insert_into_lane(lane, removed, after_step_id.as_deref());
                summary.moved_steps.push(step_id.clone());
                notes.push(format!("moved step '{step_id}'"));
            }
            FlowPatchOp::RemoveStep { step_id } => {
                if take_step(&mut next_spec.steps, step_id).is_none() {
                    return Err(BridgeError::NotFound(format!(
                        "flow step '{step_id}' not found"
                    )));
                }
                summary.removed_steps.push(step_id.clone());
                notes.push(format!("removed step '{step_id}'"));
            }
            FlowPatchOp::UpsertDraftBlock {
                block_markdown,
                promote_target,
            } => {
                let mut def = parse_block_markdown(block_markdown)?;
                def.source = BlockLayer::Draft;
                let block_id = def.id.clone();
                let entry = DraftBlockEntry {
                    block_id: block_id.clone(),
                    markdown: block_markdown.clone(),
                    definition: def,
                    promote_target: promote_target.unwrap_or(DraftBlockPromoteTarget::ProjectDb),
                };
                if let Some(existing) = next_blocks.iter_mut().find(|b| b.block_id == block_id) {
                    *existing = entry;
                } else {
                    next_blocks.push(entry);
                }
                summary.synthesized_blocks.push(block_id.clone());
                notes.push(format!("synthesized draft block '{block_id}'"));
            }
            FlowPatchOp::RemoveDraftBlock { block_id } => {
                let before = next_blocks.len();
                next_blocks.retain(|b| b.block_id != *block_id);
                if next_blocks.len() == before {
                    return Err(BridgeError::NotFound(format!(
                        "draft block '{block_id}' not found"
                    )));
                }
                notes.push(format!("removed draft block '{block_id}'"));
            }
        }
    }

    summary.summary_line = if notes.is_empty() {
        format!(
            "Updated draft r{} → r{}",
            summary.from_revision, summary.to_revision
        )
    } else {
        notes.join("; ")
    };

    Ok((next_spec, next_blocks, summary))
}

/// Formats a compact `[Canvas Edit rN → rN+1 by @actor]` sync note for posting to the linked
/// Bridge draft thread so conversational agents immediately observe manual visual edits.
#[must_use]
pub fn format_canvas_edit_note(summary: &FlowDraftPatchSummary) -> String {
    let actor = summary.actor_id.trim().trim_start_matches('@');
    let label = match summary.actor_kind {
        DraftActorKind::Human => "Canvas Edit",
        DraftActorKind::Agent => "Agent Patch",
        DraftActorKind::System => "Draft Update",
    };
    if actor.is_empty() {
        format!(
            "[{label} r{} → r{}] {}",
            summary.from_revision, summary.to_revision, summary.summary_line
        )
    } else {
        format!(
            "[{label} r{} → r{} by @{actor}] {}",
            summary.from_revision, summary.to_revision, summary.summary_line
        )
    }
}

/// Recursively finds a step node by ID (read-only).
#[must_use]
pub fn find_step<'a>(steps: &'a [FlowStepNode], step_id: &str) -> Option<&'a FlowStepNode> {
    for step in steps {
        if step.id == step_id {
            return Some(step);
        }
        for lane in step.branches.values() {
            if let Some(found) = find_step(lane, step_id) {
                return Some(found);
            }
        }
        for lane in step.cases.values() {
            if let Some(found) = find_step(lane, step_id) {
                return Some(found);
            }
        }
        for lane in [
            &step.default_branch,
            &step.body,
            &step.try_steps,
            &step.catch_steps,
            &step.finally_steps,
        ] {
            if let Some(found) = find_step(lane, step_id) {
                return Some(found);
            }
        }
    }
    None
}

fn find_step_mut<'a>(steps: &'a mut [FlowStepNode], step_id: &str) -> Option<&'a mut FlowStepNode> {
    for step in steps {
        if step.id == step_id {
            return Some(step);
        }
        for lane in step.branches.values_mut() {
            if let Some(found) = find_step_mut(lane, step_id) {
                return Some(found);
            }
        }
        for lane in step.cases.values_mut() {
            if let Some(found) = find_step_mut(lane, step_id) {
                return Some(found);
            }
        }
        if let Some(found) = find_step_mut(&mut step.default_branch, step_id) {
            return Some(found);
        }
        if let Some(found) = find_step_mut(&mut step.body, step_id) {
            return Some(found);
        }
        if let Some(found) = find_step_mut(&mut step.try_steps, step_id) {
            return Some(found);
        }
        if let Some(found) = find_step_mut(&mut step.catch_steps, step_id) {
            return Some(found);
        }
        if let Some(found) = find_step_mut(&mut step.finally_steps, step_id) {
            return Some(found);
        }
    }
    None
}

fn take_step(steps: &mut Vec<FlowStepNode>, step_id: &str) -> Option<FlowStepNode> {
    if let Some(idx) = steps.iter().position(|s| s.id == step_id) {
        return Some(steps.remove(idx));
    }
    for step in steps {
        for lane in step.branches.values_mut() {
            if let Some(found) = take_step(lane, step_id) {
                return Some(found);
            }
        }
        for lane in step.cases.values_mut() {
            if let Some(found) = take_step(lane, step_id) {
                return Some(found);
            }
        }
        if let Some(found) = take_step(&mut step.default_branch, step_id) {
            return Some(found);
        }
        if let Some(found) = take_step(&mut step.body, step_id) {
            return Some(found);
        }
        if let Some(found) = take_step(&mut step.try_steps, step_id) {
            return Some(found);
        }
        if let Some(found) = take_step(&mut step.catch_steps, step_id) {
            return Some(found);
        }
        if let Some(found) = take_step(&mut step.finally_steps, step_id) {
            return Some(found);
        }
    }
    None
}

fn resolve_lane_mut<'a>(
    root: &'a mut Vec<FlowStepNode>,
    parent_step_id: Option<&str>,
    branch: Option<&str>,
) -> BridgeResult<&'a mut Vec<FlowStepNode>> {
    let Some(parent_id) = parent_step_id.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(root);
    };
    let parent = find_step_mut(root, parent_id)
        .ok_or_else(|| BridgeError::NotFound(format!("parent step '{parent_id}' not found")))?;
    let lane_key = branch.map_or("then", str::trim);
    if lane_key == "body" {
        return Ok(&mut parent.body);
    }
    if lane_key == "try" {
        return Ok(&mut parent.try_steps);
    }
    if lane_key == "catch" {
        return Ok(&mut parent.catch_steps);
    }
    if lane_key == "finally" {
        return Ok(&mut parent.finally_steps);
    }
    if lane_key == "default" {
        return Ok(&mut parent.default_branch);
    }
    if let Some(case_name) = lane_key.strip_prefix("case:") {
        return Ok(parent.cases.entry(case_name.to_string()).or_default());
    }
    let branch_name = lane_key.strip_prefix("branch:").unwrap_or(lane_key);
    Ok(parent.branches.entry(branch_name.to_string()).or_default())
}

fn insert_into_lane(lane: &mut Vec<FlowStepNode>, step: FlowStepNode, after_step_id: Option<&str>) {
    match after_step_id {
        Some("") => lane.insert(0, step),
        Some(after) => {
            if let Some(pos) = lane.iter().position(|s| s.id == after) {
                lane.insert(pos + 1, step);
            } else {
                lane.push(step);
            }
        }
        None => lane.push(step),
    }
}
