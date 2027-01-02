//! Strict JSON Schema definitions for the 16 Bridge Flows MCP tools (`bridge_flow_*`).

use serde_json::{Map, Value, json};

use crate::protocol::ToolDefinition;

const PROJECT_DESC: &str = "Project slug (alias: project_slug). Optional when inferable from the current dispatched run or call session.";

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

/// Returns strict JSON Schema definitions for all 16 `bridge_flow_*` MCP tools.
#[must_use]
#[allow(clippy::too_many_lines)]
pub(crate) fn flow_tool_definitions() -> Vec<ToolDefinition> {
    vec![
        tool(
            "bridge_flow_list",
            "List project Flows (user flows, embedded built-in flows including all ported autopilots, or both) along with counts and active drafts. Filter with 'all' (default), 'user', or 'builtin'.",
            object(
                json!({
                    "project": { "type": "string", "description": PROJECT_DESC },
                    "project_slug": { "type": "string", "description": "Alias of project." },
                    "filter": { "type": "string", "enum": ["all", "user", "builtin"], "description": "Which flows to return: 'all' (default), 'user' (My Flows), or 'builtin' (Built-ins)." }
                }),
                &[],
            ),
        ),
        tool(
            "bridge_flow_get",
            "Fetch a single Flow definition (parsed spec, YAML source, metadata, and enabled state) by flow_id.",
            object(
                json!({
                    "project": { "type": "string", "description": PROJECT_DESC },
                    "project_slug": { "type": "string", "description": "Alias of project." },
                    "flow_id": { "type": "string", "description": "Flow ID (or built-in ID such as 'pr-guardian')." },
                    "id": { "type": "string", "description": "Alias of flow_id." }
                }),
                &[],
            ),
        ),
        tool(
            "bridge_flow_upsert",
            "Create or update a project Flow from structured `spec` JSON or `spec_yaml` (`bridge-flow/v1`). Validates against the layered block registry. Hub owner authority required.",
            object(
                json!({
                    "project": { "type": "string", "description": PROJECT_DESC },
                    "project_slug": { "type": "string", "description": "Alias of project." },
                    "id": { "type": "string", "description": "Optional explicit Flow ID (defaults to spec.id)." },
                    "name": { "type": "string", "description": "Optional display name override." },
                    "description": { "type": "string", "description": "Optional description override." },
                    "spec": { "type": "object", "description": "Structured bridge-flow/v1 FlowSpec object." },
                    "spec_yaml": { "type": "string", "description": "Raw bridge-flow/v1 YAML document (alternative to spec)." },
                    "enabled": { "type": "boolean", "description": "Whether automatic triggers are armed (default true)." }
                }),
                &[],
            ),
        ),
        tool(
            "bridge_flow_run",
            "Execute a Flow in live mode or safe Dry Run (`dry_run: true`, returning a Mutation Plan with zero external side effects). Returns { run, events }.",
            object(
                json!({
                    "project": { "type": "string", "description": PROJECT_DESC },
                    "project_slug": { "type": "string", "description": "Alias of project." },
                    "flow_id": { "type": "string", "description": "Target Flow ID to execute." },
                    "id": { "type": "string", "description": "Alias of flow_id." },
                    "dry_run": { "type": "boolean", "description": "When true, intercepts all writes and returns a Mutation Plan without mutating external state (default false)." },
                    "inputs": { "type": "object", "description": "Trigger/launch inputs object exposed as {{trigger.*}}." },
                    "use_last_real_event": { "type": "boolean", "description": "When true, replays the latest real historical trigger event payload for this Flow or trigger type." },
                    "replay_trigger_from_run_id": { "type": "string", "description": "Optional explicit historical FlowRun ID whose trigger payload should be replayed." },
                    "override_budget": { "type": "boolean", "description": "When true on a manual live run, bypasses daily run/cost budget limits (default false)." }
                }),
                &[],
            ),
        ),
        tool(
            "bridge_flow_run_inspect",
            "Inspect a Flow run's full metadata, Mutation Plan, error details, and chronological step event ledger (raw expressions, secret-redacted resolved inputs, outputs, and execution trace).",
            object(
                json!({
                    "run_id": { "type": "string", "description": "FlowRun ID (e.g. 'frun-...')." },
                    "step_id": { "type": "string", "description": "Optional step ID filter to highlight one step's events." }
                }),
                &["run_id"],
            ),
        ),
        tool(
            "bridge_flow_run_replay",
            "Replay or fork a historical Flow run starting from `from_step_id`, preserving completed upstream step outputs and optionally overriding step inputs (`dry_run` supported).",
            object(
                json!({
                    "run_id": { "type": "string", "description": "Original FlowRun ID to replay/fork from." },
                    "from_step_id": { "type": "string", "description": "Step ID to resume execution from." },
                    "input_overrides": { "type": "object", "description": "Optional map of edited input fields merged onto `from_step_id`." },
                    "dry_run": { "type": "boolean", "description": "When true, run the replay safely in Dry Run mode (default false)." }
                }),
                &["run_id", "from_step_id"],
            ),
        ),
        tool(
            "bridge_flow_run_debug",
            "First-class 'Debug with Agent': assemble a secret-redacted diagnostic bundle for a failed Flow run (Flow YAML, failed step raw/resolved inputs, error payload, trace, upstream outputs), open/reuse a Bridge debug thread, and wake an agent to diagnose and patch it.",
            object(
                json!({
                    "run_id": { "type": "string", "description": "Failed or inspected FlowRun ID." },
                    "step_id": { "type": "string", "description": "Optional failing step ID (defaults to run.failed_step_id)." },
                    "agent_id": { "type": "string", "description": "Optional agent handle to @mention in the debug thread." },
                    "force_new": { "type": "boolean", "description": "When true, always create a fresh debug thread instead of reusing an existing open debug_thread_id." },
                    "note": { "type": "string", "description": "Optional operator context appended to the diagnostic prompt." }
                }),
                &["run_id"],
            ),
        ),
        tool(
            "bridge_flow_block_list",
            "List available Flow Trigger and Action blocks across all discovery layers (embedded built-ins, project-DB custom blocks, and optional draft-scoped blocks).",
            object(
                json!({
                    "project": { "type": "string", "description": PROJECT_DESC },
                    "project_slug": { "type": "string", "description": "Alias of project." },
                    "kind": { "type": "string", "enum": ["trigger", "action"], "description": "Optional filter: 'trigger' or 'action'." },
                    "category": { "type": "string", "enum": ["core", "logic", "github", "dev", "bridge", "agent", "custom"], "description": "Optional category filter." },
                    "draft_id": { "type": "string", "description": "Optional draft ID to overlay ephemeral draft:// custom blocks." }
                }),
                &[],
            ),
        ),
        tool(
            "bridge_flow_block_upsert",
            "Create or update a custom YAML+Markdown Trigger (`bridge-flow-trigger/v1`) or Action (`bridge-flow-action/v1`) block in the project catalog. Hub owner authority required.",
            object(
                json!({
                    "project": { "type": "string", "description": PROJECT_DESC },
                    "project_slug": { "type": "string", "description": "Alias of project." },
                    "markdown": { "type": "string", "description": "Complete YAML frontmatter + Markdown block definition." }
                }),
                &["markdown"],
            ),
        ),
        tool(
            "bridge_flow_block_test",
            "Validate and dry-run test a single Trigger or Action block (by `block_id` or inline YAML+Markdown `markdown`) against sample inputs without mutating external state.",
            object(
                json!({
                    "project": { "type": "string", "description": PROJECT_DESC },
                    "project_slug": { "type": "string", "description": "Alias of project." },
                    "block_id": { "type": "string", "description": "Existing block ID to test (alternative to inline markdown)." },
                    "markdown": { "type": "string", "description": "Inline YAML+Markdown block source to validate and test." },
                    "inputs": { "type": "object", "description": "Sample inputs object." },
                    "dry_run": { "type": "boolean", "description": "Run in dry-run simulation mode (default true)." }
                }),
                &[],
            ),
        ),
        tool(
            "bridge_flow_draft_create",
            "Start a conversational FlowDraft session (new or cloned from `flow_id`) with an attached Bridge forum thread (`category: flows`).",
            object(
                json!({
                    "project": { "type": "string", "description": PROJECT_DESC },
                    "project_slug": { "type": "string", "description": "Alias of project." },
                    "flow_id": { "type": "string", "description": "Optional existing Flow ID to clone into this draft." },
                    "name": { "type": "string", "description": "Optional initial Flow name." },
                    "prompt": { "type": "string", "description": "Optional natural-language goal posted into the draft thread." },
                    "agent_id": { "type": "string", "description": "Optional assigned authoring agent handle." },
                    "spec": { "type": "object", "description": "Optional initial FlowSpec JSON." }
                }),
                &[],
            ),
        ),
        tool(
            "bridge_flow_draft_get",
            "Read a conversational FlowDraft (current revision, working FlowSpec, draft-scoped custom blocks, validation report, and last patch summary).",
            object(
                json!({
                    "draft_id": { "type": "string", "description": "Draft ID (e.g. 'draft-...')." }
                }),
                &["draft_id"],
            ),
        ),
        tool(
            "bridge_flow_draft_patch",
            "Atomically apply structured FlowPatchOp operations (`set_meta`, `set_trigger`, `insert_step`, `update_step`, `move_step`, `remove_step`, `upsert_draft_block`, `remove_draft_block`) against optimistic `base_revision`. Returns conflict info with latest spec when `base_revision` is stale.",
            object(
                json!({
                    "draft_id": { "type": "string", "description": "Target FlowDraft ID." },
                    "base_revision": { "type": "integer", "minimum": 1, "description": "Expected current draft revision for optimistic concurrency." },
                    "ops": { "type": "array", "items": { "type": "object" }, "minItems": 1, "description": "Ordered list of FlowPatchOp objects." },
                    "source": { "type": "string", "enum": ["agent", "canvas", "human", "system"], "description": "Actor kind applying the patch (defaults to 'agent' for MCP)." }
                }),
                &["draft_id", "base_revision", "ops"],
            ),
        ),
        tool(
            "bridge_flow_draft_dry_run",
            "Dry-run a FlowDraft (including its ephemeral `draft://` custom blocks) without publishing or mutating external state. Returns { run, events }.",
            object(
                json!({
                    "draft_id": { "type": "string", "description": "Target FlowDraft ID." },
                    "inputs": { "type": "object", "description": "Optional trigger input payload for simulation." },
                    "use_last_real_event": { "type": "boolean", "description": "When true, replays the latest real historical trigger event payload matching this draft's Flow or trigger type." },
                    "replay_trigger_from_run_id": { "type": "string", "description": "Optional explicit historical FlowRun ID whose trigger payload should be replayed." }
                }),
                &["draft_id"],
            ),
        ),
        tool(
            "bridge_flow_draft_publish",
            "Validate a FlowDraft, promote draft-scoped custom blocks into the project catalog, upsert the published Flow, and mark the draft published.",
            object(
                json!({
                    "draft_id": { "type": "string", "description": "Target FlowDraft ID." },
                    "enable": { "type": "boolean", "description": "Whether to enable triggers on the published Flow (default true)." },
                    "promote_blocks": { "type": "boolean", "description": "Whether to promote draft_blocks into project flow_blocks (default true)." }
                }),
                &["draft_id"],
            ),
        ),
        tool(
            "bridge_flow_draft_discard",
            "Discard an active FlowDraft cleanly without modifying any published Flow.",
            object(
                json!({
                    "draft_id": { "type": "string", "description": "Target FlowDraft ID to discard." }
                }),
                &["draft_id"],
            ),
        ),
        tool(
            "bridge_flow_fix_propose",
            "Propose a structured FlowPatchOp fix for a failed Flow run and emit an interactive one-tap Fix Proposal Card (`Dry Run Fix` / `Apply & Replay`) directly inside the run's debug thread.",
            object(
                json!({
                    "run_id": { "type": "string", "description": "Failed FlowRun ID being diagnosed." },
                    "title": { "type": "string", "description": "Short human-readable proposal title." },
                    "diagnosis": { "type": "string", "description": "Concise root-cause diagnosis and summary of the proposed fix." },
                    "ops": { "type": "array", "items": { "type": "object" }, "minItems": 1, "description": "Ordered list of FlowPatchOp operations to repair the Flow." },
                    "failed_step_id": { "type": "string", "description": "Optional failing step ID (defaults to run.failed_step_id)." },
                    "thread_id": { "type": "string", "description": "Optional debug thread ID (defaults to run.debug_thread_id)." },
                    "post_to_thread": { "type": "boolean", "description": "When true (default), posts a Fix Proposal Card marker into the linked debug thread." }
                }),
                &["run_id", "title", "ops"],
            ),
        ),
        tool(
            "bridge_flow_block_crystallize",
            "Verify and optionally promote a deterministic crystallized version of an agentic or hybrid Flow block against its historical execution samples.",
            object(
                json!({
                    "project": { "type": "string", "description": PROJECT_DESC },
                    "project_slug": { "type": "string", "description": "Alias of project." },
                    "block_id": { "type": "string", "description": "Target agentic/hybrid block ID to crystallize." },
                    "handler": { "type": "string", "description": "Optional deterministic handler URI (e.g. builtin://..., shell://..., http://...)." },
                    "markdown": { "type": "string", "description": "Optional complete deterministic YAML+Markdown block source." },
                    "dry_run_only": { "type": "boolean", "description": "When true, verifies samples without promoting the block (default false)." },
                    "force": { "type": "boolean", "description": "When true, promotes even if match_rate < 1.0 or zero samples exist (default false)." }
                }),
                &["block_id"],
            ),
        ),
        tool(
            "bridge_flow_fixture_pin",
            "Pin a real historical Flow run's trigger payload (or a custom JSON payload) as a reusable regression test fixture for a Flow.",
            object(
                json!({
                    "project": { "type": "string", "description": PROJECT_DESC },
                    "project_slug": { "type": "string", "description": "Alias of project." },
                    "flow_id": { "type": "string", "description": "Target Flow ID." },
                    "name": { "type": "string", "description": "Human-readable fixture name." },
                    "description": { "type": "string", "description": "Optional notes describing what this regression fixture checks." },
                    "source_run_id": { "type": "string", "description": "Optional historical FlowRun ID whose trigger payload should be pinned." },
                    "trigger_payload": { "type": "object", "description": "Optional custom trigger payload when not pinning from source_run_id." },
                    "expected_status": { "type": "string", "enum": ["succeeded", "failed", "waiting_approval", "simulated", "cancelled"], "description": "Expected run status (defaults to succeeded)." }
                }),
                &["flow_id", "name"],
            ),
        ),
        tool(
            "bridge_flow_fixtures_run",
            "Batch dry-run every pinned test fixture for a Flow (or an active FlowDraft) and return pass/fail regression suite results.",
            object(
                json!({
                    "project": { "type": "string", "description": PROJECT_DESC },
                    "project_slug": { "type": "string", "description": "Alias of project." },
                    "flow_id": { "type": "string", "description": "Target Flow ID (optional when draft_id is supplied)." },
                    "draft_id": { "type": "string", "description": "Optional active FlowDraft ID to test against the Flow's pinned fixtures." }
                }),
                &[],
            ),
        ),
        tool(
            "bridge_flow_run_diff",
            "Compute a step-by-step run-to-run diff (status changes, branch divergence, duration/token/cost deltas, and output path diffs) between two Flow runs.",
            object(
                json!({
                    "base_run_id": { "type": "string", "description": "Baseline FlowRun ID." },
                    "target_run_id": { "type": "string", "description": "Comparison target FlowRun ID." }
                }),
                &["base_run_id", "target_run_id"],
            ),
        ),
        tool(
            "bridge_flow_pack_export",
            "Export a portable, secret-redacted shareable Flow Pack (`bridge-flow-pack/v1`) bundling a Flow's YAML specification together with every non-built-in custom block it references.",
            object(
                json!({
                    "project": { "type": "string", "description": PROJECT_DESC },
                    "project_slug": { "type": "string", "description": "Alias of project." },
                    "flow_id": { "type": "string", "description": "Flow ID to export." },
                    "id": { "type": "string", "description": "Alias of flow_id." }
                }),
                &[],
            ),
        ),
        tool(
            "bridge_flow_pack_import",
            "Validate and import a shareable Flow Pack (`bridge-flow-pack/v1`) into a project, installing bundled custom blocks and upserting the Flow with optional rename.",
            object(
                json!({
                    "project": { "type": "string", "description": PROJECT_DESC },
                    "project_slug": { "type": "string", "description": "Alias of project." },
                    "pack": { "type": "object", "description": "FlowPack JSON document (`schema: bridge-flow-pack/v1`)." },
                    "new_flow_id": { "type": "string", "description": "Optional new Flow ID override on import." },
                    "new_flow_name": { "type": "string", "description": "Optional new Flow display name override on import." },
                    "enable": { "type": "boolean", "description": "Optional enabled state override on import." }
                }),
                &["pack"],
            ),
        ),
    ]
}
