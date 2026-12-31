//! Open-Knowledge Project Memory domain model (`schema: bridge-memory/v1`).
//!
//! Project memories capture durable conventions, architectural decisions, workflows, gotchas,
//! glossary entries, and team preferences in a portable Markdown + YAML format. Memories are
//! scoped to a single project and retrieved across four recall tiers:
//!
//! - [`MemoryRecallMode::Pinned`]: always injected into matching turns within a character budget.
//! - [`MemoryRecallMode::Ambient`]: retrieved semantically + lexically per turn.
//! - [`MemoryRecallMode::Indexed`]: advertised in the compact `[MEMORY INDEX]` concept directory
//!   and fetched on demand.
//! - [`MemoryRecallMode::Hidden`]: archived or superseded; excluded from recall and index prompts.

mod checkpoint;
mod prompt;
mod yaml;

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::error::{BridgeError, BridgeResult};
use crate::masking::redact_secrets;
use crate::skill::SkillMode;

pub use checkpoint::{
    CheckpointSections, PinnedBudgetCheck, PinnedBudgetEntry, PlaybookSections,
    build_checkpoint_triggers, build_pinned_budget_decision_request,
    build_pinned_budget_decision_target, evaluate_pinned_budget, format_checkpoint_body,
    format_playbook_body, normalize_checkpoint_slug, normalize_playbook_slug,
    parse_checkpoint_sections, parse_pinned_budget_decision_target, parse_playbook_sections,
};
pub use prompt::{
    FormattedMemoryPrompt, MemoryPromptInput, compute_pinned_revision, format_memory_prompt_section,
};
pub use yaml::{ParsedMemoryDocument, parse_memory_markdown, render_memory_markdown};

/// Open-Knowledge Memory Format v1 schema identifier.
pub const MEMORY_SCHEMA_V1: &str = "bridge-memory/v1";
/// Maximum length of a memory slug (ASCII characters).
pub const MAX_MEMORY_SLUG_CHARS: usize = 80;
/// Maximum length of a memory title (Unicode scalar values).
pub const MAX_MEMORY_TITLE_CHARS: usize = 160;
/// Maximum length of a memory body (Unicode scalar values).
pub const MAX_MEMORY_BODY_CHARS: usize = 16_000;
/// Maximum number of concept tags per memory.
pub const MAX_MEMORY_CONCEPTS: usize = 24;
/// Maximum length of a single concept tag (Unicode scalar values).
pub const MAX_MEMORY_CONCEPT_CHARS: usize = 48;
/// Maximum number of trigger phrases per memory.
pub const MAX_MEMORY_TRIGGERS: usize = 24;
/// Maximum length of a single trigger phrase (Unicode scalar values).
pub const MAX_MEMORY_TRIGGER_CHARS: usize = 80;
/// Maximum number of graph links per memory.
pub const MAX_MEMORY_LINKS: usize = 32;
/// Maximum length of a link target reference.
pub const MAX_MEMORY_LINK_TARGET_CHARS: usize = 160;
/// Maximum length of a custom kind suffix (`custom:<slug>`).
pub const MAX_CUSTOM_MEMORY_KIND_SLUG_CHARS: usize = 48;
/// Default memory priority (`0..=100`).
pub const DEFAULT_MEMORY_PRIORITY: u8 = 50;
/// Maximum memory priority (`0..=100`).
pub const MAX_MEMORY_PRIORITY: u8 = 100;
/// Default kind used when omitted in inputs or frontmatter.
pub const DEFAULT_MEMORY_KIND: &str = "decision";
/// Built-in canonical memory kinds.
pub const BUILTIN_MEMORY_KINDS: [&str; 9] = [
    "preference",
    "decision",
    "architecture",
    "workflow",
    "gotcha",
    "glossary",
    "person",
    "checkpoint",
    "playbook",
];

/// Approximate characters per estimated LLM token used across memory budgets and meters.
pub const CHARS_PER_ESTIMATED_TOKEN: usize = 4;
/// Default estimated token budget for `[PINNED MEMORIES]` (`~10,000` tokens).
pub const DEFAULT_PINNED_TOKEN_BUDGET: usize = 10_000;
/// Default character budget for `[PINNED MEMORIES]` (`~10,000` estimated tokens).
pub const DEFAULT_PINNED_CHAR_BUDGET: usize = 40_000;
/// Minimum allowed `pinned_char_budget`.
pub const MIN_PINNED_CHAR_BUDGET: usize = 500;
/// Maximum allowed `pinned_char_budget` (`~15,000` estimated tokens).
pub const MAX_PINNED_CHAR_BUDGET: usize = 60_000;

/// Default maximum number of memories auto-captured per completed agent turn.
pub const DEFAULT_AUTO_CAPTURE_MAX_PER_TURN: u8 = 2;
/// Minimum allowed `auto_capture_max_per_turn`.
pub const MIN_AUTO_CAPTURE_MAX_PER_TURN: u8 = 1;
/// Maximum allowed `auto_capture_max_per_turn`.
pub const MAX_AUTO_CAPTURE_MAX_PER_TURN: u8 = 5;

/// `action_kind` for pinned memory budget overflow decision cards.
pub const PINNED_BUDGET_DECISION_ACTION_KIND: &str = "memory_pinned_budget";
/// Decision card option: evict lowest-priority pinned memories to Ambient and pin the candidate.
pub const PINNED_BUDGET_OPT_EVICT: &str = "Evict lowest-priority pinned & pin this";
/// Decision card option: compact existing pinned memories to fit under the budget.
pub const PINNED_BUDGET_OPT_COMPACT: &str = "Compact pinned memories to fit";
/// Decision card option: keep the proposed memory as Ambient instead of Pinned.
pub const PINNED_BUDGET_OPT_KEEP_AMBIENT: &str = "Keep as Ambient instead";
/// Decision card option: discard the proposed pinned memory.
pub const PINNED_BUDGET_OPT_DISCARD: &str = "Discard proposed memory";

/// Fixed per-item Markdown framing chars in `[PINNED MEMORIES]` (`### <title> [<kind> · slug:<slug>]\n<body>\n\n`).
const PINNED_ITEM_FRAMING_CHARS: usize = 26;

/// Default character budget for `[RECALLED MEMORIES]`.
pub const DEFAULT_AMBIENT_CHAR_BUDGET: usize = 4_000;
/// Minimum allowed `ambient_char_budget`.
pub const MIN_AMBIENT_CHAR_BUDGET: usize = 500;
/// Maximum allowed `ambient_char_budget`.
pub const MAX_AMBIENT_CHAR_BUDGET: usize = 12_000;

/// Default maximum number of ambient memories retrieved per turn.
pub const DEFAULT_AMBIENT_TOP_K: usize = 5;
/// Minimum allowed `ambient_top_k`.
pub const MIN_AMBIENT_TOP_K: usize = 1;
/// Maximum allowed `ambient_top_k`.
pub const MAX_AMBIENT_TOP_K: usize = 20;

/// Default minimum cosine similarity threshold in basis points (`3500` = `0.35`).
pub const DEFAULT_MIN_SIMILARITY_BPS: u16 = 3_500;
/// Minimum allowed `min_similarity_bps` (`1000` = `0.10`).
pub const MIN_SIMILARITY_BPS: u16 = 1_000;
/// Maximum allowed `min_similarity_bps` (`9500` = `0.95`).
pub const MAX_SIMILARITY_BPS: u16 = 9_500;

/// Hard character cap for the compact `[MEMORY INDEX]` concept directory in prompts.
pub const MAX_MEMORY_INDEX_PROMPT_CHARS: usize = 400;

/// Maximum retained rows in `memory_recall_log` per project.
pub const MAX_MEMORY_RECALL_LOG_PER_PROJECT: usize = 5_000;

const MAX_EMBEDDING_PROVIDER_CHARS: usize = 64;
const MAX_EMBEDDING_MODEL_CHARS: usize = 128;

