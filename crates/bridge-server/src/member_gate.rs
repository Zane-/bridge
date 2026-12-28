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
use bridge_core::{BridgeError, BridgeResult, BridgeStore};
use bridge_mcp::{ITEM_GITHUB_FIELDS, McpCaller, MemberScope, authorize_member};
use serde_json::Value;

use crate::access::route_access;
use crate::error::ApiError;
use crate::routes::MAX_ATTACHMENT_UPLOAD_BODY_BYTES;

/// Largest JSON body read for any other route (axum's own default for `Json`).
const MAX_BODY_BYTES: usize = 2 * 1024 * 1024;

/// Loads what the member behind a token may touch.
pub(crate) async fn load_scope(
    store: &dyn BridgeStore,
    member_id: &str,
) -> BridgeResult<MemberScope> {
    let member = store
        .list_members()
        .await?
        .into_iter()
        .find(|member| member.id == member_id && member.revoked_at.is_none())
        .ok_or(BridgeError::Forbidden)?;
    let roles = store
        .list_project_memberships(Some(member_id), None)
        .await?
        .into_iter()
        .map(|membership| (membership.project_slug, membership.role))
        .collect();
    Ok(MemberScope {
        member_id: member.id,
        display_name: member.display_name,
        roles,
    })
}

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

    // Tool calls are checked one by one. `GET /mcp` streams every hub event, so it stays closed.
    if path == "/mcp" {
        return if method == Method::POST || method == Method::DELETE {
            Ok(req)
        } else {
            Err(refuse(BridgeError::Forbidden))
        };
    }

    let access = route_access(&method, &path);
    if !matches!(access, MemberAccess::Project(..) | MemberAccess::OwnData) {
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

    let writes_item = matches!(
        (&method, path.as_str()),
        (&Method::POST, "/api/items") | (&Method::PATCH, "/api/items/{id}")
    );
    let locked = if writes_item { ITEM_GITHUB_FIELDS } else { &[] };
    authorize_member(store, &caller.agent_id, scope, access, &fields, locked)
        .await
        .map_err(refuse)?;

    Ok(Request::from_parts(parts, Body::from(bytes)))
}
