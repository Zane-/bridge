//! Strict JSON Schema definitions for the 8 Project Memory & Playbook Promotion MCP tools.

use bridge_core::{
    BUILTIN_MEMORY_KINDS, DEFAULT_MEMORY_KIND, MAX_MEMORY_BODY_CHARS, MAX_MEMORY_CONCEPTS,
    MAX_MEMORY_LINKS, MAX_MEMORY_PRIORITY, MAX_MEMORY_SLUG_CHARS, MAX_MEMORY_TITLE_CHARS,
    MAX_MEMORY_TRIGGERS, MAX_SKILL_EVAL_CASES, MAX_SKILL_EVAL_QUERY_CHARS, MAX_SKILL_NAME_CHARS,
};
use serde_json::{Value, json};

use crate::protocol::ToolDefinition;
use crate::tools::memory::MAX_SEARCH_LIMIT;
use crate::tools::memory_checkpoint::DEFAULT_CHECKPOINT_PRIORITY;

fn recall_mode_schema() -> Value {
    json!({
        "type": "string",
        "enum": ["pinned", "ambient", "indexed", "hidden"]
    })
}

fn skill_mode_schema() -> Value {
    json!({
        "type": "string",
        "enum": ["build", "review", "plan", "health_check"]
    })
}

fn memory_link_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "rel": {
                "type": "string",
                "enum": ["relates_to", "supersedes", "contradicts", "evidence"]
            },
            "target": {
                "type": "string",
                "description": "Target memory ID/slug or external evidence ref (e.g. pr:123)."
            }
        },
        "required": ["rel", "target"],
        "additionalProperties": false
    })
}

fn remember_tool_definition() -> ToolDefinition {
    ToolDefinition {
        name: "bridge_memory_remember".to_string(),
        description: "Store or smart-merge a durable project memory (strictly isolated to one project; secrets are scrubbed automatically). Runs semantic/lexical duplicate detection first unless merge=true or supersedes_id is provided. Built-in kinds: preference, decision, architecture, workflow, gotcha, glossary, person, checkpoint, playbook, or custom:<slug>. When require_pin_approval is enabled on the project, autonomous/non-admin requests for recall_mode='pinned' are staged as hidden + needs_review for admin approval. Direct pinned writes that would exceed the project's ~10K-token pinned budget are staged with a Needs You decision card.".to_string(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "project": { "type": "string", "description": "Owning project slug (optional if inferable from the current dispatched run or call session; alias: project_slug)." },
                "title": { "type": "string", "maxLength": MAX_MEMORY_TITLE_CHARS, "description": "Concise single-line memory title." },
                "body": { "type": "string", "maxLength": MAX_MEMORY_BODY_CHARS, "description": "Markdown memory body." },
                "recall_mode": {
                    "type": "string",
                    "enum": ["pinned", "ambient", "indexed", "hidden"],
                    "description": "Recall tier (default 'ambient'). Use 'pinned' for universal always-on rules, 'ambient' for topical guidance, 'indexed' for on-demand reference specs."
                },
                "kind": {
                    "type": "string",
                    "description": format!("Built-in kind ({}) or 'custom:<slug>' (default '{DEFAULT_MEMORY_KIND}').", BUILTIN_MEMORY_KINDS.join(", "))
                },
                "concepts": {
                    "type": "array",
                    "items": { "type": "string" },
                    "maxItems": MAX_MEMORY_CONCEPTS,
                    "description": "Lowercase concept tags used for indexing and recall."
                },
                "triggers": {
                    "type": "array",
                    "items": { "type": "string" },
                    "maxItems": MAX_MEMORY_TRIGGERS,
                    "description": "Optional file globs or exact keywords that boost ambient recall."
                },
                "scope_agents": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Optional agent handle allow-list (empty = shared across all agents on the project)."
                },
                "scope_modes": {
                    "type": "array",
                    "items": skill_mode_schema(),
                    "description": "Optional turn mode filter (empty = all modes)."
                },
                "priority": {
                    "type": "integer",
                    "minimum": 0,
                    "maximum": MAX_MEMORY_PRIORITY,
                    "description": "Packing priority 0..=100 (default 50; higher injects earlier)."
                },
                "slug": {
                    "type": "string",
                    "maxLength": MAX_MEMORY_SLUG_CHARS,
                    "description": "Optional lowercase [a-z0-9-] slug (auto-slugified from title if omitted)."
                },
                "links": {
                    "type": "array",
                    "items": memory_link_schema(),
                    "maxItems": MAX_MEMORY_LINKS,
                    "description": "Optional open-knowledge graph links (relates_to, supersedes, contradicts, evidence)."
                },
                "supersedes_id": {
                    "type": "string",
                    "description": "Optional same-project memory ID or slug replaced by this memory (auto-demotes target to hidden)."
                },
                "merge": {
                    "type": "boolean",
                    "description": "When true, merges into target_id (or the top near-duplicate match) instead of returning duplicate_detected."
                },
                "target_id": {
                    "type": "string",
                    "description": "Optional explicit same-project memory ID or slug to merge into when merge=true."
                },
                "meta": {
                    "type": "object",
                    "description": "Optional extensible JSON metadata map preserved round-trip."
                }
            },
            "required": ["title", "body"],
            "additionalProperties": false
        }),
    }
}

