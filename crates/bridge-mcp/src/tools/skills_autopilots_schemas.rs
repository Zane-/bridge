//! Strict JSON Schema definitions for the 8 skill and autopilot MCP tools.

use bridge_core::{
    DEFAULT_AUTOPILOT_COOLDOWN_SECS, DEFAULT_SKILL_PRIORITY, MAX_AUTOPILOT_COOLDOWN_SECS,
    MAX_AUTOPILOT_DESCRIPTION_CHARS, MAX_AUTOPILOT_NAME_CHARS, MAX_AUTOPILOT_PROMPT_CHARS,
    MAX_SCHEDULE_INTERVAL_MINS, MAX_SKILL_BODY_CHARS, MAX_SKILL_DESCRIPTION_CHARS,
    MAX_SKILL_EVAL_CASES, MAX_SKILL_EVAL_QUERY_CHARS, MAX_SKILL_MIN_SIMILARITY_BPS,
    MAX_SKILL_NAME_CHARS, MAX_SKILL_PRIORITY, MAX_SKILL_SEMANTIC_PHRASES, MAX_SKILL_TRIGGER_CHARS,
    MAX_SKILL_TRIGGER_PATTERNS, MIN_AUTOPILOT_COOLDOWN_SECS, MIN_SCHEDULE_INTERVAL_MINS,
    MIN_SKILL_MIN_SIMILARITY_BPS,
};
use serde_json::{Map, Value, json};

use crate::protocol::ToolDefinition;

const PROJECT_DESCRIPTION: &str = "Project slug (alias: project_slug). Optional when inferable from the current dispatched run or call session.";

fn tool(name: &str, description: &str, input_schema: Value) -> ToolDefinition {
    ToolDefinition {
        name: name.to_string(),
        description: description.to_string(),
        input_schema,
    }
}

fn object(properties: Value, required: &[&str]) -> Value {
    let mut schema = Map::new();
    schema.insert("type".into(), json!("object"));
    schema.insert("properties".into(), properties);
    schema.insert("required".into(), json!(required));
    schema.insert("additionalProperties".into(), Value::Bool(false));
    Value::Object(schema)
}

fn skill_mode_schema() -> Value {
    json!({ "type": "string", "enum": ["build", "review", "plan", "health_check"] })
}

fn string_list(max_items: usize, max_chars: usize, description: &str) -> Value {
    json!({
        "type": "array",
        "items": { "type": "string", "maxLength": max_chars },
        "maxItems": max_items,
        "description": description
    })
}

fn activation_schema() -> Value {
    json!({
        "type": "object",
        "description": "bridge-skill/v2 activation. Omitted fields keep their current value (update) or default (create: always, 0.62, priority 50).",
        "properties": {
            "mode": { "type": "string", "enum": ["always", "triggered", "manual"], "description": "always = every matching-mode turn (v1); triggered = only when a trigger or the skill-only cosine gate fires; manual = never automatic." },
            "min_similarity": { "type": "number", "minimum": f64::from(MIN_SKILL_MIN_SIMILARITY_BPS) / 10_000.0, "maximum": f64::from(MAX_SKILL_MIN_SIMILARITY_BPS) / 10_000.0, "description": "Skill-only cosine threshold as a decimal (e.g. 0.62). Use this or min_similarity_bps." },
            "min_similarity_bps": { "type": "integer", "minimum": MIN_SKILL_MIN_SIMILARITY_BPS, "maximum": MAX_SKILL_MIN_SIMILARITY_BPS, "description": "Skill-only cosine threshold in basis points (6200 = 0.62)." },
            "priority": { "type": "integer", "minimum": 0, "maximum": MAX_SKILL_PRIORITY, "description": format!("Rank against the per-turn triggered-skill cap (default {DEFAULT_SKILL_PRIORITY}).") },
            "max_inject_chars": { "type": "integer", "minimum": 1, "maximum": MAX_SKILL_BODY_CHARS, "description": "Optional cap on injected body characters." }
        },
        "additionalProperties": false
    })
}

fn triggers_schema() -> Value {
    json!({
        "type": "object",
        "description": "bridge-skill/v2 triggers (replaces the whole trigger set on update).",
        "properties": {
            "paths": string_list(MAX_SKILL_TRIGGER_PATTERNS, MAX_SKILL_TRIGGER_CHARS, "Glob patterns over touched paths (e.g. 'ios/**')."),
            "keywords": string_list(MAX_SKILL_TRIGGER_PATTERNS, MAX_SKILL_TRIGGER_CHARS, "Case-insensitive keywords matched against the turn text."),
            "error_patterns": string_list(MAX_SKILL_TRIGGER_PATTERNS, MAX_SKILL_TRIGGER_CHARS, "Regular expressions matched against error output."),
            "semantic_phrases": string_list(MAX_SKILL_SEMANTIC_PHRASES, MAX_SKILL_TRIGGER_CHARS, "Short intent phrases for the skill-only cosine match.")
        },
        "additionalProperties": false
    })
}

