//! Per-phase model routing types and validated per-harness model catalogs.
//!
//! Lets operators configure per-project, per-agent model and reasoning effort overrides for
//! distinct workflow phases (`plan`, `implement`, `review`, `default`) backed by a validated
//! harness dropdown so typos never reach the underlying agent CLIs.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::error::{BridgeError, BridgeResult};

/// Maximum length of a CLI model identifier or alias.
pub const MAX_MODEL_ID_CHARS: usize = 128;

/// Maximum number of agent entries allowed in a project's `model_overrides` map.
pub const MAX_MODEL_OVERRIDE_AGENTS: usize = 64;

/// Strictly permitted `--effort` levels accepted by supported CLI harnesses.
pub const PERMITTED_EFFORT_LEVELS: &[&str] = &["low", "medium", "high", "xhigh", "max"];

/// Workflow phase for a single dispatched agent turn.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnPhase {
    /// General discussion, Q&A, or fallback when a specific phase has no override.
    #[default]
    Default,
    /// Planning, RFC design, architecture scoping, or `@all` lead triage.
    Plan,
    /// Worktree coding / implementation (`worktree_edit` or `[mode: build]`).
    Implement,
    /// Code review (`#reviews`, `pr:*`, or explicit review/re-review requests).
    Review,
}

impl TurnPhase {
    /// Stable lowercase identifier for logs, run events, and UI labels.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Plan => "plan",
            Self::Implement => "implement",
            Self::Review => "review",
        }
    }
}

impl fmt::Display for TurnPhase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One validated model + optional reasoning effort selection.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelSelection {
    /// Exact CLI `--model` identifier or alias (e.g. `"claude-opus-5-6"`, `"fable"`, `"gemini-4-neon-high"`).
    pub model: String,
    /// Optional CLI `--effort` level (`"low"`, `"medium"`, `"high"`, `"xhigh"`, `"max"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
}

impl ModelSelection {
    /// Formats a compact human-readable label for run logs and UI summaries.
    #[must_use]
    pub fn display_compact(&self) -> String {
        match self.effort.as_deref() {
            Some(eff) if !eff.is_empty() => format!("{} ({eff})", self.model),
            _ => self.model.clone(),
        }
    }
}

/// Per-phase model overrides for one agent on a single project.
///
/// Any unset phase (`None`) falls back to `default`; if `default` is also `None`, the dispatcher
/// inherits the agent's `dispatch.toml` / CLI default.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentPhaseModelOverrides {
    /// Fallback override for general / discuss turns and any phase without a dedicated override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<ModelSelection>,
    /// Override for planning turns (`[mode: plan]`, RFCs, triage lead).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<ModelSelection>,
    /// Override for implementation turns (`worktree_edit` / `[mode: build]`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub implement: Option<ModelSelection>,
    /// Override for code review turns (`#reviews`, `pr:*`, review requests).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<ModelSelection>,
}

impl AgentPhaseModelOverrides {
    /// Returns `true` when all four phase slots are unset.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.default.is_none()
            && self.plan.is_none()
            && self.implement.is_none()
            && self.review.is_none()
    }

    /// Resolves the effective [`ModelSelection`] for `phase`, falling back to `default`.
    #[must_use]
    pub fn resolve_for_phase(&self, phase: TurnPhase) -> Option<&ModelSelection> {
        let specific = match phase {
            TurnPhase::Default => None,
            TurnPhase::Plan => self.plan.as_ref(),
            TurnPhase::Implement => self.implement.as_ref(),
            TurnPhase::Review => self.review.as_ref(),
        };
        specific.or(self.default.as_ref())
    }

    /// Iterates over every populated `(phase, selection)` pair.
    pub fn iter_phases(&self) -> impl Iterator<Item = (TurnPhase, &ModelSelection)> {
        [
            (TurnPhase::Default, self.default.as_ref()),
            (TurnPhase::Plan, self.plan.as_ref()),
            (TurnPhase::Implement, self.implement.as_ref()),
            (TurnPhase::Review, self.review.as_ref()),
        ]
        .into_iter()
        .filter_map(|(phase, sel)| sel.map(|s| (phase, s)))
    }
}