/// Recall tier controlling how and when a [`ProjectMemory`] enters agent context.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum MemoryRecallMode {
    /// Always injected into matching turns (within `pinned_char_budget`).
    Pinned,
    /// Recalled semantically + lexically when relevant to the turn.
    #[default]
    Ambient,
    /// Advertised in `[MEMORY INDEX]` and fetched on demand via search/get tools.
    Indexed,
    /// Archived or superseded; omitted from recall and concept index.
    Hidden,
}

impl MemoryRecallMode {
    /// All recall modes in canonical display order.
    pub const ALL: [Self; 4] = [Self::Pinned, Self::Ambient, Self::Indexed, Self::Hidden];

    /// Canonical `snake_case` identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pinned => "pinned",
            Self::Ambient => "ambient",
            Self::Indexed => "indexed",
            Self::Hidden => "hidden",
        }
    }
}

impl fmt::Display for MemoryRecallMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for MemoryRecallMode {
    type Err = BridgeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "pinned" => Ok(Self::Pinned),
            "ambient" => Ok(Self::Ambient),
            "indexed" => Ok(Self::Indexed),
            "hidden" => Ok(Self::Hidden),
            other => Err(BridgeError::InvalidInput(format!(
                "invalid memory recall mode '{other}' (expected pinned, ambient, indexed, or hidden)"
            ))),
        }
    }
}

/// Origin of a [`ProjectMemory`].
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum MemorySource {
    /// Authored or curated directly by a human.
    #[default]
    Human,
    /// Captured autonomously by an agent via MCP tools.
    Agent,
    /// Loaded from `.bridge/memories/` on the project's default branch.
    Repo,
    /// Imported from portable Open-Knowledge Markdown files.
    Import,
}

impl MemorySource {
    /// All memory sources in canonical display order.
    pub const ALL: [Self; 4] = [Self::Human, Self::Agent, Self::Repo, Self::Import];

    /// Canonical `snake_case` identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Human => "human",
            Self::Agent => "agent",
            Self::Repo => "repo",
            Self::Import => "import",
        }
    }
}

impl fmt::Display for MemorySource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for MemorySource {
    type Err = BridgeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "human" => Ok(Self::Human),
            "agent" => Ok(Self::Agent),
            "repo" => Ok(Self::Repo),
            "import" => Ok(Self::Import),
            other => Err(BridgeError::InvalidInput(format!(
                "invalid memory source '{other}' (expected human, agent, repo, or import)"
            ))),
        }
    }
}

/// Trust/review confidence of a [`ProjectMemory`].
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum MemoryConfidence {
    /// Confirmed by a human or verified repo rule.
    #[default]
    Confirmed,
    /// Inferred by an agent from observed project activity.
    Inferred,
    /// Pending human review (e.g. an agent-proposed pinned rule).
    NeedsReview,
}

impl MemoryConfidence {
    /// All confidence states in canonical display order.
    pub const ALL: [Self; 3] = [Self::Confirmed, Self::Inferred, Self::NeedsReview];

    /// Canonical `snake_case` identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Confirmed => "confirmed",
            Self::Inferred => "inferred",
            Self::NeedsReview => "needs_review",
        }
    }
}

impl fmt::Display for MemoryConfidence {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for MemoryConfidence {
    type Err = BridgeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "confirmed" => Ok(Self::Confirmed),
            "inferred" => Ok(Self::Inferred),
            "needs_review" | "needs-review" => Ok(Self::NeedsReview),
            other => Err(BridgeError::InvalidInput(format!(
                "invalid memory confidence '{other}' (expected confirmed, inferred, or needs_review)"
            ))),
        }
    }
}

/// Per-project policy controlling automatic post-turn memory capture (`ambient` tier).
///
/// `pinned` memories are governed independently by `require_pin_approval` and are never
/// auto-pinned without explicit human approval.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum MemoryAutoCapturePolicy {
    /// Agents may auto-capture `ambient` memories at their discretion within per-turn caps.
    #[default]
    AgentDiscretion,
    /// Auto-captured `ambient` memories are staged as `needs_review` for human approval.
    RequireApproval,
    /// Automatic post-turn memory capture is disabled for this project.
    Disabled,
}

impl MemoryAutoCapturePolicy {
    /// All auto-capture policies in canonical display order.
    pub const ALL: [Self; 3] = [Self::AgentDiscretion, Self::RequireApproval, Self::Disabled];

    /// Canonical `snake_case` identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AgentDiscretion => "agent_discretion",
            Self::RequireApproval => "require_approval",
            Self::Disabled => "disabled",
        }
    }
}

impl fmt::Display for MemoryAutoCapturePolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for MemoryAutoCapturePolicy {
    type Err = BridgeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "agent_discretion" | "agent-discretion" => Ok(Self::AgentDiscretion),
            "require_approval" | "require-approval" => Ok(Self::RequireApproval),
            "disabled" => Ok(Self::Disabled),
            other => Err(BridgeError::InvalidInput(format!(
                "invalid memory auto_capture_policy '{other}' (expected agent_discretion, require_approval, or disabled)"
            ))),
        }
    }
}

/// Estimates LLM token count from character length (`ceil(chars / 4)`).
#[must_use]
pub const fn estimate_tokens(chars: usize) -> usize {
    chars.div_ceil(CHARS_PER_ESTIMATED_TOKEN)
}

/// Estimates the rendered character footprint of a single memory inside `[PINNED MEMORIES]`,
/// consistent with [`format_memory_prompt_section`].
#[must_use]
pub fn estimate_memory_pinned_chars(title: &str, body: &str) -> usize {
    let title_chars = title.trim().chars().count();
    let body_chars = body.trim().chars().count();
    if title_chars == 0 && body_chars == 0 {
        return 0;
    }
    let estimated_slug_chars = title_chars.min(MAX_MEMORY_SLUG_CHARS);
    PINNED_ITEM_FRAMING_CHARS
        .saturating_add(title_chars)
        .saturating_add(estimated_slug_chars)
        .saturating_add(body_chars)
}

/// Estimates the rendered token footprint of a single memory inside `[PINNED MEMORIES]`.
#[must_use]
pub fn estimate_memory_pinned_tokens(title: &str, body: &str) -> usize {
    estimate_tokens(estimate_memory_pinned_chars(title, body))
}

/// Directed relationship between two memories or between a memory and external evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryLinkRel {
    /// Soft topical association with another memory slug or ID.
    RelatesTo,
    /// Replaces an older memory in the same project (auto-demoting the target to `hidden`).
    Supersedes,
    /// Flags a contradiction with another memory for review.
    Contradicts,
    /// Points to supporting evidence (PR number, commit SHA, doc path, or run ID).
    Evidence,
}

impl MemoryLinkRel {
    /// All link relations in canonical display order.
    pub const ALL: [Self; 4] = [
        Self::RelatesTo,
        Self::Supersedes,
        Self::Contradicts,
        Self::Evidence,
    ];

    /// Canonical `snake_case` identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::RelatesTo => "relates_to",
            Self::Supersedes => "supersedes",
            Self::Contradicts => "contradicts",
            Self::Evidence => "evidence",
        }
    }
}

impl fmt::Display for MemoryLinkRel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for MemoryLinkRel {
    type Err = BridgeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "relates_to" | "relates-to" => Ok(Self::RelatesTo),
            "supersedes" => Ok(Self::Supersedes),
            "contradicts" => Ok(Self::Contradicts),
            "evidence" => Ok(Self::Evidence),
            other => Err(BridgeError::InvalidInput(format!(
                "invalid memory link relation '{other}' (expected relates_to, supersedes, contradicts, or evidence)"
            ))),
        }
    }
}

/// Typed link edge attached to a [`ProjectMemory`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct MemoryLink {
    /// Relationship type.
    pub rel: MemoryLinkRel,
    /// Target memory slug/ID or external evidence reference.
    pub target: String,
}

/// Optional targeting filter restricting which agents and turn modes receive a memory.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryScope {
    /// Allowed agent handles (case-insensitive). Empty matches all agents.
    #[serde(default)]
    pub agents: Vec<String>,
    /// Allowed turn modes. Empty matches all modes.
    #[serde(default)]
    pub modes: Vec<SkillMode>,
}

