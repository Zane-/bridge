//! Axum Streamable HTTP MCP transport (`POST /mcp`, `GET /mcp` SSE, `DELETE /mcp`).

use std::convert::Infallible;
use std::sync::Arc;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Extension, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use bridge_core::{
    DISPATCHED_PROFILE_HEADER, DISPATCHED_RUN_HEADER, DISPATCHED_SESSION_HEADER, PermissionProfile,
};
use futures_util::stream::{Stream, StreamExt};
use serde_json::json;
use tokio_stream::wrappers::BroadcastStream;
use tokio_stream::wrappers::errors::BroadcastStreamRecvError;
use tracing::warn;

use crate::protocol::{
    CallToolParams, ERR_INTERNAL, ERR_INVALID_PARAMS, ERR_INVALID_REQUEST, ERR_METHOD_NOT_FOUND,
    ERR_PARSE, ERR_SESSION_NOT_FOUND, JSONRPC_VERSION, JsonRpcRequest, JsonRpcResponse,
    MCP_PROTOCOL_VERSION, MCP_SESSION_HEADER_LOWER, SERVER_INSTRUCTIONS, SERVER_NAME,
    SERVER_VERSION,
};
use crate::reach::member_receives;
use crate::state::{McpCaller, McpState};
use crate::tools::{CALL_ACTION_TOOLS, dispatch_tool, is_call_session_tool, tool_definitions};

/// Maximum JSON-RPC request body accepted by `POST /mcp` (70 MiB to hold 50 MiB base64 uploads).
const MAX_MCP_BODY_BYTES: usize = 70 * 1024 * 1024;

/// Builds the Axum router serving the MCP Streamable HTTP endpoint at `/mcp`.
///
/// Routes:
/// - `POST /mcp`: JSON-RPC 2.0 requests and notifications (`initialize`,
///   `notifications/initialized`, `ping`, `tools/list`, `tools/call`).
/// - `GET /mcp`: Server-Sent Events (SSE) stream pushing live `HubEvent` notifications.
/// - `DELETE /mcp`: Closes the MCP session identified by `Mcp-Session-Id`.
pub fn mcp_router(state: Arc<McpState>) -> Router {
    Router::new()
        .route(
            "/mcp",
            post(handle_post)
                .layer(DefaultBodyLimit::max(MAX_MCP_BODY_BYTES))
                .get(handle_get)
                .delete(handle_delete),
        )
        .with_state(state)
}

fn json_rpc_response(
    status: StatusCode,
    payload: &JsonRpcResponse,
    session_id: Option<&str>,
) -> Response {
    let body = serde_json::to_string(payload).unwrap_or_else(|_| {
        r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32603,"message":"serialization error"}}"#
            .to_string()
    });

    let mut headers = HeaderMap::new();
    headers.insert(
        HeaderName::from_static("content-type"),
        HeaderValue::from_static("application/json"),
    );
    if let Some(sid) = session_id
        && let Ok(val) = HeaderValue::from_str(sid)
    {
        headers.insert(HeaderName::from_static(MCP_SESSION_HEADER_LOWER), val);
    }

    (status, headers, body).into_response()
}

fn accepted_response(session_id: Option<&str>) -> Response {
    let mut headers = HeaderMap::new();
    if let Some(sid) = session_id
        && let Ok(val) = HeaderValue::from_str(sid)
    {
        headers.insert(HeaderName::from_static(MCP_SESSION_HEADER_LOWER), val);
    }
    (StatusCode::ACCEPTED, headers).into_response()
}