/// One validated model entry for a CLI harness dropdown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarnessModelOption {
    /// Exact CLI `--model` string passed to the harness.
    pub id: String,
    /// Human-readable display label shown in the dropdown.
    pub label: String,
    /// Optional short tier/use-case subtitle shown in the picker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Whether this model accepts a separate `--effort` CLI flag.
    #[serde(default)]
    pub supports_effort: bool,
    /// Permitted `--effort` levels when `supports_effort` is `true`.
    #[serde(default)]
    pub effort_levels: Vec<String>,
}

/// Validated model catalog for one CLI harness runtime (e.g. `"claude"`, `"agy"`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarnessCatalog {
    /// Stable runtime identifier (`"claude"`, `"agy"`).
    pub runtime: String,
    /// Display name for the harness (`"Claude Code"`, `"Antigravity"`).
    pub display_name: String,
    /// Provenance of this catalog (`"live_cli"` or `"curated"`).
    pub source: String,
    /// Validated models accepted by this harness.
    pub models: Vec<HarnessModelOption>,
}

/// Configured dispatcher agent metadata mapped to its CLI harness runtime.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentHarnessInfo {
    /// Agent handle (e.g. `"claude-dev"`, `"gemini-dev"`).
    pub agent_id: String,
    /// Optional human-friendly display name (e.g. `"Claude"`, `"Gemini"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// Underlying CLI runtime (`"claude"`, `"agy"`, `"mock"`).
    pub runtime: String,
    /// Optional default `--model` configured in `dispatch.toml`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    /// Optional default `--effort` configured in `dispatch.toml` `extra_args`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_effort: Option<String>,
    /// Project slugs allowed for this agent in `dispatch.toml`.
    #[serde(default)]
    pub allowed_projects: Vec<String>,
}

/// Full response returned by `GET /api/dispatch/models`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DispatchModelCatalogResponse {
    /// Agents configured in local `dispatch.toml` with their harness runtimes.
    #[serde(default)]
    pub agents: Vec<AgentHarnessInfo>,
    /// Validated model catalogs per harness runtime.
    #[serde(default)]
    pub harnesses: Vec<HarnessCatalog>,
}

impl DispatchModelCatalogResponse {
    /// Returns the default curated catalog containing built-in Claude Code and Antigravity
    /// harness entries (used before or without an embedded `dispatch.toml`).
    #[must_use]
    pub fn curated_default() -> Self {
        Self {
            agents: Vec::new(),
            harnesses: vec![curated_claude_catalog(), curated_agy_catalog()],
        }
    }

    /// Finds the harness catalog matching `runtime` (case-insensitive).
    #[must_use]
    pub fn harness_for(&self, runtime: &str) -> Option<&HarnessCatalog> {
        self.harnesses
            .iter()
            .find(|h| h.runtime.eq_ignore_ascii_case(runtime))
    }

    /// Finds the configured agent harness info matching `agent_id` (case-insensitive).
    #[must_use]
    pub fn agent_for(&self, agent_id: &str) -> Option<&AgentHarnessInfo> {
        self.agents
            .iter()
            .find(|a| a.agent_id.eq_ignore_ascii_case(agent_id))
    }
}

fn claude_effort_levels() -> Vec<String> {
    PERMITTED_EFFORT_LEVELS
        .iter()
        .map(|s| (*s).to_string())
        .collect()
}