fn evals_schema() -> Value {
    let case = json!({
        "type": "object",
        "properties": {
            "query": { "type": "string", "maxLength": MAX_SKILL_EVAL_QUERY_CHARS },
            "touched_paths": { "type": "array", "items": { "type": "string" } },
            "mode": skill_mode_schema()
        },
        "required": ["query"],
        "additionalProperties": false
    });
    json!({
        "type": "object",
        "description": format!("Activation eval matrix (at most {MAX_SKILL_EVAL_CASES} cases in total; replaces the whole matrix on update)."),
        "properties": {
            "should_fire": { "type": "array", "items": case.clone() },
            "must_not_fire": { "type": "array", "items": case }
        },
        "additionalProperties": false
    })
}

/// Structured skill fields shared by create and update.
fn skill_field_properties() -> Map<String, Value> {
    let mut props = Map::new();
    props.insert("name".into(), json!({ "type": "string", "maxLength": MAX_SKILL_NAME_CHARS, "description": "Skill name, unique (case-insensitive) within its scope." }));
    props.insert("description".into(), json!({ "type": "string", "maxLength": MAX_SKILL_DESCRIPTION_CHARS, "description": "One line: when and why this skill applies." }));
    props.insert("modes".into(), json!({ "type": "array", "items": skill_mode_schema(), "description": "Turn modes the skill applies to; empty = all modes." }));
    props.insert("body".into(), json!({ "type": "string", "maxLength": MAX_SKILL_BODY_CHARS, "description": "Markdown playbook injected into matching turns." }));
    props.insert("enabled".into(), json!({ "type": "boolean", "description": "Whether the skill is active (create default true). Also overrides `enabled` parsed from `markdown`." }));
    props.insert("activation".into(), activation_schema());
    props.insert("triggers".into(), triggers_schema());
    props.insert("evals".into(), evals_schema());
    props.insert("markdown".into(), json!({ "type": "string", "description": "A complete SKILL.md (YAML frontmatter + body, bridge-skill/v1 or v2) used instead of the structured fields." }));
    props
}

fn skill_tool_definitions() -> Vec<ToolDefinition> {
    let mut create_props = skill_field_properties();
    create_props.insert("scope".into(), json!({ "type": "string", "enum": ["project", "hub_global", "global"], "description": "Where the skill lives: 'project' (default) or 'hub_global' (shared by every project)." }));
    create_props.insert(
        "project".into(),
        json!({ "type": "string", "description": format!("{PROJECT_DESCRIPTION} Must be omitted for scope 'hub_global'.") }),
    );
    create_props.insert(
        "project_slug".into(),
        json!({ "type": "string", "description": "Alias of project." }),
    );

    let mut update_props = skill_field_properties();
    update_props.insert("id".into(), json!({ "type": "string", "description": "Stored skill ID (from bridge_skill_list). Repo (`repo:`) and external registry (`ext:`) skills are read-only." }));

    vec![
        tool(
            "bridge_skill_list",
            "List admin-managed skills for a project (DB skills; default-branch repo skills are read-only and not included) and/or the Hub-global default skills. Returns { project_slug, skills, global_skills, count }.",
            object(
                json!({
                    "project": { "type": "string", "description": PROJECT_DESCRIPTION },
                    "project_slug": { "type": "string", "description": "Alias of project." },
                    "scope": { "type": "string", "enum": ["project", "global", "all"], "description": "Which skills to list: 'all' (default when a project is known), 'project', or 'global' (default otherwise)." }
                }),
                &[],
            ),
        ),
        tool(
            "bridge_skill_create",
            "Create an admin-managed project skill or Hub-global skill from structured fields (name + body required) or a raw SKILL.md `markdown`. Hub owner only: interactive owner sessions, or a live worktree_edit run the hub owner started directly from web/mcp for the same project. Returns { skill, markdown }.",
            object(Value::Object(create_props), &[]),
        ),
        tool(
            "bridge_skill_update",
            "Patch an admin-managed project or Hub-global skill by ID (only the fields you pass change; `markdown` replaces the whole skill). Same hub-owner authority as bridge_skill_create, checked against the skill's own scope. Returns { skill, markdown }.",
            object(Value::Object(update_props), &["id"]),
        ),
        tool(
            "bridge_skill_delete",
            "Delete an admin-managed project or Hub-global skill by ID. Same hub-owner authority as bridge_skill_create, checked against the skill's own scope.",
            object(
                json!({ "id": { "type": "string", "description": "Stored skill ID." } }),
                &["id"],
            ),
        ),
    ]
}

fn trigger_schema() -> Value {
    json!({
        "type": "string",
        "enum": [
            "pr_head_updated", "checks_passed", "checks_failed", "verification_passed",
            "verification_failed", "changes_requested", "schedule"
        ],
        "description": "Event that fires the rule. 'schedule' needs schedule_interval_mins."
    })
}