async fn handle_post(
    State(state): State<Arc<McpState>>,
    headers: HeaderMap,
    caller_ext: Option<Extension<McpCaller>>,
    body: Bytes,
) -> Response {
    let incoming_session = headers
        .get(MCP_SESSION_HEADER_LOWER)
        .and_then(|val| val.to_str().ok())
        .map(str::trim)
        .filter(|sid| !sid.is_empty())
        .map(str::to_string);
    let mut caller = session_caller(&headers, caller_ext);
    if caller.call.is_none()
        && let Some(ref sid) = incoming_session
        && state.has_session(sid)
    {
        caller.mcp_session_id = Some(sid.clone());
    }

    let req: JsonRpcRequest = match serde_json::from_slice(&body) {
        Ok(parsed) => parsed,
        Err(err) => {
            let resp = JsonRpcResponse::err(None, ERR_PARSE, format!("invalid JSON: {err}"));
            return json_rpc_response(StatusCode::OK, &resp, incoming_session.as_deref());
        }
    };

    if req.jsonrpc != JSONRPC_VERSION {
        let resp = JsonRpcResponse::err(
            req.id,
            ERR_INVALID_REQUEST,
            format!("unsupported jsonrpc version '{}'", req.jsonrpc),
        );
        return json_rpc_response(StatusCode::OK, &resp, incoming_session.as_deref());
    }

    if req.method != "initialize"
        && caller.dispatched_run_id.is_none()
        && let Some(ref sid) = incoming_session
        && !state.has_session(sid)
    {
        let resp = JsonRpcResponse::err(req.id, ERR_SESSION_NOT_FOUND, "Session not found");
        return json_rpc_response(StatusCode::NOT_FOUND, &resp, None);
    }

    if req.method == "notifications/initialized" || req.method.starts_with("notifications/") {
        return accepted_response(incoming_session.as_deref());
    }

    match req.method.as_str() {
        "initialize" => {
            let session_id = state.create_session();
            let result = json!({
                "protocolVersion": MCP_PROTOCOL_VERSION,
                "capabilities": {
                    "tools": {}
                },
                "serverInfo": {
                    "name": SERVER_NAME,
                    "version": SERVER_VERSION
                },
                "instructions": SERVER_INSTRUCTIONS
            });
            let resp = JsonRpcResponse::ok(req.id, result);
            json_rpc_response(StatusCode::OK, &resp, Some(&session_id))
        }
        "ping" => {
            let resp = JsonRpcResponse::ok(req.id, json!({}));
            json_rpc_response(StatusCode::OK, &resp, incoming_session.as_deref())
        }
        "tools/list" => {
            let mut tools = tool_definitions();
            if caller.call.is_some() {
                // The action tools are listed even while closed: a session lists its tools once,
                // and actions can be turned on partway through a call.
                tools.retain(|tool| {
                    is_call_session_tool(&tool.name)
                        || CALL_ACTION_TOOLS.contains(&tool.name.as_str())
                });
            }
            let resp = JsonRpcResponse::ok(req.id, json!({ "tools": tools }));
            json_rpc_response(StatusCode::OK, &resp, incoming_session.as_deref())
        }
        "tools/call" => {
            let resp = handle_tools_call(&state, &caller, req).await;
            json_rpc_response(StatusCode::OK, &resp, incoming_session.as_deref())
        }
        other => {
            if req.id.is_none() {
                return accepted_response(incoming_session.as_deref());
            }
            let resp = JsonRpcResponse::err(
                req.id,
                ERR_METHOD_NOT_FOUND,
                format!("method not found: '{other}'"),
            );
            json_rpc_response(StatusCode::OK, &resp, incoming_session.as_deref())
        }
    }
}

async fn handle_tools_call(
    state: &McpState,
    caller: &McpCaller,
    req: JsonRpcRequest,
) -> JsonRpcResponse {
    let Some(raw_params) = req.params else {
        return JsonRpcResponse::err(req.id, ERR_INVALID_PARAMS, "missing params for tools/call");
    };

    let params: CallToolParams = match serde_json::from_value(raw_params) {
        Ok(parsed) => parsed,
        Err(err) => {
            return JsonRpcResponse::err(
                req.id,
                ERR_INVALID_PARAMS,
                format!("invalid tools/call params: {err}"),
            );
        }
    };

    match dispatch_tool(state, caller, &params.name, params.arguments).await {
        Ok(tool_result) => match serde_json::to_value(tool_result) {
            Ok(val) => JsonRpcResponse::ok(req.id, val),
            Err(err) => JsonRpcResponse::err(
                req.id,
                ERR_INTERNAL,
                format!("failed to serialize tool result: {err}"),
            ),
        },
        Err((code, msg)) => JsonRpcResponse::err(req.id, code, msg),
    }
}

