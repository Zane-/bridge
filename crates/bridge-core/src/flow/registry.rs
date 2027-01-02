//! Layered [`FlowRegistry`] embedding built-in Triggers, Actions, and Workflows from
//! `crates/bridge-core/flows/` via `include_dir`, with deterministic override precedence:
//! `Builtin < Plugin < User < Workspace < ProjectDb < Draft` (respecting `sealed: true`).

use std::collections::BTreeMap;
use std::path::Path;

use include_dir::{Dir, include_dir};

use super::legacy::all_legacy_autopilot_builtin_flows;
use super::parser::{parse_block_markdown, parse_flow_yaml, render_flow_yaml};
use super::types::{
    BlockKind, BlockLayer, DraftBlockEntry, FlowBlockDefinition, FlowSource, FlowSpec,
    StoredFlowBlock,
};
use crate::{BridgeError, BridgeResult};

static EMBEDDED_FLOWS_DIR: Dir<'_> = include_dir!("$CARGO_MANIFEST_DIR/flows");

/// Compiled-in and layered catalog of Flow Triggers, Actions, and Built-in Workflows.
#[derive(Debug, Clone, Default)]
pub struct FlowRegistry {
    /// Merged block catalog keyed by canonical block ID (`<namespace>.<name>`).
    blocks: BTreeMap<String, FlowBlockDefinition>,
    /// Built-in workflows keyed by Flow ID (embedded `.flow.yaml` + legacy autopilot fallback).
    builtin_flows: BTreeMap<String, (FlowSpec, String)>,
    /// Non-fatal load warnings (e.g. malformed workspace file skipped).
    warnings: Vec<String>,
}

impl FlowRegistry {
    /// Loads all compiled-in Triggers (`flows/triggers/*.md`), Actions (`flows/actions/*.md`),
    /// and Built-in Workflows (`flows/workflows/*.flow.yaml`).
    ///
    /// If any legacy `AutopilotRecipe` key is not yet represented by an embedded `.flow.yaml`,
    /// it is deterministically projected via [`all_legacy_autopilot_builtin_flows`] so 100% of
    /// existing autopilots are always available as first-class Built-in Flows.
    ///
    /// # Errors
    /// Returns [`BridgeError::InvalidInput`] if an embedded built-in file fails to parse.
    pub fn load_embedded() -> BridgeResult<Self> {
        let mut reg = Self::default();
        if let Some(dir) = EMBEDDED_FLOWS_DIR.get_dir("triggers") {
            reg.load_embedded_blocks_dir(dir)?;
        }
        if let Some(dir) = EMBEDDED_FLOWS_DIR.get_dir("actions") {
            reg.load_embedded_blocks_dir(dir)?;
        }
        if let Some(dir) = EMBEDDED_FLOWS_DIR.get_dir("workflows") {
            reg.load_embedded_workflows_dir(dir)?;
        }

        // Guarantee every legacy Autopilot recipe exists as a Built-in Flow.
        for legacy_spec in all_legacy_autopilot_builtin_flows() {
            if !reg.builtin_flows.contains_key(&legacy_spec.id) {
                let yaml = render_flow_yaml(&legacy_spec)?;
                reg.builtin_flows
                    .insert(legacy_spec.id.clone(), (legacy_spec, yaml));
            }
        }
        Ok(reg)
    }

    fn load_embedded_blocks_dir(&mut self, dir: &Dir<'_>) -> BridgeResult<()> {
        for file in dir.files() {
            let path = file.path();
            if path.extension().and_then(|e| e.to_str()) != Some("md") {
                continue;
            }
            let Some(contents) = file.contents_utf8() else {
                return Err(BridgeError::InvalidInput(format!(
                    "embedded block '{}' is not valid UTF-8",
                    path.display()
                )));
            };
            let mut def = parse_block_markdown(contents).map_err(|err| {
                BridgeError::InvalidInput(format!(
                    "failed to parse embedded block '{}': {err}",
                    path.display()
                ))
            })?;
            def.source = BlockLayer::Builtin;
            self.blocks.insert(def.id.clone(), def);
        }
        Ok(())
    }