impl MemoryScope {
    /// Returns `true` when this scope places no restrictions on agents or modes.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.agents.is_empty() && self.modes.is_empty()
    }

    /// Returns `true` when this scope matches the given `(agent_id, mode)`.
    ///
    /// - Empty `self.agents` matches all agents; non-empty matches `agent_id` case-insensitively.
    /// - Empty `self.modes` matches all modes; non-empty requires `mode` to be present in `self.modes`.
    /// - `None` (or blank `agent_id`) leaves that axis unfiltered (e.g. interactive recall testing).
    #[must_use]
    pub fn matches(&self, agent_id: Option<&str>, mode: Option<SkillMode>) -> bool {
        let agent_ok = match agent_id.map(str::trim).filter(|s| !s.is_empty()) {
            None => true,
            Some(aid) => {
                self.agents.is_empty()
                    || self
                        .agents
                        .iter()
                        .any(|allowed| allowed.trim().eq_ignore_ascii_case(aid))
            }
        };
        let mode_ok = match mode {
            None => true,
            Some(m) => self.modes.is_empty() || self.modes.contains(&m),
        };
        agent_ok && mode_ok
    }
}

/// Stored project memory record (`bridge-memory/v1`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectMemory {
    /// Unique identifier (UUID for Hub-stored memories, or `"repo:<path>"` for repo-only entries).
    pub id: String,
    /// Owning project slug (normalized lowercase).
    pub project_slug: String,
    /// Project-unique URL/file-safe slug (`[a-z0-9-]`, max 80 chars).
    pub slug: String,
    /// Concise title (max 160 chars, secret-redacted).
    pub title: String,
    /// Markdown body (max 16,000 chars, secret-redacted).
    pub body: String,
    /// Recall tier (`pinned`, `ambient`, `indexed`, `hidden`).
    pub recall: MemoryRecallMode,
    /// Built-in kind (`preference|decision|architecture|workflow|gotcha|glossary|person|checkpoint|playbook`) or `custom:<slug>`.
    pub kind: String,
    /// Normalized lowercase concept tags (max 24, max 48 chars each).
    #[serde(default)]
    pub concepts: Vec<String>,
    /// Explicit recall trigger phrases/keywords (max 24).
    #[serde(default)]
    pub triggers: Vec<String>,
    /// Optional agent and turn-mode targeting scope.
    #[serde(default)]
    pub scope: MemoryScope,
    /// Priority rank (`0..=100`, default `50`; higher injects first).
    #[serde(default = "default_memory_priority")]
    pub priority: u8,
    /// Origin of the memory.
    pub source: MemorySource,
    /// Relative path inside the repo when mirrored or sourced from `.bridge/memories/`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_path: Option<String>,
    /// Handle of the human or agent that authored the memory.
    pub author_id: String,
    /// Review/trust confidence level.
    #[serde(default)]
    pub confidence: MemoryConfidence,
    /// Typed graph links (`relates_to`, `supersedes`, `contradicts`, `evidence`).
    #[serde(default)]
    pub links: Vec<MemoryLink>,
    /// Extensible free-form metadata map (deterministic key ordering).
    #[serde(default)]
    pub meta: BTreeMap<String, Value>,
    /// Deterministic SHA-256 hex digest over `(title, kind, concepts, triggers, body)`.
    pub content_hash: String,
    /// Cumulative number of times this memory has been recalled into a turn.
    #[serde(default)]
    pub recall_count: u64,
    /// RFC 3339 UTC timestamp of the most recent recall, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_recalled_at: Option<String>,
    /// `true` when an up-to-date embedding matching `content_hash` is stored.
    #[serde(default)]
    pub embedded: bool,
    /// RFC 3339 UTC creation timestamp.
    pub created_at: String,
    /// RFC 3339 UTC last update timestamp.
    pub updated_at: String,
}

/// Input payload for creating a [`ProjectMemory`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateProjectMemory {
    /// Owning project slug (populated from path on REST requests).
    #[serde(default)]
    pub project_slug: String,
    /// Optional slug; auto-slugified from `title` when `None` or blank.
    #[serde(default)]
    pub slug: Option<String>,
    /// Concise title.
    pub title: String,
    /// Markdown body.
    pub body: String,
    /// Recall tier (defaults to `ambient`).
    #[serde(default)]
    pub recall: MemoryRecallMode,
    /// Built-in kind or `custom:<slug>` (defaults to `"decision"`).
    #[serde(default = "default_memory_kind")]
    pub kind: String,
    /// Concept tags.
    #[serde(default)]
    pub concepts: Vec<String>,
    /// Explicit recall trigger phrases/keywords.
    #[serde(default)]
    pub triggers: Vec<String>,
    /// Optional agent/mode scope.
    #[serde(default)]
    pub scope: MemoryScope,
    /// Priority (`0..=100`, default `50`).
    #[serde(default = "default_memory_priority")]
    pub priority: u8,
    /// Memory source (defaults to `human`).
    #[serde(default)]
    pub source: MemorySource,
    /// Relative path inside repo, when sourced from or mirrored to `.bridge/memories/`.
    #[serde(default)]
    pub repo_path: Option<String>,
    /// Author handle.
    #[serde(default)]
    pub author_id: String,
    /// Confidence level (defaults to `confirmed`).
    #[serde(default)]
    pub confidence: MemoryConfidence,
    /// Typed graph links.
    #[serde(default)]
    pub links: Vec<MemoryLink>,
    /// Extensible key/value metadata.
    #[serde(default)]
    pub meta: BTreeMap<String, Value>,
}

impl Default for CreateProjectMemory {
    fn default() -> Self {
        Self {
            project_slug: String::new(),
            slug: None,
            title: String::new(),
            body: String::new(),
            recall: MemoryRecallMode::Ambient,
            kind: default_memory_kind(),
            concepts: Vec::new(),
            triggers: Vec::new(),
            scope: MemoryScope::default(),
            priority: DEFAULT_MEMORY_PRIORITY,
            source: MemorySource::Human,
            repo_path: None,
            author_id: String::new(),
            confidence: MemoryConfidence::Confirmed,
            links: Vec::new(),
            meta: BTreeMap::new(),
        }
    }
}

#[allow(clippy::option_option)]
fn tri_state<'de, D, T>(de: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(de).map(Some)
}

/// Partial update payload for an existing [`ProjectMemory`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[allow(clippy::option_option)]
pub struct UpdateProjectMemory {
    /// Updated slug.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
    /// Updated title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Updated Markdown body.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    /// Updated recall tier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recall: Option<MemoryRecallMode>,
    /// Updated kind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// Replacement concept list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub concepts: Option<Vec<String>>,
    /// Replacement trigger list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub triggers: Option<Vec<String>>,
    /// Replacement scope.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<MemoryScope>,
    /// Updated priority (`0..=100`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<u8>,
    /// Updated source (e.g. during import overwrite).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<MemorySource>,
    /// Updated repo path (`Some(None)` clears, `Some(Some(p))` sets).
    #[serde(
        default,
        deserialize_with = "tri_state",
        skip_serializing_if = "Option::is_none"
    )]
    pub repo_path: Option<Option<String>>,
    /// Updated confidence level.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<MemoryConfidence>,
    /// Replacement links list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub links: Option<Vec<MemoryLink>>,
    /// Replacement metadata map.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meta: Option<BTreeMap<String, Value>>,
    /// Admin review action: `Some(true)` promotes a proposed memory to `pinned` + `confirmed`;
    /// `Some(false)` keeps it `ambient` (unless `recall` is explicitly provided) and `confirmed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approve_pin: Option<bool>,
}