fn notification(method: &str, params: &impl serde::Serialize) -> Event {
    let body = json!({
        "jsonrpc": JSONRPC_VERSION,
        "method": method,
        "params": params,
    });
    Event::default().data(serde_json::to_string(&body).unwrap_or_default())
}

/// Copies dispatched-session metadata (`x-bridge-dispatched*`) from HTTP headers onto `caller`.
pub fn apply_dispatched_headers(caller: &mut McpCaller, headers: &HeaderMap) {
    // A call session's limits come from its credential, so its headers say nothing about them.
    if caller.call.is_some() {
        return;
    }
    caller.dispatched = headers.contains_key(DISPATCHED_SESSION_HEADER);
    caller.dispatched_profile = if caller.dispatched {
        let parsed = headers
            .get(DISPATCHED_PROFILE_HEADER)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse::<PermissionProfile>().ok())
            .unwrap_or(PermissionProfile::ReadReviewReply);
        Some(parsed)
    } else {
        None
    };
    caller.dispatched_run_id = headers
        .get(DISPATCHED_RUN_HEADER)
        .filter(|_| caller.dispatched)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_string);
}

/// The caller behind a request, with what its headers say about a dispatched session.
fn session_caller(headers: &HeaderMap, caller_ext: Option<Extension<McpCaller>>) -> McpCaller {
    let mut caller = caller_ext.map_or_else(McpCaller::default, |Extension(c)| c);
    apply_dispatched_headers(&mut caller, headers);
    caller
}

async fn handle_get(
    State(state): State<Arc<McpState>>,
    headers: HeaderMap,
    caller_ext: Option<Extension<McpCaller>>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let caller = session_caller(&headers, caller_ext);
    // Dispatched sessions read through tools, which check every call. The stream can outlive the
    // turn it was opened in, so it tells them nothing, not even how many events were skipped.
    let silent = caller.dispatched;
    let member = caller.member.map(|member| member.member_id.clone());
    let store = Arc::clone(&state.store);
    let rx = state.store.subscribe();
    // `None` ends the stream and `Some(None)` skips one event.
    let stream = BroadcastStream::new(rx)
        .then(move |item| {
            let member = member.clone();
            let store = Arc::clone(&store);
            async move {
                match item {
                    _ if silent => Some(None),
                    Ok(hub_event) => {
                        let send = match &member {
                            Some(id) => member_receives(store.as_ref(), id, &hub_event).await?,
                            None => true,
                        };
                        Some(send.then(|| notification("notifications/bridge/event", &hub_event)))
                    }
                    Err(BroadcastStreamRecvError::Lagged(skipped)) => {
                        warn!(skipped, "MCP SSE subscriber lagged behind broadcast stream");
                        let params = json!({ "skipped": skipped });
                        Some(Some(notification("notifications/bridge/lagged", &params)))
                    }
                }
            }
        })
        .take_while(|step| std::future::ready(step.is_some()))
        .filter_map(|step| std::future::ready(step.flatten().map(Ok)));

    Sse::new(stream).keep_alive(KeepAlive::default())
}

async fn handle_delete(State(state): State<Arc<McpState>>, headers: HeaderMap) -> StatusCode {
    if let Some(sid) = headers
        .get(MCP_SESSION_HEADER_LOWER)
        .and_then(|val| val.to_str().ok())
    {
        let _ = state.remove_session(sid);
    }
    StatusCode::NO_CONTENT
}