/// Curated, live-verified Claude Code CLI model catalog (`--model` + `--effort`).
#[must_use]
pub fn curated_claude_catalog() -> HarnessCatalog {
    let efforts = claude_effort_levels();
    HarnessCatalog {
        runtime: "claude".to_string(),
        display_name: "Claude Code".to_string(),
        source: "curated".to_string(),
        models: vec![
            HarnessModelOption {
                id: "fable".to_string(),
                label: "Claude Fable 5.2 (fable)".to_string(),
                description: Some(
                    "Deepest reasoning · ideal for planning & architecture".to_string(),
                ),
                supports_effort: true,
                effort_levels: efforts.clone(),
            },
            HarnessModelOption {
                id: "claude-opus-5-6".to_string(),
                label: "Claude Opus 5.6".to_string(),
                description: Some(
                    "Latest flagship Opus · pair with medium for coding or high for reviews"
                        .to_string(),
                ),
                supports_effort: true,
                effort_levels: efforts.clone(),
            },
            HarnessModelOption {
                id: "claude-sonnet-5-6".to_string(),
                label: "Claude Sonnet 5.6".to_string(),
                description: Some("Fast & capable · great for routine edits & fixes".to_string()),
                supports_effort: true,
                effort_levels: efforts.clone(),
            },
            HarnessModelOption {
                id: "opus".to_string(),
                label: "Claude Opus (CLI alias · 5.5)".to_string(),
                description: Some("Current Claude Code 'opus' alias".to_string()),
                supports_effort: true,
                effort_levels: efforts.clone(),
            },
            HarnessModelOption {
                id: "sonnet".to_string(),
                label: "Claude Sonnet (CLI alias · 5.5)".to_string(),
                description: Some("Current Claude Code 'sonnet' alias".to_string()),
                supports_effort: true,
                effort_levels: efforts,
            },
            HarnessModelOption {
                id: "haiku".to_string(),
                label: "Claude Haiku (CLI alias · 5.5)".to_string(),
                description: Some("Lightweight & ultra-fast for quick replies".to_string()),
                supports_effort: false,
                effort_levels: Vec::new(),
            },
        ],
    }
}

fn agy_option(id: &str, label: &str, description: Option<&str>) -> HarnessModelOption {
    // Models whose ID encodes an explicit tier (`-low`, `-medium`, `-high`, `-xhigh`) bake effort
    // into the model ID itself; orchestrators accept optional effort overrides.
    let baked_tier = id.ends_with("-low")
        || id.ends_with("-medium")
        || id.ends_with("-high")
        || id.ends_with("-xhigh");
    HarnessModelOption {
        id: id.to_string(),
        label: label.to_string(),
        description: description.map(ToString::to_string),
        supports_effort: !baked_tier,
        effort_levels: if baked_tier {
            Vec::new()
        } else {
            claude_effort_levels()
        },
    }
}

/// Curated Antigravity CLI model catalog (used as fallback when `agy models` cannot be queried).
#[must_use]
pub fn curated_agy_catalog() -> HarnessCatalog {
    HarnessCatalog {
        runtime: "agy".to_string(),
        display_name: "Antigravity".to_string(),
        source: "curated".to_string(),
        models: vec![
            agy_option(
                "gemini-4-neon-xhigh",
                "Gemini Neon (XHigh)",
                Some("Maximum reasoning depth · ideal for planning & hard reviews"),
            ),
            agy_option(
                "gemini-4-neon-high",
                "Gemini Neon (High)",
                Some("Flagship all-rounder for coding & cross-model reviews"),
            ),
            agy_option(
                "gemini-4-neon-medium",
                "Gemini Neon (Medium)",
                Some("Balanced speed & quality for routine implementation"),
            ),
            agy_option(
                "gemini-4-neon-low",
                "Gemini Neon (Low)",
                Some("Fastest Neon tier for quick replies"),
            ),
            agy_option(
                "gemini-pro-orchestrator-neon",
                "Orchestrator (Neon)",
                Some("Multi-step orchestration on Neon"),
            ),
            agy_option(
                "gemini-4-carbon-high",
                "Gemini Carbon (High)",
                Some("High-throughput Carbon model"),
            ),
            agy_option(
                "gemini-4-carbon-medium",
                "Gemini Carbon (Medium)",
                Some("Fast balanced Carbon model"),
            ),
            agy_option(
                "gemini-4-carbon-low",
                "Gemini Carbon (Low)",
                Some("Lightweight Carbon model"),
            ),
            agy_option("gemini-helium-xhigh", "Gemini Helium (XHigh)", None),
            agy_option("gemini-helium-high", "Gemini Helium (High)", None),
            agy_option("gemini-helium-medium", "Gemini Helium (Medium)", None),
            agy_option("gemini-helium-low", "Gemini Helium (Low)", None),
            agy_option("gemini-4-hydrogen-xhigh", "Gemini Hydrogen (XHigh)", None),
            agy_option("gemini-4-hydrogen-high", "Gemini Hydrogen (High)", None),
            agy_option("gemini-4-hydrogen-medium", "Gemini Hydrogen (Medium)", None),
            agy_option("gemini-4-hydrogen-low", "Gemini Hydrogen (Low)", None),
            agy_option("gemini-pro-orchestrator", "Orchestrator (Carbon)", None),
            agy_option("claude-opus-5-5-high", "Claude Opus 5.5 (High)", None),
            agy_option("claude-opus-5-5-medium", "Claude Opus 5.5 (Medium)", None),
            agy_option("claude-opus-5-5-low", "Claude Opus 5.5 (Low)", None),
            agy_option("claude-sonnet-5-5-high", "Claude Sonnet 5.5 (High)", None),
            agy_option(
                "claude-sonnet-5-5-medium",
                "Claude Sonnet 5.5 (Medium)",
                None,
            ),
            agy_option("claude-sonnet-5-5-low", "Claude Sonnet 5.5 (Low)", None),
        ],
    }
}