/// Filter parameters for [`crate::BridgeStore::list_memories`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryFilter {
    /// Optional project slug filter (normalized lowercase).
    #[serde(default)]
    pub project_slug: Option<String>,
    /// Single recall mode filter.
    #[serde(default)]
    pub recall: Option<MemoryRecallMode>,
    /// Multi-mode recall filter (when non-empty, restricts to these modes).
    #[serde(default)]
    pub recall_modes: Vec<MemoryRecallMode>,
    /// When `true`, omits [`MemoryRecallMode::Hidden`] entries.
    #[serde(default)]
    pub exclude_hidden: bool,
    /// Filter by exact kind (case-insensitive).
    #[serde(default)]
    pub kind: Option<String>,
    /// Filter by exact normalized concept tag (uses `memory_concepts` inverted index).
    #[serde(default)]
    pub concept: Option<String>,
    /// Filter by memory source.
    #[serde(default)]
    pub source: Option<MemorySource>,
    /// Filter by confidence state.
    #[serde(default)]
    pub confidence: Option<MemoryConfidence>,
    /// Filter by agent scope (`MemoryScope::matches`).
    #[serde(default)]
    pub agent_id: Option<String>,
    /// Filter by turn mode scope (`MemoryScope::matches`).
    #[serde(default)]
    pub mode: Option<SkillMode>,
    /// Optional case-insensitive substring query across title, body, slug, concepts, and triggers.
    #[serde(default)]
    pub query: Option<String>,
    /// Optional maximum number of memories to return.
    #[serde(default)]
    pub limit: Option<usize>,
}

/// Per-project configuration governing memory budgets, recall thresholds, governance, and embeddings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectMemorySettings {
    /// Owning project slug (normalized lowercase).
    pub project_slug: String,
    /// Character budget for `[PINNED MEMORIES]` (`500..=60000`, default `40000` / `~10,000` tokens).
    #[serde(default = "default_pinned_char_budget")]
    pub pinned_char_budget: usize,
    /// Character budget for `[RECALLED MEMORIES]` (`500..=12000`, default `4000`).
    #[serde(default = "default_ambient_char_budget")]
    pub ambient_char_budget: usize,
    /// Maximum number of ambient memories retrieved per turn (`1..=20`, default `5`).
    #[serde(default = "default_ambient_top_k")]
    pub ambient_top_k: usize,
    /// Minimum cosine similarity threshold in basis points (`1000..=9500`, default `3500`).
    #[serde(default = "default_min_similarity_bps")]
    pub min_similarity_bps: u16,
    /// When `true` (default), agent-proposed `pinned` memories enter as `ambient` + `needs_review`.
    #[serde(default = "default_true")]
    pub require_pin_approval: bool,
    /// Policy governing automatic post-turn capture of `ambient` memories.
    #[serde(default)]
    pub auto_capture_policy: MemoryAutoCapturePolicy,
    /// Maximum number of memories auto-captured per completed agent turn (`1..=5`, default `2`).
    #[serde(default = "default_auto_capture_max_per_turn")]
    pub auto_capture_max_per_turn: u8,
    /// When `true`, mirror Hub memories as `.bridge/memories/*.md` on disk (default `false`).
    #[serde(default)]
    pub mirror_to_disk: bool,
    /// Optional per-project embedding provider override (e.g. `"ollama"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embedding_provider: Option<String>,
    /// Optional per-project embedding model override (e.g. `"nomic-embed-text"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embedding_model: Option<String>,
    /// RFC 3339 UTC timestamp of the last settings update (empty when never persisted).
    #[serde(default)]
    pub updated_at: String,
}

impl ProjectMemorySettings {
    /// Constructs default settings for `project_slug`.
    #[must_use]
    pub fn default_for_project(project_slug: impl Into<String>) -> Self {
        Self {
            project_slug: project_slug.into().trim().to_ascii_lowercase(),
            pinned_char_budget: DEFAULT_PINNED_CHAR_BUDGET,
            ambient_char_budget: DEFAULT_AMBIENT_CHAR_BUDGET,
            ambient_top_k: DEFAULT_AMBIENT_TOP_K,
            min_similarity_bps: DEFAULT_MIN_SIMILARITY_BPS,
            require_pin_approval: true,
            auto_capture_policy: MemoryAutoCapturePolicy::default(),
            auto_capture_max_per_turn: DEFAULT_AUTO_CAPTURE_MAX_PER_TURN,
            mirror_to_disk: false,
            embedding_provider: None,
            embedding_model: None,
            updated_at: String::new(),
        }
    }

    /// Returns the estimated token budget corresponding to `pinned_char_budget`.
    #[must_use]
    pub const fn pinned_token_budget(&self) -> usize {
        estimate_tokens(self.pinned_char_budget)
    }
}

/// Partial update patch for [`ProjectMemorySettings`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[allow(clippy::option_option)]
pub struct UpdateProjectMemorySettings {
    /// Updated `pinned_char_budget` (`500..=60000`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_char_budget: Option<usize>,
    /// Updated `ambient_char_budget` (`500..=12000`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ambient_char_budget: Option<usize>,
    /// Updated `ambient_top_k` (`1..=20`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ambient_top_k: Option<usize>,
    /// Updated `min_similarity_bps` (`1000..=9500`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_similarity_bps: Option<u16>,
    /// Updated `require_pin_approval` toggle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub require_pin_approval: Option<bool>,
    /// Updated `auto_capture_policy`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_capture_policy: Option<MemoryAutoCapturePolicy>,
    /// Updated `auto_capture_max_per_turn` (`1..=5`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_capture_max_per_turn: Option<u8>,
    /// Updated `mirror_to_disk` toggle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mirror_to_disk: Option<bool>,
    /// Updated embedding provider (`Some(None)` clears back to hub default).
    #[serde(
        default,
        deserialize_with = "tri_state",
        skip_serializing_if = "Option::is_none"
    )]
    pub embedding_provider: Option<Option<String>>,
    /// Updated embedding model (`Some(None)` clears back to hub default).
    #[serde(
        default,
        deserialize_with = "tri_state",
        skip_serializing_if = "Option::is_none"
    )]
    pub embedding_model: Option<Option<String>>,
}

/// Stored dense vector embedding for a [`ProjectMemory`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemoryEmbeddingRecord {
    /// Owning memory ID.
    pub memory_id: String,
    /// Owning project slug (normalized lowercase).
    pub project_slug: String,
    /// Embedding provider name (e.g. `"ollama"`).
    pub provider: String,
    /// Embedding model name (e.g. `"nomic-embed-text"`).
    pub model: String,
    /// Vector dimensionality (`vector.len()`).
    pub dims: usize,
    /// `content_hash` of the memory at the time this embedding was computed.
    pub content_hash: String,
    /// L2-normalized embedding vector.
    pub vector: Vec<f32>,
    /// RFC 3339 UTC timestamp when this embedding was stored.
    pub updated_at: String,
}

/// Ranked ambient recall hit returned by hybrid semantic + lexical memory retrieval.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemoryRecallHit {
    /// Recalled memory record.
    pub memory: ProjectMemory,
    /// Combined ranking score.
    pub score: f64,
    /// Cosine similarity component when embeddings were available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vector_score: Option<f64>,
    /// Lexical BM25 component when matched by FTS5.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lexical_score: Option<f64>,
    /// Additive boost from explicit trigger/concept matches.
    #[serde(default)]
    pub trigger_boost: f64,
    /// Concise human-readable explanation of why this memory was recalled.
    #[serde(default)]
    pub reason: String,
}

/// Summary breakdown of a project's memories across recall modes and review queue.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryRecallCounts {
    /// Count of `pinned` memories.
    pub pinned: usize,
    /// Count of `ambient` memories.
    pub ambient: usize,
    /// Count of `indexed` memories.
    pub indexed: usize,
    /// Count of `hidden` memories.
    pub hidden: usize,
    /// Count of memories with `confidence == MemoryConfidence::NeedsReview`.
    pub needs_review: usize,
}

/// Live health and coverage status of the project's embedding backend.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryEmbeddingStatus {
    /// Active embedding provider name (e.g. `"ollama"`, `"none"`).
    pub provider: String,
    /// Active embedding model identifier, when configured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Whether the provider is currently reachable and ready.
    pub available: bool,
    /// Number of embeddable (non-hidden) memories with an up-to-date vector.
    pub embedded_count: usize,
    /// Total number of embeddable (non-hidden) memories in the project.
    pub total_embeddable: usize,
    /// Active retrieval mode (`"hybrid"` or `"lexical_fallback"`).
    pub mode: String,
}

