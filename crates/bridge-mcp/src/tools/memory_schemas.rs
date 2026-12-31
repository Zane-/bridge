//! Strict JSON Schema definitions for the 6 Project Memory MCP tools.

use bridge_core::{
    BUILTIN_MEMORY_KINDS, DEFAULT_MEMORY_KIND, MAX_MEMORY_BODY_CHARS, MAX_MEMORY_CONCEPTS,
    MAX_MEMORY_LINKS, MAX_MEMORY_PRIORITY, MAX_MEMORY_SLUG_CHARS, MAX_MEMORY_TITLE_CHARS,
    MAX_MEMORY_TRIGGERS,
};
use serde_json::{Value, json};

use crate::protocol::ToolDefinition;
use crate::tools::memory::MAX_SEARCH_LIMIT;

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
        description: "Store or smart-merge a durable project memory (strictly isolated to one project; secrets are scrubbed automatically). Runs semantic/lexical duplicate detection first unless merge=true or supersedes_id is provided. Built-in kinds: preference, decision, architecture, workflow, gotcha, glossary, person, or custom:<slug>. When require_pin_approval is enabled on the project, autonomous/non-admin requests for recall_mode='pinned' are staged as hidden + needs_review for admin approval.".to_string(),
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
        description: "Update an existing same-project memory's title, body, recall_mode, kind, concepts, triggers, scope, priority, links, or meta. Rejects editing repository-managed memory content (admins may override recall_mode/priority only) and enforces require_pin_approval when promoting to pinned.".to_string(),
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

/// Returns the JSON Schema tool definitions for all 6 Project Memory MCP tools.
#[must_use]
pub(crate) fn memory_tool_definitions() -> Vec<ToolDefinition> {
    let mut defs = Vec::with_capacity(6);
    defs.push(remember_tool_definition());
    defs.extend(read_tool_definitions());
    defs.push(update_tool_definition());
    defs.push(forget_tool_definition());
    defs
}
