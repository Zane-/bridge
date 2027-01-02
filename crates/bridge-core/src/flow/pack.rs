//! Shareable `.bridge/flows/` Packs (`bridge-flow-pack/v1`): export a Flow together with every
//! non-built-in custom YAML+Markdown block it references, and validate/import packs safely while
//! preserving `sealed: true` built-in block protections.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use super::expr::validate_flow_spec;
use super::parser::{
    parse_block_markdown, parse_flow_yaml, render_block_markdown, render_flow_yaml,
};
use super::registry::FlowRegistry;
use super::types::{
    BlockKind, BlockLayer, DiagnosticSeverity, FlowBlockDefinition, FlowRecord, FlowSpec,
    FlowStepNode,
};
use crate::{BridgeError, BridgeResult};

/// Canonical schema identifier for shareable Bridge Flow Packs.
pub const FLOW_PACK_SCHEMA_V1: &str = "bridge-flow-pack/v1";

fn default_pack_schema() -> String {
    FLOW_PACK_SCHEMA_V1.to_string()
}

fn default_pack_block_version() -> String {
    "1.0.0".to_string()
}

/// One custom Trigger or Action block bundled inside a shareable [`FlowPack`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlowPackBlock {
    /// Canonical block ID (`<namespace>.<snake_name>`).
    pub id: String,
    /// Trigger or Action.
    pub kind: BlockKind,
    /// `SemVer` version string.
    #[serde(default = "default_pack_block_version")]
    pub version: String,
    /// Complete secret-redacted YAML+Markdown block source.
    pub markdown: String,
}

/// Portable, secret-redacted bundle containing one Flow's YAML specification plus all referenced
/// non-built-in custom YAML+Markdown blocks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlowPack {
    /// Pack schema identifier (`bridge-flow-pack/v1`).
    #[serde(default = "default_pack_schema")]
    pub schema: String,
    /// RFC 3339 UTC export timestamp.
    pub exported_at: String,
    /// Canonical Flow ID.
    pub flow_id: String,
    /// Flow display name.
    pub flow_name: String,
    /// Canonical secret-redacted `bridge-flow/v1` YAML specification.
    pub flow_yaml: String,
    /// Referenced custom (non-built-in) blocks bundled with this Flow.
    #[serde(default)]
    pub custom_blocks: Vec<FlowPackBlock>,
}

/// Result of statically validating a [`FlowPack`] before importing it into a project.
#[derive(Debug, Clone, PartialEq)]
pub struct FlowPackValidation {
    /// Parsed workflow specification.
    pub spec: FlowSpec,
    /// Parsed & validated custom blocks ready for persistence.
    pub blocks: Vec<FlowBlockDefinition>,
    /// Non-fatal validation warnings (e.g. ungated external writes).
    pub warnings: Vec<String>,
}

/// API/MCP response returned after importing a [`FlowPack`] into a project.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlowPackImportResult {
    /// Persisted Flow record.
    pub flow: FlowRecord,
    /// Custom blocks created or updated during import.
    #[serde(default)]
    pub imported_blocks: Vec<FlowBlockDefinition>,
    /// Custom block IDs skipped (e.g. already identical or excluded).
    #[serde(default)]
    pub skipped_blocks: Vec<String>,
    /// Non-fatal validation or import warnings.
    #[serde(default)]
    pub warnings: Vec<String>,
}

/// Collects every Trigger and Action block ID referenced anywhere in `spec` (including nested
/// `if_else`, `parallel`, `switch`, `for_each`, and `try_catch` lanes).
#[must_use]
pub fn collect_referenced_block_ids(spec: &FlowSpec) -> BTreeSet<String> {
    let mut ids = BTreeSet::new();
    let trigger_id = spec.trigger.use_block.trim();
    if !trigger_id.is_empty() {
        ids.insert(trigger_id.to_string());
    }
    collect_steps_block_ids(&spec.steps, &mut ids);
    ids
}

fn collect_steps_block_ids(steps: &[FlowStepNode], out: &mut BTreeSet<String>) {
    for step in steps {
        let block_id = step.use_block.trim();
        if !block_id.is_empty() {
            out.insert(block_id.to_string());
        }
        for lane in step.branches.values() {
            collect_steps_block_ids(lane, out);
        }
        for lane in step.cases.values() {
            collect_steps_block_ids(lane, out);
        }
        collect_steps_block_ids(&step.default_branch, out);
        collect_steps_block_ids(&step.body, out);
        collect_steps_block_ids(&step.try_steps, out);
        collect_steps_block_ids(&step.catch_steps, out);
        collect_steps_block_ids(&step.finally_steps, out);
    }
}