/// Response returned by `GET /api/projects/{slug}/memories`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectMemoriesResponse {
    /// Project slug.
    pub project_slug: String,
    /// Active project memory settings.
    pub settings: ProjectMemorySettings,
    /// Breakdown of memories by recall mode and `needs_review`.
    pub counts: MemoryRecallCounts,
    /// Total character length of active `pinned` memories.
    pub pinned_chars_used: usize,
    /// Estimated token count of active `pinned` memories.
    #[serde(default)]
    pub pinned_token_count: usize,
    /// Estimated token budget corresponding to `settings.pinned_char_budget`.
    #[serde(default)]
    pub pinned_token_budget: usize,
    /// Embedding backend health and index coverage.
    pub embedding_status: MemoryEmbeddingStatus,
    /// Trusted git ref read for repo memories, when inspected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_ref: Option<String>,
    /// Commit SHA of `repo_ref`, when inspected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_commit_sha: Option<String>,
    /// Non-fatal diagnostic if the local checkout could not be inspected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_error: Option<String>,
    /// Per-file non-fatal warnings for skipped or malformed repo memories.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    /// Combined project memories.
    #[serde(default)]
    pub memories: Vec<ProjectMemory>,
}

/// Full recall payload returned by `POST /api/projects/{slug}/memories/recall` and the dispatcher.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemoryRecallResponse {
    /// Owning project slug.
    pub project_slug: String,
    /// Pinned memories included within `pinned_budget`.
    #[serde(default)]
    pub pinned: Vec<ProjectMemory>,
    /// Characters consumed by rendered pinned memories.
    pub pinned_chars: usize,
    /// Configured character budget for pinned memories.
    pub pinned_budget: usize,
    /// Estimated token count of rendered pinned memories.
    #[serde(default)]
    pub pinned_token_count: usize,
    /// Estimated token budget for pinned memories.
    #[serde(default)]
    pub pinned_token_budget: usize,
    /// Number of matching pinned memories dropped due to budget overflow.
    pub pinned_dropped: usize,
    /// Deterministic SHA-256 revision hash of the pinned set (for resume skip optimization).
    pub pinned_revision: String,
    /// Ranked ambient recall hits included within `ambient_budget`.
    #[serde(default)]
    pub ambient: Vec<MemoryRecallHit>,
    /// Characters consumed by rendered ambient memories.
    pub ambient_chars: usize,
    /// Configured character budget for ambient memories.
    pub ambient_budget: usize,
    /// Distinct concepts advertised in `[MEMORY INDEX]`.
    #[serde(default)]
    pub indexed_concepts: Vec<String>,
    /// Total count of indexed (non-pinned, non-hidden) memories available on demand.
    pub indexed_count: usize,
    /// Retrieval strategy actually executed (`"hybrid"` or `"lexical_fallback"`).
    pub retrieval_mode: String,
    /// Embedding provider consulted (or `"none"`).
    pub embedding_provider: String,
    /// Embedding model consulted, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embedding_model: Option<String>,
    /// Rendered prompt block combining `[PINNED MEMORIES]`, `[RECALLED MEMORIES]`, and `[MEMORY INDEX]`.
    pub prompt_section: String,
}

/// Persisted telemetry entry recording one memory injection into a dispatch run or recall call.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemoryRecallLogEntry {
    /// Monotonic log row ID.
    pub id: i64,
    /// Owning project slug.
    pub project_slug: String,
    /// Recalled memory ID.
    pub memory_id: String,
    /// Title snapshot (or live title when the memory still exists).
    pub memory_title: String,
    /// Slug snapshot (or live slug when the memory still exists).
    pub memory_slug: String,
    /// Associated dispatch run ID, if triggered by a dispatched turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    /// Agent handle that received the recalled memory.
    pub agent_id: String,
    /// Recall tier under which the memory was injected.
    pub recall_mode: MemoryRecallMode,
    /// Match score for ambient hits (`None` for pinned rules).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub score: Option<f64>,
    /// Short explanation of why the memory was injected.
    #[serde(default)]
    pub reason: String,
    /// RFC 3339 UTC timestamp when the recall occurred.
    pub created_at: String,
}

/// Input payload for recording a recall telemetry event via [`crate::BridgeStore::record_memory_recalls`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecordMemoryRecall {
    /// Owning project slug.
    pub project_slug: String,
    /// Recalled memory ID.
    pub memory_id: String,
    /// Optional title snapshot (auto-filled from `project_memories` when blank).
    #[serde(default)]
    pub memory_title: String,
    /// Optional slug snapshot (auto-filled from `project_memories` when blank).
    #[serde(default)]
    pub memory_slug: String,
    /// Associated dispatch run ID, if any.
    #[serde(default)]
    pub run_id: Option<String>,
    /// Agent handle that received the memory.
    pub agent_id: String,
    /// Recall tier under which the memory was injected.
    pub recall_mode: MemoryRecallMode,
    /// Match score for ambient hits (`None` for pinned rules).
    #[serde(default)]
    pub score: Option<f64>,
    /// Short reason string (e.g. `"pinned"` or `"hybrid 0.84"`).
    #[serde(default)]
    pub reason: String,
}

/// Compact summary row returned by the memory index endpoint and MCP tool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryIndexEntry {
    /// Memory ID.
    pub id: String,
    /// Project-unique slug.
    pub slug: String,
    /// Memory title.
    pub title: String,
    /// Recall tier.
    pub recall: MemoryRecallMode,
    /// Memory kind.
    pub kind: String,
    /// Concept tags.
    #[serde(default)]
    pub concepts: Vec<String>,
    /// Priority (`0..=100`).
    pub priority: u8,
    /// Origin source.
    pub source: MemorySource,
    /// Review confidence.
    pub confidence: MemoryConfidence,
    /// RFC 3339 UTC last update timestamp.
    pub updated_at: String,
}

impl MemoryIndexEntry {
    /// Builds a compact index entry from a full [`ProjectMemory`].
    #[must_use]
    pub fn from_memory(memory: &ProjectMemory) -> Self {
        Self {
            id: memory.id.clone(),
            slug: memory.slug.clone(),
            title: memory.title.clone(),
            recall: memory.recall,
            kind: memory.kind.clone(),
            concepts: memory.concepts.clone(),
            priority: memory.priority,
            source: memory.source,
            confidence: memory.confidence,
            updated_at: memory.updated_at.clone(),
        }
    }
}

/// Response returned by `bridge_memory_index` / compact concept-directory queries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryIndexResponse {
    /// Owning project slug.
    pub project_slug: String,
    /// Distinct sorted concepts across non-hidden memories.
    #[serde(default)]
    pub concepts: Vec<String>,
    /// Total number of entries included.
    pub total: usize,
    /// Compact memory metadata entries.
    #[serde(default)]
    pub entries: Vec<MemoryIndexEntry>,
}

/// Portable Open-Knowledge Markdown file used for export and import (`schema: bridge-memory/v1`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryExportFile {
    /// Relative path/filename (e.g. `"isolate-release-derived-data.md"`).
    pub path: String,
    /// Rendered Open-Knowledge Markdown + YAML frontmatter content.
    pub content: String,
}

/// Admin override for a repository-sourced `.bridge/memories/*.md` file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoMemoryOverride {
    /// Owning project slug (normalized lowercase).
    pub project_slug: String,
    /// Relative repo path (e.g. `".bridge/memories/build-rules.md"`).
    pub repo_path: String,
    /// Optional overridden recall mode (e.g. demote noisy repo memory to `hidden`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recall_mode: Option<MemoryRecallMode>,
    /// Optional overridden priority (`0..=100`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<u8>,
    /// Admin actor who last modified this override.
    pub updated_by: String,
    /// RFC 3339 UTC timestamp of the last update.
    pub updated_at: String,
}

