//! MCP tool registry, permission enforcement, and dispatch.

mod forum;
mod messaging;
mod review_lock;
mod schemas;
mod work;

use collab_core::CollabError;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::protocol::{ERR_INVALID_PARAMS, ToolCallResult};
use crate::state::{McpCaller, McpState};

pub use schemas::tool_definitions;

/// All supported MCP tool names in deterministic order (21 tools).
pub const TOOL_NAMES: [&str; 21] = [
    "collab_register",
    "collab_who",
    "collab_project_upsert",
    "collab_project_get",
    "collab_item_create",
    "collab_item_list",
    "collab_item_get",
    "collab_claim",
    "collab_release",
    "collab_review_submit",
    "collab_review_queue",
    "collab_lock_acquire",
    "collab_lock_release",
    "collab_post",
    "collab_read",
    "collab_wait",
    "collab_github_sync",
    "collab_thread_create",
    "collab_thread_list",
    "collab_thread_get",
    "collab_thread_update",
];

/// Returns `true` if `tool_name` mutates state and requires `caller.role.can_write()`.
#[must_use]
pub fn is_mutating_tool(tool_name: &str) -> bool {
    matches!(
        tool_name,
        "collab_register"
            | "collab_project_upsert"
            | "collab_item_create"
            | "collab_claim"
            | "collab_release"
            | "collab_review_submit"
            | "collab_lock_acquire"
            | "collab_lock_release"
            | "collab_post"
            | "collab_github_sync"
            | "collab_thread_create"
            | "collab_thread_update"
    )
}

/// Returns `true` if `tool_name` is a registered Collab MCP tool.
#[must_use]
pub fn is_known_tool(tool_name: &str) -> bool {
    TOOL_NAMES.contains(&tool_name)
}

/// Dispatches an MCP `tools/call` invocation to its typed handler.
///
/// Returns `Err((jsonrpc_code, message))` only for protocol-level errors (unknown tool name);
/// domain, validation, and permission errors are returned as `Ok(ToolCallResult)` with
/// `is_error == true`.
pub(crate) async fn dispatch_tool(
    state: &McpState,
    caller: &McpCaller,
    name: &str,
    arguments: Option<Value>,
) -> Result<ToolCallResult, (i32, String)> {
    if !is_known_tool(name) {
        return Err((ERR_INVALID_PARAMS, format!("unknown tool: '{name}'")));
    }

    if is_mutating_tool(name) && !caller.role.can_write() {
        return Ok(ToolCallResult::error_json(
            "forbidden",
            format!(
                "caller '{}' with role '{}' cannot invoke mutating tool '{name}'",
                caller.agent_id, caller.role
            ),
            None,
        ));
    }

    let raw_args = arguments.unwrap_or_else(|| Value::Object(serde_json::Map::new()));
    let outcome = match name {
        "collab_register" => work::handle_register(state, caller, raw_args).await,
        "collab_who" => work::handle_who(state, raw_args).await,
        "collab_project_upsert" => work::handle_project_upsert(state, raw_args).await,
        "collab_project_get" => forum::handle_project_get(state, raw_args).await,
        "collab_item_create" => work::handle_item_create(state, caller, raw_args).await,
        "collab_item_list" => work::handle_item_list(state, raw_args).await,
        "collab_item_get" => work::handle_item_get(state, raw_args).await,
        "collab_claim" => work::handle_claim(state, caller, raw_args).await,
        "collab_release" => work::handle_release(state, caller, raw_args).await,
        "collab_review_submit" => review_lock::handle_review_submit(state, caller, raw_args).await,
        "collab_review_queue" => review_lock::handle_review_queue(state, raw_args).await,
        "collab_lock_acquire" => review_lock::handle_lock_acquire(state, caller, raw_args).await,
        "collab_lock_release" => review_lock::handle_lock_release(state, caller, raw_args).await,
        "collab_post" => messaging::handle_post(state, caller, raw_args).await,
        "collab_read" => messaging::handle_read(state, raw_args).await,
        "collab_wait" => messaging::handle_wait(state, caller, raw_args).await,
        "collab_github_sync" => review_lock::handle_github_sync(state, raw_args).await,
        "collab_thread_create" => forum::handle_thread_create(state, caller, raw_args).await,
        "collab_thread_list" => forum::handle_thread_list(state, raw_args).await,
        "collab_thread_get" => forum::handle_thread_get(state, raw_args).await,
        "collab_thread_update" => forum::handle_thread_update(state, raw_args).await,
        _ => return Err((ERR_INVALID_PARAMS, format!("unknown tool: '{name}'"))),
    };

    Ok(match outcome {
        Ok(value) => ToolCallResult::ok_json(&value),
        Err(err) => ToolCallResult::from_collab_error(&err),
    })
}

/// Deserializes tool arguments into `T`, mapping serde errors into [`CollabError::InvalidInput`].
pub(crate) fn parse_args<T: DeserializeOwned>(raw: Value) -> Result<T, CollabError> {
    serde_json::from_value(raw).map_err(|err| CollabError::InvalidInput(err.to_string()))
}

/// Validates that a required string field is non-empty after trimming.
pub(crate) fn require_non_empty(field: &str, value: &str) -> Result<String, CollabError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(CollabError::InvalidInput(format!(
            "'{field}' must not be empty"
        )));
    }
    Ok(trimmed.to_string())
}

/// Resolves an optional caller-overridable handle, defaulting to `caller.agent_id`.
pub(crate) fn resolve_actor(
    explicit: Option<String>,
    caller: &McpCaller,
    field: &str,
) -> Result<String, CollabError> {
    match explicit {
        Some(value) => require_non_empty(field, &value),
        None => require_non_empty(field, &caller.agent_id),
    }
}