fn update_tool_definition() -> ToolDefinition {
    ToolDefinition {
        name: "bridge_memory_update".to_string(),
        description: "Update an existing same-project memory's title, body, recall_mode, kind, concepts, triggers, scope, priority, links, or meta. Rejects editing repository-managed memory content (admins may override recall_mode/priority only), enforces require_pin_approval when promoting to pinned, and enforces the project's ~10K-token pinned budget with a Needs You decision card on overflow.".to_string(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "project": { "type": "string", "description": "Project slug (optional if inferable from session context; alias: project_slug)." },
                "id": { "type": "string", "description": "Target memory ID." },
                "title": { "type": "string", "maxLength": MAX_MEMORY_TITLE_CHARS },
                "body": { "type": "string", "maxLength": MAX_MEMORY_BODY_CHARS },
                "recall_mode": recall_mode_schema(),
                "kind": { "type": "string" },
                "concepts": { "type": "array", "items": { "type": "string" }, "maxItems": MAX_MEMORY_CONCEPTS },
                "triggers": { "type": "array", "items": { "type": "string" }, "maxItems": MAX_MEMORY_TRIGGERS },
                "scope_agents": { "type": "array", "items": { "type": "string" } },
                "scope_modes": { "type": "array", "items": skill_mode_schema() },
                "priority": { "type": "integer", "minimum": 0, "maximum": MAX_MEMORY_PRIORITY },
                "slug": { "type": "string", "maxLength": MAX_MEMORY_SLUG_CHARS },
                "links": { "type": "array", "items": memory_link_schema(), "maxItems": MAX_MEMORY_LINKS },
                "meta": { "type": "object" }
            },
            "required": ["id"],
            "additionalProperties": false
        }),
    }
}

fn read_tool_definitions() -> Vec<ToolDefinition> {
    let mk = |name: &str, description: &str, input_schema: Value| ToolDefinition {
        name: name.to_string(),
        description: description.to_string(),
        input_schema,
    };
    vec![
        mk(
            "bridge_memory_search",
            "Search project memories using hybrid vector + lexical FTS5 recall (or FTS5 fallback), strictly isolated to one project and respecting agent scope. Excludes hidden memories unless include_hidden=true is passed by a hub admin.",
            json!({
                "type": "object",
                "properties": {
                    "project": { "type": "string", "description": "Project slug (optional if inferable from session context; alias: project_slug)." },
                    "query": { "type": "string", "description": "Natural-language or keyword search query." },
                    "concepts": { "type": "array", "items": { "type": "string" }, "description": "Optional concept tag filters." },
                    "kinds": { "type": "array", "items": { "type": "string" }, "description": "Optional memory kind filters." },
                    "recall_modes": {
                        "type": "array",
                        "items": recall_mode_schema(),
                        "description": "Recall modes to search (default: [pinned, ambient, indexed])."
                    },
                    "include_hidden": { "type": "boolean", "description": "Include hidden memories (hub admin only; default false)." },
                    "compact": { "type": "boolean", "description": "When true, omit memory bodies and return concise hit metadata." },
                    "mode": skill_mode_schema(),
                    "limit": { "type": "integer", "minimum": 1, "maximum": MAX_SEARCH_LIMIT, "description": "Maximum hits to return (default 8, max 25)." }
                },
                "required": [],
                "additionalProperties": false
            }),
        ),
        mk(
            "bridge_memory_get",
            "Fetch a single project memory by ID or slug (including effective default-branch repo memories), returned as structured JSON or portable Open-Knowledge Markdown+YAML (format='markdown').",
            json!({
                "type": "object",
                "properties": {
                    "project": { "type": "string", "description": "Project slug (optional if inferable from session context; alias: project_slug)." },
                    "id": { "type": "string", "description": "Memory ID (provide id or slug)." },
                    "slug": { "type": "string", "description": "Project-unique memory slug (provide id or slug)." },
                    "format": { "type": "string", "enum": ["json", "markdown"], "description": "Output format: 'json' (default) or 'markdown'." }
                },
                "required": [],
                "additionalProperties": false
            }),
        ),
        mk(
            "bridge_memory_index",
            "Return a compact directory of concept counts and memory headers (id, slug, title, kind, recall_mode, concepts, priority, source, scope) for a project without loading full bodies.",
            json!({
                "type": "object",
                "properties": {
                    "project": { "type": "string", "description": "Project slug (optional if inferable from session context; alias: project_slug)." },
                    "kind": { "type": "string", "description": "Optional memory kind filter." },
                    "recall_mode": recall_mode_schema(),
                    "include_hidden": { "type": "boolean", "description": "Include hidden memories (hub admin only; default false)." }
                },
                "required": [],
                "additionalProperties": false
            }),
        ),
    ]
}