/// Input payload for [`crate::BridgeStore::upsert_repo_memory_override`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpsertRepoMemoryOverride {
    /// Owning project slug.
    pub project_slug: String,
    /// Relative path inside the repository (e.g. `".bridge/memories/build-rules.md"`).
    pub repo_path: String,
    /// Optional overridden recall mode.
    #[serde(default)]
    pub recall_mode: Option<MemoryRecallMode>,
    /// Optional overridden priority (`0..=100`).
    #[serde(default)]
    pub priority: Option<u8>,
    /// Admin actor handle.
    pub updated_by: String,
}

/// Validated, normalized, secret-scrubbed fields ready for persistence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedMemorySpec {
    /// Validated lowercase slug (`[a-z0-9-]`, max 80 chars).
    pub slug: String,
    /// Secret-scrubbed, trimmed title (max 160 chars).
    pub title: String,
    /// Secret-scrubbed, trimmed Markdown body (max 16,000 chars).
    pub body: String,
    /// Validated kind (built-in or `custom:<slug>`).
    pub kind: String,
    /// Normalized, deduplicated, sorted lowercase concepts (max 24, max 48 chars each).
    pub concepts: Vec<String>,
    /// Normalized, secret-scrubbed, deduplicated triggers (max 24).
    pub triggers: Vec<String>,
    /// Normalized scope (`agents` lowercased/sorted, `modes` canonically ordered).
    pub scope: MemoryScope,
    /// Validated priority (`0..=100`).
    pub priority: u8,
    /// Validated, deduplicated graph links.
    pub links: Vec<MemoryLink>,
    /// Secret-scrubbed metadata map.
    pub meta: BTreeMap<String, Value>,
    /// Deterministic SHA-256 hex digest over `(title, kind, concepts, triggers, body)`.
    pub content_hash: String,
}

const fn default_memory_priority() -> u8 {
    DEFAULT_MEMORY_PRIORITY
}

fn default_memory_kind() -> String {
    DEFAULT_MEMORY_KIND.to_string()
}

const fn default_pinned_char_budget() -> usize {
    DEFAULT_PINNED_CHAR_BUDGET
}

const fn default_ambient_char_budget() -> usize {
    DEFAULT_AMBIENT_CHAR_BUDGET
}

const fn default_ambient_top_k() -> usize {
    DEFAULT_AMBIENT_TOP_K
}

const fn default_min_similarity_bps() -> u16 {
    DEFAULT_MIN_SIMILARITY_BPS
}

const fn default_true() -> bool {
    true
}

const fn default_auto_capture_max_per_turn() -> u8 {
    DEFAULT_AUTO_CAPTURE_MAX_PER_TURN
}

/// Converts arbitrary text (typically a title) into a valid lowercase `[a-z0-9-]` memory slug
/// capped at [`MAX_MEMORY_SLUG_CHARS`].
#[must_use]
pub fn slugify_memory_title(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in raw.chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_alphanumeric() {
            out.push(lower);
            prev_dash = false;
        } else if !out.is_empty() && !prev_dash {
            out.push('-');
            prev_dash = true;
        }
        if out.len() >= MAX_MEMORY_SLUG_CHARS {
            break;
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        "memory".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Validates and normalizes a memory slug (`[a-z0-9-]`, max 80 chars, no leading/trailing `-`).
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] if the slug is empty, too long, or contains disallowed characters.
pub fn validate_memory_slug(raw: &str) -> BridgeResult<String> {
    let slug = raw.trim().to_ascii_lowercase();
    if slug.is_empty() {
        return Err(BridgeError::InvalidInput(
            "memory slug must not be empty".to_string(),
        ));
    }
    if slug.len() > MAX_MEMORY_SLUG_CHARS {
        return Err(BridgeError::InvalidInput(format!(
            "memory slug must be at most {MAX_MEMORY_SLUG_CHARS} characters"
        )));
    }
    if !slug
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err(BridgeError::InvalidInput(format!(
            "memory slug '{slug}' may contain only lowercase ASCII letters, digits, and hyphens"
        )));
    }
    if slug.starts_with('-') || slug.ends_with('-') {
        return Err(BridgeError::InvalidInput(format!(
            "memory slug '{slug}' must start and end with a letter or digit"
        )));
    }
    Ok(slug)
}

/// Validates a memory kind (`preference|decision|architecture|workflow|gotcha|glossary|person|checkpoint|playbook` or `custom:<slug>`).
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] if `raw` is not a recognized built-in kind or valid `custom:<slug>`.
pub fn validate_memory_kind(raw: &str) -> BridgeResult<String> {
    let normalized = raw.trim().to_ascii_lowercase();
    if BUILTIN_MEMORY_KINDS.contains(&normalized.as_str()) {
        return Ok(normalized);
    }
    if let Some(suffix) = normalized.strip_prefix("custom:") {
        let valid_suffix = validate_memory_slug(suffix).map_err(|_| {
            BridgeError::InvalidInput(format!(
                "invalid custom memory kind '{normalized}' (expected custom:<lowercase-slug>)"
            ))
        })?;
        if valid_suffix.len() > MAX_CUSTOM_MEMORY_KIND_SLUG_CHARS {
            return Err(BridgeError::InvalidInput(format!(
                "custom memory kind slug must be at most {MAX_CUSTOM_MEMORY_KIND_SLUG_CHARS} characters"
            )));
        }
        return Ok(format!("custom:{valid_suffix}"));
    }
    Err(BridgeError::InvalidInput(format!(
        "invalid memory kind '{normalized}' (expected one of {} or custom:<slug>)",
        BUILTIN_MEMORY_KINDS.join(", ")
    )))
}

/// Normalizes and validates memory concept tags (lowercase, deduplicated, sorted, max 24, max 48 chars each).
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] if a concept contains control characters, exceeds length
/// bounds, or more than [`MAX_MEMORY_CONCEPTS`] unique concepts are supplied.
pub fn normalize_memory_concepts(concepts: &[String]) -> BridgeResult<Vec<String>> {
    let mut set = BTreeSet::new();
    for raw in concepts {
        let scrubbed = redact_secrets(raw);
        let clean = scrubbed.trim().to_ascii_lowercase();
        if clean.is_empty() {
            continue;
        }
        if clean.chars().any(char::is_control) {
            return Err(BridgeError::InvalidInput(
                "memory concept must not contain control characters".to_string(),
            ));
        }
        if clean.chars().count() > MAX_MEMORY_CONCEPT_CHARS {
            return Err(BridgeError::InvalidInput(format!(
                "memory concept '{clean}' must be at most {MAX_MEMORY_CONCEPT_CHARS} characters"
            )));
        }
        set.insert(clean);
    }
    if set.len() > MAX_MEMORY_CONCEPTS {
        return Err(BridgeError::InvalidInput(format!(
            "memory may have at most {MAX_MEMORY_CONCEPTS} concepts"
        )));
    }
    Ok(set.into_iter().collect())
}

/// Normalizes and validates memory trigger phrases (secret-scrubbed, trimmed, case-insensitively deduplicated, max 24).
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] if a trigger contains control characters, exceeds length
/// bounds, or more than [`MAX_MEMORY_TRIGGERS`] triggers are supplied.
pub fn normalize_memory_triggers(triggers: &[String]) -> BridgeResult<Vec<String>> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for raw in triggers {
        let scrubbed = redact_secrets(raw);
        let clean = scrubbed.trim();
        if clean.is_empty() {
            continue;
        }
        if clean.chars().any(char::is_control) {
            return Err(BridgeError::InvalidInput(
                "memory trigger must not contain control characters".to_string(),
            ));
        }
        if clean.chars().count() > MAX_MEMORY_TRIGGER_CHARS {
            return Err(BridgeError::InvalidInput(format!(
                "memory trigger must be at most {MAX_MEMORY_TRIGGER_CHARS} characters"
            )));
        }
        let key = clean.to_ascii_lowercase();
        if seen.insert(key) {
            out.push(clean.to_string());
        }
    }
    if out.len() > MAX_MEMORY_TRIGGERS {
        return Err(BridgeError::InvalidInput(format!(
            "memory may have at most {MAX_MEMORY_TRIGGERS} triggers"
        )));
    }
    Ok(out)
}