/// Strips ANSI CSI escape sequences and carriage-return spinner frames from CLI output.
fn strip_terminal_escapes(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == 0x1B && i + 1 < bytes.len() && bytes[i + 1] == b'[' {
            i += 2;
            while i < bytes.len() && !(0x40..=0x7E).contains(&bytes[i]) {
                i += 1;
            }
            if i < bytes.len() {
                i += 1;
            }
            continue;
        }
        out.push(bytes[i] as char);
        i += 1;
    }
    out
}

/// Parses live stdout from `agy models` into validated [`HarnessModelOption`] entries.
#[must_use]
pub fn parse_agy_models_output(raw: &str) -> Vec<HarnessModelOption> {
    let cleaned = strip_terminal_escapes(raw);
    let mut seen = std::collections::BTreeSet::new();
    let mut out = Vec::new();
    for raw_line in cleaned.lines() {
        // Spinner updates overwrite via '\r'; take only the final segment on each line.
        let segment = raw_line.rsplit('\r').next().unwrap_or(raw_line).trim();
        if segment.is_empty()
            || segment.starts_with("Fetching")
            || segment.starts_with("Available")
            || segment.starts_with("Usage")
        {
            continue;
        }
        let mut parts = segment.splitn(2, |c: char| c.is_ascii_whitespace());
        let Some(id) = parts.next().map(str::trim) else {
            continue;
        };
        let Some(label) = parts.next().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        if !is_valid_model_id(id) || !seen.insert(id.to_string()) {
            continue;
        }
        let desc = match id {
            "gemini-4-neon-xhigh" => Some("Maximum reasoning depth · planning & hard reviews"),
            "gemini-4-neon-high" => Some("Flagship all-rounder · coding & cross-model reviews"),
            "gemini-4-neon-medium" => Some("Balanced speed & quality · routine implementation"),
            "gemini-4-neon-low" => Some("Fastest Neon tier · quick replies"),
            "gemini-pro-orchestrator-neon" => Some("Multi-step orchestration on Neon"),
            _ => None,
        };
        out.push(agy_option(id, label, desc));
    }
    out
}

/// Returns `true` when `id` is a safe, non-flag CLI model identifier.
#[must_use]
pub fn is_valid_model_id(id: &str) -> bool {
    let trimmed = id.trim();
    !trimmed.is_empty()
        && trimmed.len() <= MAX_MODEL_ID_CHARS
        && !trimmed.starts_with('-')
        && trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':' | '/'))
}

fn is_valid_agent_key(handle: &str) -> bool {
    !handle.is_empty()
        && handle.len() <= 64
        && handle
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
}