fn forget_tool_definition() -> ToolDefinition {
    ToolDefinition {
        name: "bridge_memory_forget".to_string(),
        description: "Soft-hide a same-project memory (setting recall_mode='hidden' by default) or permanently delete it (hard_delete=true, hub admin only). Never hard-deletes repository-managed memories.".to_string(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "project": { "type": "string", "description": "Project slug (optional if inferable from session context; alias: project_slug)." },
                "id": { "type": "string", "description": "Target memory ID." },
                "hard_delete": { "type": "boolean", "description": "When true, permanently removes the memory row (hub admin only; default false soft-hides to hidden)." }
            },
            "required": ["id"],
            "additionalProperties": false
        }),
    }
}

fn checkpoint_tool_definition() -> ToolDefinition {
    ToolDefinition {
        name: "bridge_memory_checkpoint".to_string(),
        description: "Upsert a compacted living workstream checkpoint (kind='checkpoint', default) or debugging/operational runbook (kind='playbook') in a project. In mode='compact' (default) updates the deterministic living snapshot in place; in mode='supersede' creates a fresh suffixed revision linked via supersedes so the prior snapshot auto-demotes to hidden. Auto-extracts triggers from workstream, touched_files, and milestone/item/thread provenance; secrets are scrubbed automatically.".to_string(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "project": { "type": "string", "description": "Owning project slug (optional if inferable from the current dispatched run or call session; alias: project_slug)." },
                "workstream": { "type": "string", "description": "Deterministic workstream or topic key (e.g. 'milestone-v0.12', 'arch-context-hooks', 'item-abc123')." },
                "title": { "type": "string", "maxLength": MAX_MEMORY_TITLE_CHARS, "description": "Concise single-line checkpoint or playbook title." },
                "kind": {
                    "type": "string",
                    "enum": ["checkpoint", "playbook"],
                    "description": "Structured memory kind: 'checkpoint' (default) or 'playbook'."
                },
                "mode": {
                    "type": "string",
                    "enum": ["compact", "supersede"],
                    "description": "'compact' (default) upserts the living snapshot in place; 'supersede' creates a fresh revision superseding the prior living snapshot."
                },
                "goal": { "type": "string", "description": "Checkpoint field: high-level workstream objective." },
                "current_state": { "type": "string", "description": "Checkpoint field: verified progress and current state." },
                "key_decisions": { "type": "array", "items": { "type": "string" }, "description": "Checkpoint field: key architectural or implementation decisions made." },
                "touched_files": { "type": "array", "items": { "type": "string" }, "description": "Touched file paths/symbols (included in checkpoint body and auto-extracted into recall triggers)." },
                "open_risks": { "type": "array", "items": { "type": "string" }, "description": "Checkpoint field: known risks, edge cases, or blockers." },
                "next_steps": { "type": "array", "items": { "type": "string" }, "description": "Checkpoint field: concrete next steps for the next session or teammate." },
                "symptom": { "type": "string", "description": "Playbook field: observable failure symptom and error signatures." },
                "root_cause": { "type": "string", "description": "Playbook field: verified root cause explanation." },
                "diagnostic_steps": { "type": "array", "items": { "type": "string" }, "description": "Playbook field: ordered steps to reproduce or diagnose the issue." },
                "fix_pattern": { "type": "string", "description": "Playbook field: proven remediation or fix pattern." },
                "regression_tests": { "type": "array", "items": { "type": "string" }, "description": "Playbook field: regression tests or verification commands covering the fix." },
                "body": { "type": "string", "maxLength": MAX_MEMORY_BODY_CHARS, "description": "Optional raw Markdown body fallback/override when structured fields are omitted or supplemented." },
                "milestone_id": { "type": "string", "description": "Optional linked milestone ID stored in provenance metadata and recall triggers." },
                "item_id": { "type": "string", "description": "Optional linked work item ID stored in provenance metadata and recall triggers." },
                "thread_id": { "type": "string", "description": "Optional linked forum thread ID stored in provenance metadata and recall triggers." },
                "concepts": {
                    "type": "array",
                    "items": { "type": "string" },
                    "maxItems": MAX_MEMORY_CONCEPTS,
                    "description": "Optional lowercase concept tags for indexing and recall."
                },
                "extra_triggers": {
                    "type": "array",
                    "items": { "type": "string" },
                    "maxItems": MAX_MEMORY_TRIGGERS,
                    "description": "Optional extra keyword, symbol, or error-signature recall triggers."
                },
                "scope_agents": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Optional agent handle allow-list (empty = shared across all agents on the project)."
                },
                "scope_modes": {
                    "type": "array",
                    "items": skill_mode_schema(),
                    "description": "Optional turn mode filter (empty = all modes)."
                },
                "priority": {
                    "type": "integer",
                    "minimum": 0,
                    "maximum": MAX_MEMORY_PRIORITY,
                    "description": format!("Packing priority 0..={MAX_MEMORY_PRIORITY} (default {DEFAULT_CHECKPOINT_PRIORITY}).")
                },
                "recall_mode": {
                    "type": "string",
                    "enum": ["ambient", "indexed"],
                    "description": "Recall tier: 'ambient' (default) or 'indexed'. Direct 'pinned' is disallowed here; promote via bridge_memory_update."
                }
            },
            "required": ["workstream", "title"],
            "additionalProperties": false
        }),
    }
}