/// Normalizes a [`MemoryScope`] (lowercased deduplicated agents, canonically ordered modes).
#[must_use]
pub fn normalize_memory_scope(scope: &MemoryScope) -> MemoryScope {
    let agents: BTreeSet<String> = scope
        .agents
        .iter()
        .map(|a| a.trim().to_ascii_lowercase())
        .filter(|a| !a.is_empty())
        .collect();
    let mode_set: BTreeSet<SkillMode> = scope.modes.iter().copied().collect();
    let modes: Vec<SkillMode> = SkillMode::ALL
        .into_iter()
        .filter(|m| mode_set.contains(m))
        .collect();
    MemoryScope {
        agents: agents.into_iter().collect(),
        modes,
    }
}

/// Validates, secret-scrubs, and deduplicates [`MemoryLink`] entries.
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] if a target is empty, contains control characters,
/// exceeds [`MAX_MEMORY_LINK_TARGET_CHARS`], or more than [`MAX_MEMORY_LINKS`] links are supplied.
pub fn validate_memory_links(links: &[MemoryLink]) -> BridgeResult<Vec<MemoryLink>> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for link in links {
        let scrubbed = redact_secrets(&link.target);
        let target = scrubbed.trim();
        if target.is_empty() {
            return Err(BridgeError::InvalidInput(
                "memory link target must not be empty".to_string(),
            ));
        }
        if target.chars().any(char::is_control) {
            return Err(BridgeError::InvalidInput(
                "memory link target must not contain control characters".to_string(),
            ));
        }
        if target.chars().count() > MAX_MEMORY_LINK_TARGET_CHARS {
            return Err(BridgeError::InvalidInput(format!(
                "memory link target must be at most {MAX_MEMORY_LINK_TARGET_CHARS} characters"
            )));
        }
        let dedup_key = (link.rel, target.to_ascii_lowercase());
        if seen.insert(dedup_key) {
            out.push(MemoryLink {
                rel: link.rel,
                target: target.to_string(),
            });
        }
    }
    if out.len() > MAX_MEMORY_LINKS {
        return Err(BridgeError::InvalidInput(format!(
            "memory may have at most {MAX_MEMORY_LINKS} links"
        )));
    }
    Ok(out)
}

fn scrub_json_value(value: &Value) -> Value {
    match value {
        Value::String(s) => Value::String(redact_secrets(s)),
        Value::Array(items) => Value::Array(items.iter().map(scrub_json_value).collect()),
        Value::Object(map) => {
            let scrubbed = map
                .iter()
                .map(|(k, v)| (redact_secrets(k), scrub_json_value(v)))
                .collect();
            Value::Object(scrubbed)
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => value.clone(),
    }
}

/// Recursively scrubs any secret-like strings inside a memory `meta` map (both keys and values).
#[must_use]
pub fn scrub_memory_meta(meta: &BTreeMap<String, Value>) -> BTreeMap<String, Value> {
    meta.iter()
        .filter_map(|(k, v)| {
            let scrubbed = redact_secrets(k);
            let key = scrubbed.trim();
            if key.is_empty() {
                None
            } else {
                Some((key.to_string(), scrub_json_value(v)))
            }
        })
        .collect()
}

/// Computes a deterministic SHA-256 hex digest over `(title, kind, concepts, triggers, body)`.
///
/// Length-prefixed domain separation guarantees that distinct field boundaries can never collide.
#[must_use]
pub fn compute_memory_content_hash(
    title: &str,
    kind: &str,
    concepts: &[String],
    triggers: &[String],
    body: &str,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"bridge-memory/v1\n");

    let feed_str = |h: &mut Sha256, s: &str| {
        let len = u64::try_from(s.len()).unwrap_or(u64::MAX);
        h.update(len.to_le_bytes());
        h.update(s.as_bytes());
    };

    feed_str(&mut hasher, title);
    feed_str(&mut hasher, kind);

    let concepts_len = u64::try_from(concepts.len()).unwrap_or(u64::MAX);
    hasher.update(concepts_len.to_le_bytes());
    for concept in concepts {
        feed_str(&mut hasher, concept);
    }

    let triggers_len = u64::try_from(triggers.len()).unwrap_or(u64::MAX);
    hasher.update(triggers_len.to_le_bytes());
    for trigger in triggers {
        feed_str(&mut hasher, trigger);
    }

    feed_str(&mut hasher, body);
    hex::encode(hasher.finalize())
}

/// Validates, normalizes, secret-scrubs, and hashes all core memory fields.
///
/// Secrets in `title`, `body`, `concepts`, `triggers`, `links`, and `meta` (keys and values) are
/// unconditionally redacted via [`redact_secrets`] before length validation and hashing so
/// credentials can never be stored or embedded.
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] on any invalid field or constraint violation.
#[allow(clippy::too_many_arguments)]
pub fn validate_memory_spec(
    slug: Option<&str>,
    title: &str,
    body: &str,
    kind: &str,
    concepts: &[String],
    triggers: &[String],
    scope: &MemoryScope,
    priority: u8,
    links: &[MemoryLink],
    meta: &BTreeMap<String, Value>,
) -> BridgeResult<ValidatedMemorySpec> {
    if priority > MAX_MEMORY_PRIORITY {
        return Err(BridgeError::InvalidInput(format!(
            "memory priority must be between 0 and {MAX_MEMORY_PRIORITY}"
        )));
    }

    let scrubbed_title = redact_secrets(title);
    let clean_title = scrubbed_title.trim();
    if clean_title.is_empty() {
        return Err(BridgeError::InvalidInput(
            "memory title must not be empty".to_string(),
        ));
    }
    if clean_title.chars().any(char::is_control) {
        return Err(BridgeError::InvalidInput(
            "memory title must not contain control characters".to_string(),
        ));
    }
    if clean_title.chars().count() > MAX_MEMORY_TITLE_CHARS {
        return Err(BridgeError::InvalidInput(format!(
            "memory title must be at most {MAX_MEMORY_TITLE_CHARS} characters"
        )));
    }

    let normalized_body = body.replace("\r\n", "\n");
    let scrubbed_body = redact_secrets(&normalized_body);
    let clean_body = scrubbed_body.trim();
    if clean_body.is_empty() {
        return Err(BridgeError::InvalidInput(
            "memory body must not be empty".to_string(),
        ));
    }
    if clean_body.chars().count() > MAX_MEMORY_BODY_CHARS {
        return Err(BridgeError::InvalidInput(format!(
            "memory body must be at most {MAX_MEMORY_BODY_CHARS} characters"
        )));
    }

    let clean_slug = match slug.map(str::trim).filter(|s| !s.is_empty()) {
        Some(explicit) => validate_memory_slug(explicit)?,
        None => slugify_memory_title(clean_title),
    };

    let clean_kind = validate_memory_kind(kind)?;
    let clean_concepts = normalize_memory_concepts(concepts)?;
    let clean_triggers = normalize_memory_triggers(triggers)?;
    let clean_scope = normalize_memory_scope(scope);
    let clean_links = validate_memory_links(links)?;
    let clean_meta = scrub_memory_meta(meta);

    let content_hash = compute_memory_content_hash(
        clean_title,
        &clean_kind,
        &clean_concepts,
        &clean_triggers,
        clean_body,
    );

    Ok(ValidatedMemorySpec {
        slug: clean_slug,
        title: clean_title.to_string(),
        body: clean_body.to_string(),
        kind: clean_kind,
        concepts: clean_concepts,
        triggers: clean_triggers,
        scope: clean_scope,
        priority,
        links: clean_links,
        meta: clean_meta,
        content_hash,
    })
}