fn normalize_selection(
    agent: &str,
    phase: TurnPhase,
    sel: ModelSelection,
) -> BridgeResult<Option<ModelSelection>> {
    let model = sel.model.trim().to_string();
    if model.is_empty() {
        return Ok(None);
    }
    if !is_valid_model_id(&model) {
        return Err(BridgeError::InvalidInput(format!(
            "model_overrides.{agent}.{phase}.model {model:?} contains invalid characters or starts with '-'"
        )));
    }
    let effort = sel
        .effort
        .map(|raw| raw.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    if let Some(ref eff) = effort
        && !PERMITTED_EFFORT_LEVELS.contains(&eff.as_str())
    {
        return Err(BridgeError::InvalidInput(format!(
            "model_overrides.{agent}.{phase}.effort {eff:?} is not allowed (expected one of: {})",
            PERMITTED_EFFORT_LEVELS.join(", ")
        )));
    }
    Ok(Some(ModelSelection { model, effort }))
}

/// Normalizes and syntactically validates a project's `model_overrides` map, pruning empty rows.
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] on invalid agent handles, unsafe model strings,
/// unsupported effort levels, or exceeding [`MAX_MODEL_OVERRIDE_AGENTS`].
pub fn normalize_model_overrides(
    raw: BTreeMap<String, AgentPhaseModelOverrides>,
) -> BridgeResult<BTreeMap<String, AgentPhaseModelOverrides>> {
    let mut out = BTreeMap::new();
    for (raw_agent, overrides) in raw {
        let agent = raw_agent
            .trim()
            .trim_start_matches('@')
            .to_ascii_lowercase();
        if agent.is_empty() {
            continue;
        }
        if !is_valid_agent_key(&agent) {
            return Err(BridgeError::InvalidInput(format!(
                "model_overrides contains an invalid agent handle: {agent:?}"
            )));
        }
        let cleaned = AgentPhaseModelOverrides {
            default: overrides
                .default
                .map(|s| normalize_selection(&agent, TurnPhase::Default, s))
                .transpose()?
                .flatten(),
            plan: overrides
                .plan
                .map(|s| normalize_selection(&agent, TurnPhase::Plan, s))
                .transpose()?
                .flatten(),
            implement: overrides
                .implement
                .map(|s| normalize_selection(&agent, TurnPhase::Implement, s))
                .transpose()?
                .flatten(),
            review: overrides
                .review
                .map(|s| normalize_selection(&agent, TurnPhase::Review, s))
                .transpose()?
                .flatten(),
        };
        if !cleaned.is_empty() {
            out.insert(agent, cleaned);
        }
    }
    if out.len() > MAX_MODEL_OVERRIDE_AGENTS {
        return Err(BridgeError::InvalidInput(format!(
            "model_overrides may configure at most {MAX_MODEL_OVERRIDE_AGENTS} agents"
        )));
    }
    Ok(out)
}