    fn load_embedded_workflows_dir(&mut self, dir: &Dir<'_>) -> BridgeResult<()> {
        for file in dir.files() {
            let path = file.path();
            let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if !file_name.ends_with(".flow.yaml") && !file_name.ends_with(".flow.md") {
                continue;
            }
            let Some(contents) = file.contents_utf8() else {
                return Err(BridgeError::InvalidInput(format!(
                    "embedded workflow '{}' is not valid UTF-8",
                    path.display()
                )));
            };
            let mut spec = parse_flow_yaml(contents).map_err(|err| {
                BridgeError::InvalidInput(format!(
                    "failed to parse embedded workflow '{}': {err}",
                    path.display()
                ))
            })?;
            spec.source = FlowSource::Builtin;
            if spec.builtin_id.is_none() {
                spec.builtin_id = Some(spec.id.clone());
            }
            self.builtin_flows
                .insert(spec.id.clone(), (spec, contents.to_string()));
        }
        Ok(())
    }

    /// Loads additional Trigger/Action `.md` files from a filesystem root (e.g. `~/.bridge/flows/`
    /// or `.bridge/flows/`), applying layer precedence and recording non-fatal warnings on parse errors.
    pub fn overlay_dir(&mut self, root: &Path, layer: BlockLayer) {
        for subdir in ["triggers", "actions"] {
            let dir = root.join(subdir);
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) != Some("md") {
                    continue;
                }
                match std::fs::read_to_string(&path) {
                    Ok(contents) => match parse_block_markdown(&contents) {
                        Ok(mut def) => {
                            def.source = layer;
                            self.register_block(def);
                        }
                        Err(err) => self
                            .warnings
                            .push(format!("skipped invalid block '{}': {err}", path.display())),
                    },
                    Err(err) => self
                        .warnings
                        .push(format!("failed to read block '{}': {err}", path.display())),
                }
            }
        }
    }

    /// Overlays persisted project-DB custom blocks (`flow_blocks`).
    pub fn overlay_stored_blocks(&mut self, stored: &[StoredFlowBlock]) {
        for row in stored {
            let mut def = row.definition.clone();
            def.source = row.source;
            if def.markdown.is_empty() {
                def.markdown.clone_from(&row.markdown);
            }
            self.register_block(def);
        }
    }

    /// Overlays ephemeral draft-scoped custom blocks (`draft://<draft_id>`).
    pub fn overlay_draft_blocks(&mut self, draft_blocks: &[DraftBlockEntry]) {
        for entry in draft_blocks {
            let mut def = entry.definition.clone();
            def.source = BlockLayer::Draft;
            if def.markdown.is_empty() {
                def.markdown.clone_from(&entry.markdown);
            }
            self.register_block(def);
        }
    }

    /// Registers a single block respecting layer precedence and `sealed: true` protection.
    pub fn register_block(&mut self, def: FlowBlockDefinition) {
        if let Some(existing) = self.blocks.get(&def.id) {
            if existing.sealed && def.source != BlockLayer::Builtin {
                self.warnings.push(format!(
                    "refused to override sealed built-in block '{}' from layer '{}'",
                    def.id, def.source
                ));
                return;
            }
            if def.source.precedence() < existing.source.precedence() {
                return;
            }
        }
        self.blocks.insert(def.id.clone(), def);
    }

    /// Returns the merged block map keyed by ID.
    #[must_use]
    pub const fn blocks_map(&self) -> &BTreeMap<String, FlowBlockDefinition> {
        &self.blocks
    }

    /// Looks up a Trigger or Action block by ID.
    #[must_use]
    pub fn get_block(&self, id: &str) -> Option<&FlowBlockDefinition> {
        self.blocks.get(id.trim())
    }

    /// Lists all registered blocks, optionally filtered by `kind`.
    #[must_use]
    pub fn list_blocks(&self, kind: Option<BlockKind>) -> Vec<FlowBlockDefinition> {
        self.blocks
            .values()
            .filter(|b| kind.is_none_or(|k| b.kind == k))
            .cloned()
            .collect()
    }

    /// Lists all built-in workflows `(FlowSpec, yaml_source)` ordered by ID.
    #[must_use]
    pub fn builtin_flows(&self) -> Vec<(FlowSpec, String)> {
        self.builtin_flows.values().cloned().collect()
    }

    /// Looks up a single built-in workflow by ID.
    #[must_use]
    pub fn get_builtin_flow(&self, id: &str) -> Option<&(FlowSpec, String)> {
        self.builtin_flows.get(id.trim())
    }

    /// Returns any non-fatal warnings collected during layered overlay.
    #[must_use]
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }
}