/// Exports `spec` together with every referenced non-built-in custom block found in `registry`
/// into a portable, secret-redacted [`FlowPack`].
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] if YAML or block Markdown rendering fails.
pub fn export_flow_pack(
    spec: &FlowSpec,
    spec_yaml: Option<&str>,
    registry: &FlowRegistry,
) -> BridgeResult<FlowPack> {
    let raw_yaml = match spec_yaml.map(str::trim).filter(|s| !s.is_empty()) {
        Some(existing) => existing.to_string(),
        None => render_flow_yaml(spec)?,
    };
    let safe_yaml = crate::redact_secrets(&raw_yaml);

    let mut custom_blocks = Vec::new();
    for block_id in collect_referenced_block_ids(spec) {
        let Some(block) = registry.get_block(&block_id) else {
            continue;
        };
        if block.source == BlockLayer::Builtin {
            continue;
        }
        let raw_md = if block.markdown.trim().is_empty() {
            render_block_markdown(block)?
        } else {
            block.markdown.clone()
        };
        custom_blocks.push(FlowPackBlock {
            id: block.id.clone(),
            kind: block.kind,
            version: block.version.clone(),
            markdown: crate::redact_secrets(&raw_md),
        });
    }

    Ok(FlowPack {
        schema: FLOW_PACK_SCHEMA_V1.to_string(),
        exported_at: crate::now_rfc3339(),
        flow_id: spec.id.clone(),
        flow_name: spec.name.clone(),
        flow_yaml: safe_yaml,
        custom_blocks,
    })
}

/// Validates a [`FlowPack`] against `base_registry`: verifies schema, parses the Flow YAML and all
/// bundled custom blocks, refuses any attempt to shadow a `sealed: true` built-in block, and runs
/// full [`validate_flow_spec`] static checks.
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] on schema mismatch, malformed YAML/Markdown, sealed block
/// override attempts, or error-level Flow validation diagnostics.
pub fn validate_flow_pack(
    pack: &FlowPack,
    base_registry: &FlowRegistry,
) -> BridgeResult<FlowPackValidation> {
    if pack.schema.trim() != FLOW_PACK_SCHEMA_V1 {
        return Err(BridgeError::InvalidInput(format!(
            "unsupported flow pack schema '{}' (expected '{FLOW_PACK_SCHEMA_V1}')",
            pack.schema
        )));
    }
    if pack.flow_yaml.trim().is_empty() {
        return Err(BridgeError::InvalidInput(
            "flow pack 'flow_yaml' must not be empty".to_string(),
        ));
    }

    let spec = parse_flow_yaml(&pack.flow_yaml)?;
    let mut temp_registry = base_registry.clone();
    let mut parsed_blocks = Vec::with_capacity(pack.custom_blocks.len());
    let mut seen_ids = BTreeSet::new();

    for entry in &pack.custom_blocks {
        let mut parsed = parse_block_markdown(&entry.markdown).map_err(|err| {
            BridgeError::InvalidInput(format!(
                "invalid custom block '{}' in flow pack: {err}",
                entry.id
            ))
        })?;
        if !entry.id.trim().is_empty() && entry.id.trim() != parsed.id {
            return Err(BridgeError::InvalidInput(format!(
                "flow pack block id mismatch: header '{}' != frontmatter '{}'",
                entry.id, parsed.id
            )));
        }
        if entry.kind != parsed.kind {
            return Err(BridgeError::InvalidInput(format!(
                "flow pack block '{}' kind mismatch: header '{}' != frontmatter '{}'",
                parsed.id, entry.kind, parsed.kind
            )));
        }
        if !seen_ids.insert(parsed.id.clone()) {
            return Err(BridgeError::InvalidInput(format!(
                "flow pack contains duplicate custom block '{}'",
                parsed.id
            )));
        }
        if let Some(existing) = base_registry.get_block(&parsed.id)
            && existing.sealed
        {
            return Err(BridgeError::InvalidInput(format!(
                "flow pack cannot override sealed built-in block '{}'",
                parsed.id
            )));
        }
        parsed.source = BlockLayer::ProjectDb;
        temp_registry.register_block(parsed.clone());
        parsed_blocks.push(parsed);
    }

    let report = validate_flow_spec(&spec, temp_registry.blocks_map());
    let errors: Vec<String> = report
        .diagnostics
        .iter()
        .filter(|d| d.severity == DiagnosticSeverity::Error)
        .map(|d| match (&d.step_id, &d.field) {
            (Some(s), Some(f)) => format!("[{}] step '{s}' field '{f}': {}", d.code, d.message),
            (Some(s), None) => format!("[{}] step '{s}': {}", d.code, d.message),
            _ => format!("[{}] {}", d.code, d.message),
        })
        .collect();
    if !errors.is_empty() {
        return Err(BridgeError::InvalidInput(format!(
            "flow pack failed validation: {}",
            errors.join("; ")
        )));
    }

    let warnings = report
        .diagnostics
        .iter()
        .filter(|d| d.severity == DiagnosticSeverity::Warning)
        .map(|d| match &d.step_id {
            Some(s) => format!("[{}] step '{s}': {}", d.code, d.message),
            None => format!("[{}] {}", d.code, d.message),
        })
        .collect();

    Ok(FlowPackValidation {
        spec,
        blocks: parsed_blocks,
        warnings,
    })
}