/// Validates every model + effort pair in `overrides` against the running Hub's per-harness model
/// catalog so invalid model names (such as `opus-5.6-high`) are rejected with actionable errors.
///
/// Agents not present in `catalog.agents` (e.g. remote/external dispatchers) pass syntactic
/// validation without being blocked.
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] when a configured agent selects a model or effort level
/// that is not valid for its harness.
pub fn validate_model_overrides_against_catalog(
    overrides: &BTreeMap<String, AgentPhaseModelOverrides>,
    catalog: &DispatchModelCatalogResponse,
) -> BridgeResult<()> {
    for (agent_id, phase_map) in overrides {
        let Some(agent_info) = catalog.agent_for(agent_id) else {
            continue;
        };
        let Some(harness) = catalog.harness_for(&agent_info.runtime) else {
            continue;
        };
        if harness.models.is_empty() {
            continue;
        }
        for (phase, sel) in phase_map.iter_phases() {
            let matching = harness.models.iter().find(|opt| opt.id == sel.model);
            let is_agent_default = agent_info
                .default_model
                .as_deref()
                .is_some_and(|m| m == sel.model);
            let Some(opt) = matching else {
                if is_agent_default {
                    continue;
                }
                let allowed: Vec<&str> = harness.models.iter().map(|m| m.id.as_str()).collect();
                return Err(BridgeError::InvalidInput(format!(
                    "model '{}' for {agent_id} ({phase}) is not valid for harness '{}' (choose one of: {})",
                    sel.model,
                    harness.display_name,
                    allowed.join(", ")
                )));
            };
            if let Some(ref effort) = sel.effort {
                if !opt.supports_effort {
                    return Err(BridgeError::InvalidInput(format!(
                        "model '{}' for {agent_id} ({phase}) does not accept a separate --effort override (effort is encoded in the model choice)",
                        sel.model
                    )));
                }
                if !opt.effort_levels.iter().any(|lvl| lvl == effort) {
                    return Err(BridgeError::InvalidInput(format!(
                        "effort '{effort}' is not valid for model '{}' on {agent_id} ({phase}); allowed: {}",
                        sel.model,
                        opt.effort_levels.join(", ")
                    )));
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_agy_models_handles_spinner_and_ansi_cleanly() {
        let raw = "\r⠋ Fetching available models...\r⠙ Fetching available models...\rgemini-4-neon-high            Gemini Neon (High)\n\x1b[0mgemini-4-neon-xhigh           Gemini Neon (XHigh)\ngemini-pro-orchestrator-neon  Orchestrator (Neon)\n";
        let parsed = parse_agy_models_output(raw);
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0].id, "gemini-4-neon-high");
        assert_eq!(parsed[0].label, "Gemini Neon (High)");
        assert!(!parsed[0].supports_effort);
        assert_eq!(parsed[2].id, "gemini-pro-orchestrator-neon");
        assert!(parsed[2].supports_effort);
    }

    #[test]
    fn phase_resolution_falls_back_to_default() {
        let overrides = AgentPhaseModelOverrides {
            default: Some(ModelSelection {
                model: "claude-sonnet-5-6".into(),
                effort: Some("medium".into()),
            }),
            plan: Some(ModelSelection {
                model: "fable".into(),
                effort: Some("high".into()),
            }),
            implement: None,
            review: Some(ModelSelection {
                model: "claude-opus-5-6".into(),
                effort: Some("high".into()),
            }),
        };
        assert_eq!(
            overrides.resolve_for_phase(TurnPhase::Plan).unwrap().model,
            "fable"
        );
        assert_eq!(
            overrides
                .resolve_for_phase(TurnPhase::Implement)
                .unwrap()
                .model,
            "claude-sonnet-5-6"
        );
        assert_eq!(
            overrides
                .resolve_for_phase(TurnPhase::Review)
                .unwrap()
                .model,
            "claude-opus-5-6"
        );
        assert_eq!(
            overrides
                .resolve_for_phase(TurnPhase::Default)
                .unwrap()
                .model,
            "claude-sonnet-5-6"
        );
    }

    #[test]
    fn catalog_validation_rejects_invalid_model_and_effort() {
        let mut catalog = DispatchModelCatalogResponse::curated_default();
        catalog.agents.push(AgentHarnessInfo {
            agent_id: "opus-mac".into(),
            display_name: Some("Tuppence".into()),
            runtime: "claude".into(),
            default_model: None,
            default_effort: None,
            allowed_projects: vec!["bridge".into()],
        });
        catalog.agents.push(AgentHarnessInfo {
            agent_id: "neon-mac".into(),
            display_name: Some("Neon".into()),
            runtime: "agy".into(),
            default_model: None,
            default_effort: None,
            allowed_projects: vec!["bridge".into()],
        });

        // Invalid model string like opus-5.6-high is rejected clearly
        let mut bad = BTreeMap::new();
        bad.insert(
            "opus-mac".into(),
            AgentPhaseModelOverrides {
                review: Some(ModelSelection {
                    model: "opus-5.6-high".into(),
                    effort: None,
                }),
                ..Default::default()
            },
        );
        let err = validate_model_overrides_against_catalog(&bad, &catalog).unwrap_err();
        assert!(err.to_string().contains("claude-opus-5-6"));

        // Valid claude-opus-5-6 + effort high + fable plan + gemini-4-neon-xhigh passes
        let mut good = BTreeMap::new();
        good.insert(
            "opus-mac".into(),
            AgentPhaseModelOverrides {
                plan: Some(ModelSelection {
                    model: "fable".into(),
                    effort: Some("high".into()),
                }),
                implement: Some(ModelSelection {
                    model: "claude-opus-5-6".into(),
                    effort: Some("medium".into()),
                }),
                review: Some(ModelSelection {
                    model: "claude-opus-5-6".into(),
                    effort: Some("high".into()),
                }),
                default: None,
            },
        );
        good.insert(
            "neon-mac".into(),
            AgentPhaseModelOverrides {
                plan: Some(ModelSelection {
                    model: "gemini-4-neon-xhigh".into(),
                    effort: None,
                }),
                ..Default::default()
            },
        );
        assert!(validate_model_overrides_against_catalog(&good, &catalog).is_ok());

        // Effort on an agy model that bakes effort into its ID is rejected
        let mut bad_eff = BTreeMap::new();
        bad_eff.insert(
            "neon-mac".into(),
            AgentPhaseModelOverrides {
                plan: Some(ModelSelection {
                    model: "gemini-4-neon-high".into(),
                    effort: Some("high".into()),
                }),
                ..Default::default()
            },
        );
        assert!(validate_model_overrides_against_catalog(&bad_eff, &catalog).is_err());
    }
}