/// Applies and validates [`UpdateProjectMemorySettings`] onto `current`.
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] if any budget, `top_k`, similarity threshold, or provider
/// / model name falls outside allowed bounds.
pub fn apply_memory_settings_patch(
    mut current: ProjectMemorySettings,
    patch: &UpdateProjectMemorySettings,
) -> BridgeResult<ProjectMemorySettings> {
    if let Some(budget) = patch.pinned_char_budget {
        if !(MIN_PINNED_CHAR_BUDGET..=MAX_PINNED_CHAR_BUDGET).contains(&budget) {
            return Err(BridgeError::InvalidInput(format!(
                "pinned_char_budget must be between {MIN_PINNED_CHAR_BUDGET} and {MAX_PINNED_CHAR_BUDGET}"
            )));
        }
        current.pinned_char_budget = budget;
    }
    if let Some(budget) = patch.ambient_char_budget {
        if !(MIN_AMBIENT_CHAR_BUDGET..=MAX_AMBIENT_CHAR_BUDGET).contains(&budget) {
            return Err(BridgeError::InvalidInput(format!(
                "ambient_char_budget must be between {MIN_AMBIENT_CHAR_BUDGET} and {MAX_AMBIENT_CHAR_BUDGET}"
            )));
        }
        current.ambient_char_budget = budget;
    }
    if let Some(top_k) = patch.ambient_top_k {
        if !(MIN_AMBIENT_TOP_K..=MAX_AMBIENT_TOP_K).contains(&top_k) {
            return Err(BridgeError::InvalidInput(format!(
                "ambient_top_k must be between {MIN_AMBIENT_TOP_K} and {MAX_AMBIENT_TOP_K}"
            )));
        }
        current.ambient_top_k = top_k;
    }
    if let Some(bps) = patch.min_similarity_bps {
        if !(MIN_SIMILARITY_BPS..=MAX_SIMILARITY_BPS).contains(&bps) {
            return Err(BridgeError::InvalidInput(format!(
                "min_similarity_bps must be between {MIN_SIMILARITY_BPS} and {MAX_SIMILARITY_BPS}"
            )));
        }
        current.min_similarity_bps = bps;
    }
    if let Some(require_pin) = patch.require_pin_approval {
        current.require_pin_approval = require_pin;
    }
    if let Some(policy) = patch.auto_capture_policy {
        current.auto_capture_policy = policy;
    }
    if let Some(max_per_turn) = patch.auto_capture_max_per_turn {
        if !(MIN_AUTO_CAPTURE_MAX_PER_TURN..=MAX_AUTO_CAPTURE_MAX_PER_TURN).contains(&max_per_turn)
        {
            return Err(BridgeError::InvalidInput(format!(
                "auto_capture_max_per_turn must be between {MIN_AUTO_CAPTURE_MAX_PER_TURN} and {MAX_AUTO_CAPTURE_MAX_PER_TURN}"
            )));
        }
        current.auto_capture_max_per_turn = max_per_turn;
    }
    if let Some(mirror) = patch.mirror_to_disk {
        current.mirror_to_disk = mirror;
    }
    if let Some(ref provider_opt) = patch.embedding_provider {
        current.embedding_provider = match provider_opt
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            None => None,
            Some(p) => {
                if p.chars().any(char::is_control)
                    || p.chars().count() > MAX_EMBEDDING_PROVIDER_CHARS
                {
                    return Err(BridgeError::InvalidInput(format!(
                        "embedding_provider must be at most {MAX_EMBEDDING_PROVIDER_CHARS} non-control characters"
                    )));
                }
                Some(p.to_ascii_lowercase())
            }
        };
    }
    if let Some(ref model_opt) = patch.embedding_model {
        current.embedding_model = match model_opt
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            None => None,
            Some(m) => {
                if m.chars().any(char::is_control) || m.chars().count() > MAX_EMBEDDING_MODEL_CHARS
                {
                    return Err(BridgeError::InvalidInput(format!(
                        "embedding_model must be at most {MAX_EMBEDDING_MODEL_CHARS} non-control characters"
                    )));
                }
                Some(m.to_string())
            }
        };
    }
    Ok(current)
}

/// Counts memories by recall mode and `needs_review` confidence.
#[must_use]
pub fn count_memory_modes(memories: &[ProjectMemory]) -> MemoryRecallCounts {
    let mut counts = MemoryRecallCounts::default();
    for memory in memories {
        match memory.recall {
            MemoryRecallMode::Pinned => counts.pinned += 1,
            MemoryRecallMode::Ambient => counts.ambient += 1,
            MemoryRecallMode::Indexed => counts.indexed += 1,
            MemoryRecallMode::Hidden => counts.hidden += 1,
        }
        if memory.confidence == MemoryConfidence::NeedsReview {
            counts.needs_review += 1;
        }
    }
    counts
}

/// Counts occurrences of each concept across non-hidden memories in deterministic order.
#[must_use]
pub fn count_memory_concepts(memories: &[ProjectMemory]) -> BTreeMap<String, usize> {
    let mut counts = BTreeMap::new();
    for memory in memories {
        if memory.recall == MemoryRecallMode::Hidden {
            continue;
        }
        for concept in &memory.concepts {
            *counts.entry(concept.clone()).or_insert(0) += 1;
        }
    }
    counts
}

/// Encodes an `f32` slice into a little-endian byte buffer using pure safe Rust.
#[must_use]
pub fn encode_vector_f32(vector: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(vector.len().saturating_mul(4));
    for &value in vector {
        out.extend_from_slice(&value.to_le_bytes());
    }
    out
}

/// Decodes a little-endian `f32` byte buffer using pure safe Rust.
///
/// # Errors
/// Returns [`BridgeError::Storage`] if the byte length is not a multiple of 4 or any decoded float
/// is non-finite (`NaN` or infinite).
pub fn decode_vector_f32(bytes: &[u8]) -> BridgeResult<Vec<f32>> {
    let (chunks, remainder) = bytes.as_chunks::<4>();
    if !remainder.is_empty() {
        return Err(BridgeError::Storage(format!(
            "corrupt f32 vector blob length {} (not divisible by 4)",
            bytes.len()
        )));
    }
    let mut out = Vec::with_capacity(chunks.len());
    for &chunk in chunks {
        let value = f32::from_le_bytes(chunk);
        if !value.is_finite() {
            return Err(BridgeError::Storage(
                "corrupt f32 vector blob contains non-finite value".to_string(),
            ));
        }
        out.push(value);
    }
    Ok(out)
}

/// Returns an L2 unit-normalized copy of `vector` using `f64` accumulation for precision.
///
/// Zero vectors or vectors containing non-finite components return a zero vector of identical length.
#[must_use]
pub fn l2_normalize(vector: &[f32]) -> Vec<f32> {
    if vector.is_empty() {
        return Vec::new();
    }
    let mut norm_sq = 0.0_f64;
    for &v in vector {
        if !v.is_finite() {
            return vec![0.0_f32; vector.len()];
        }
        let d = f64::from(v);
        norm_sq += d * d;
    }
    let norm = norm_sq.sqrt();
    if norm == 0.0 || !norm.is_finite() {
        return vec![0.0_f32; vector.len()];
    }
    vector
        .iter()
        .map(|&v| {
            #[allow(clippy::cast_possible_truncation)]
            let scaled = (f64::from(v) / norm) as f32;
            scaled
        })
        .collect()
}

/// Computes the cosine similarity in `[-1.0, 1.0]` between two equal-length `f32` vectors.
///
/// Returns `0.0` for empty, mismatched-length, zero-norm, or non-finite inputs.
#[must_use]
pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f64 {
    if a.is_empty() || a.len() != b.len() {
        return 0.0;
    }
    let mut dot = 0.0_f64;
    let mut lhs_norm_sq = 0.0_f64;
    let mut rhs_norm_sq = 0.0_f64;
    for (&x, &y) in a.iter().zip(b.iter()) {
        if !x.is_finite() || !y.is_finite() {
            return 0.0;
        }
        let lhs = f64::from(x);
        let rhs = f64::from(y);
        dot += lhs * rhs;
        lhs_norm_sq += lhs * lhs;
        rhs_norm_sq += rhs * rhs;
    }
    let denom = lhs_norm_sq.sqrt() * rhs_norm_sq.sqrt();
    if denom == 0.0 || !denom.is_finite() {
        return 0.0;
    }
    (dot / denom).clamp(-1.0, 1.0)
}