fn promote_skill_from_playbook_tool_definition() -> ToolDefinition {
    ToolDefinition {
        name: "bridge_skill_promote_from_playbook".to_string(),
        description: "Promote a same-project memory (typically a 'playbook' runbook) into a round-trip-safe `bridge-skill/v2` SKILL.md scaffold with extracted path/error/keyword/semantic triggers and deterministic starter should_fire + must_not_fire eval cases. When create_admin_skill=true (hub owner/admin only), also creates an enabled triggered project admin skill immediately. Annotates mutable hub memories with meta.promoted_skill_path (and meta.promoted_skill_id when created) plus a deduplicated rel='evidence' link.".to_string(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "project": { "type": "string", "description": "Owning project slug (optional if inferable from the current dispatched run or call session; alias: project_slug)." },
                "memory_id": { "type": "string", "description": "Source project memory ID (provide memory_id or slug)." },
                "slug": { "type": "string", "description": "Source project memory slug (provide memory_id or slug)." },
                "skill_name": { "type": "string", "maxLength": MAX_SKILL_NAME_CHARS, "description": "Optional skill name override (derived from memory slug/title when omitted)." },
                "modes": {
                    "type": "array",
                    "items": skill_mode_schema(),
                    "minItems": 1,
                    "description": "Optional SkillMode overrides (build, review, plan, health_check); defaults to the memory's scope_modes or ['build']."
                },
                "extra_must_not_fire": {
                    "type": "array",
                    "items": { "type": "string", "maxLength": MAX_SKILL_EVAL_QUERY_CHARS },
                    "maxItems": MAX_SKILL_EVAL_CASES,
                    "description": "Optional extra negative eval queries that must not trigger the promoted skill."
                },
                "create_admin_skill": {
                    "type": "boolean",
                    "description": "When true, immediately creates an enabled triggered project admin skill in Bridge (hub owner/admin only; default false returns a SKILL.md scaffold only)."
                }
            },
            "required": [],
            "additionalProperties": false
        }),
    }
}

/// Returns the JSON Schema tool definitions for all 8 Project Memory & Playbook Promotion MCP tools.
#[must_use]
pub(crate) fn memory_tool_definitions() -> Vec<ToolDefinition> {
    let mut defs = Vec::with_capacity(8);
    defs.push(remember_tool_definition());
    defs.extend(read_tool_definitions());
    defs.push(update_tool_definition());
    defs.push(forget_tool_definition());
    defs.push(checkpoint_tool_definition());
    defs.push(promote_skill_from_playbook_tool_definition());
    defs
}
