//! The one place a member's REST request is checked against [`crate::access::ROUTE_ACCESS`].
//!
//! It runs inside auth middleware, before any handler. MCP tool calls are checked at tool
//! dispatch instead, against `bridge_mcp::access::TOOL_ACCESS`.

use axum::RequestExt;
use axum::body::{Body, to_bytes};
use axum::extract::{MatchedPath, Query, RawPathParams, Request};
use axum::http::Method;
use axum::response::{IntoResponse, Response};
use bridge_core::access::MemberAccess;
use bridge_core::{BridgeError, BridgeStore};
use bridge_mcp::{
    ITEM_GITHUB_FIELDS, MILESTONE_ADMIN_FIELDS, McpCaller, MemberScope, authorize_member,
};
use serde_json::Value;

use crate::access::route_access;
use crate::error::ApiError;
use crate::routes::{MAX_ATTACHMENT_UPLOAD_BODY_BYTES, MAX_PROFILE_AVATAR_BODY_BYTES};

/// Largest JSON body read for any other route (axum's own default for `Json`).
const MAX_BODY_BYTES: usize = 2 * 1024 * 1024;

fn refuse(err: BridgeError) -> Response {
    ApiError(err).into_response()
}

/// Returns the request, with its body intact, if the member may make it.
pub(crate) async fn authorize_request(
    store: &dyn BridgeStore,
    caller: &McpCaller,
    scope: &MemberScope,
    mut req: Request,
) -> Result<Request, Response> {
    let method = req.method().clone();
    let Some(matched) = req.extensions().get::<MatchedPath>() else {
        return Err(refuse(BridgeError::Forbidden));
    };
    let path = matched.as_str().to_string();

    // Tool calls are checked one by one, and the `GET /mcp` stream filters its own events.
    if path == "/mcp" {
        return Ok(req);
    }

    let access = route_access(&method, &path);
    if access == MemberAccess::OwnerOnly {
        return Err(refuse(BridgeError::Forbidden));
    }

    let params = req
        .extract_parts::<RawPathParams>()
        .await
        .map_err(IntoResponse::into_response)?;
    let mut fields: Vec<(String, Value)> = params
        .iter()
        .map(|(key, value)| {
            let key = match key {
                "slug" => "project_slug",
                // Only the goal link route has `{kind}` in its path.
                "kind" => "target_kind",
                other => other,
            };
            (key.to_string(), Value::from(value))
        })
        .collect();
    let Query(query) = Query::<Vec<(String, String)>>::try_from_uri(req.uri())
        .map_err(IntoResponse::into_response)?;
    // POST, PATCH and PUT handlers read the body, the others read the query. A value sent in the
    // half a handler ignores could name a project it never sees, so a member may not send one.
    let reads_body = matches!(method, Method::POST | Method::PATCH | Method::PUT);
    if reads_body && !query.is_empty() {
        return Err(refuse(BridgeError::InvalidInput(
            "this request takes no query string".into(),
        )));
    }
    fields.extend(
        query
            .into_iter()
            .map(|(key, value)| (key, Value::String(value))),
    );

    let limit = if path == "/api/attachments" {
        MAX_ATTACHMENT_UPLOAD_BODY_BYTES
    } else if path == "/api/me/profile" {
        MAX_PROFILE_AVATAR_BODY_BYTES
    } else {
        MAX_BODY_BYTES
    };
    let (parts, body) = req.into_parts();
    let bytes = to_bytes(body, limit)
        .await
        .map_err(|_| refuse(BridgeError::InvalidInput("request body too large".into())))?;
    if !bytes.is_empty() {
        if !reads_body {
            return Err(refuse(BridgeError::InvalidInput(
                "this request takes no body".into(),
            )));
        }
        // Only an object: serde would also build a request struct from an array, by position.
        let Ok(Value::Object(map)) = serde_json::from_slice(&bytes) else {
            return Err(refuse(BridgeError::InvalidInput(
                "request body must be a JSON object".into(),
            )));
        };
        fields.extend(map);
    }

    let is_profile_update = matches!(
        (&method, path.as_str()),
        (&Method::PATCH, "/api/me/profile")
    );
    if is_profile_update {
        // Human profile display names never touch the agent roster or mention routing.
        fields.retain(|(key, _)| key != "display_name");
    }
    if matches!(
        (&method, path.as_str()),
        (&Method::GET, "/api/projects/{slug}/memories")
    ) {
        // `source` here is a read-only facet filter (`human`/`agent`/`repo`/`import`), not a
        // write-side message/evidence source.
        fields.retain(|(key, _)| key != "source");
    }
    if matches!(
        (&method, path.as_str()),
        (&Method::POST, "/api/projects/{slug}/memories/recall")
    ) {
        let writes_telemetry = fields
            .iter()
            .any(|(key, value)| key == "record_telemetry" && value.as_bool() == Some(true));
        if !writes_telemetry {
            // Read-only Live Recall Tester lets viewers simulate any agent's scope without writing.
            fields.retain(|(key, _)| key != "agent_id");
        }
    }
    let locked = match (&method, path.as_str()) {
        (&Method::POST, "/api/items") | (&Method::PATCH, "/api/items/{id}") => ITEM_GITHUB_FIELDS,
        (&Method::PATCH, "/api/milestones/{id}") => MILESTONE_ADMIN_FIELDS,
        _ => &[],
    };
    authorize_member(store, &caller.agent_id, scope, access, &fields, locked)
        .await
        .map_err(refuse)?;

    Ok(Request::from_parts(parts, Body::from(bytes)))
}