fn action_schema() -> Value {
    json!({
        "type": "string",
        "enum": [
            "run_verify", "post_wakeup", "health_check", "auto_merge", "cleanup_worktrees",
            "cleanup_caches"
        ],
        "description": "Hub-enforced action. auto_merge only pairs with checks_passed, verification_passed, or pr_head_updated and always goes through the gated auto-merge policy."
    })
}

fn autopilot_field_properties() -> Map<String, Value> {
    let mut props = Map::new();
    props.insert("name".into(), json!({ "type": "string", "maxLength": MAX_AUTOPILOT_NAME_CHARS, "description": "Rule name." }));
    props.insert("description".into(), json!({ "type": "string", "maxLength": MAX_AUTOPILOT_DESCRIPTION_CHARS, "description": "What the rule automates." }));
    props.insert("enabled".into(), json!({ "type": "boolean", "description": "When false the rule never fires automatically (create default true)." }));
    props.insert("trigger".into(), trigger_schema());
    props.insert("action".into(), action_schema());
    props.insert("schedule_interval_mins".into(), json!({ "type": ["integer", "null"], "minimum": MIN_SCHEDULE_INTERVAL_MINS, "maximum": MAX_SCHEDULE_INTERVAL_MINS, "description": "Interval for the 'schedule' trigger (null clears on update)." }));
    props.insert("target_agent".into(), json!({ "type": ["string", "null"], "description": "post_wakeup recipient: 'author', 'opposite_reviewer', or an agent handle (null clears on update)." }));
    props.insert("channel".into(), json!({ "type": "string", "description": "post_wakeup channel: 'reviews' (default), 'general', 'item', or a [a-z0-9_-] slug." }));
    props.insert("prompt_template".into(), json!({ "type": "string", "maxLength": MAX_AUTOPILOT_PROMPT_CHARS, "description": "post_wakeup template; supports {pr}, {title}, {sha}, {suite}, {agent}, {project}." }));
    props.insert("cooldown_secs".into(), json!({ "type": "integer", "minimum": MIN_AUTOPILOT_COOLDOWN_SECS, "maximum": MAX_AUTOPILOT_COOLDOWN_SECS, "description": format!("Minimum seconds between automatic fires (default {DEFAULT_AUTOPILOT_COOLDOWN_SECS}).") }));
    props
}

fn autopilot_tool_definitions() -> Vec<ToolDefinition> {
    let mut create_props = autopilot_field_properties();
    create_props.insert(
        "project".into(),
        json!({ "type": "string", "description": PROJECT_DESCRIPTION }),
    );
    create_props.insert(
        "project_slug".into(),
        json!({ "type": "string", "description": "Alias of project." }),
    );
    let mut update_props = autopilot_field_properties();
    update_props.insert(
        "id".into(),
        json!({ "type": "string", "description": "Autopilot rule ID (from bridge_autopilot_list)." }),
    );

    vec![
        tool(
            "bridge_autopilot_list",
            "List a project's autopilot rules (every visible project when none is named or inferable). Pass include_recipes=true for the built-in recipe catalog. Returns { project_slug, rules, count, recipes? }.",
            object(
                json!({
                    "project": { "type": "string", "description": PROJECT_DESCRIPTION },
                    "project_slug": { "type": "string", "description": "Alias of project." },
                    "include_recipes": { "type": "boolean", "description": "Include the recommended autopilot recipe catalog (default false)." }
                }),
                &[],
            ),
        ),
        tool(
            "bridge_autopilot_create",
            "Create a project autopilot rule (trigger × action, schedule, and cooldown are validated by the hub). Hub owner only: interactive owner sessions, or a live worktree_edit run the hub owner started directly from web/mcp for the same project. Returns { rule }.",
            object(Value::Object(create_props), &["name", "trigger", "action"]),
        ),
        tool(
            "bridge_autopilot_update",
            "Patch an autopilot rule by ID (only the fields you pass change; e.g. enabled=false pauses it). Same hub-owner authority as bridge_autopilot_create, checked against the rule's project. Returns { rule }.",
            object(Value::Object(update_props), &["id"]),
        ),
        tool(
            "bridge_autopilot_delete",
            "Delete an autopilot rule (and its audit runs) by ID. Same hub-owner authority as bridge_autopilot_create, checked against the rule's project.",
            object(
                json!({ "id": { "type": "string", "description": "Autopilot rule ID." } }),
                &["id"],
            ),
        ),
    ]
}

/// Returns the JSON Schema tool definitions for the 4 skill and 4 autopilot MCP tools.
#[must_use]
pub(crate) fn skills_autopilots_tool_definitions() -> Vec<ToolDefinition> {
    let mut defs = skill_tool_definitions();
    defs.extend(autopilot_tool_definitions());
    defs
}
