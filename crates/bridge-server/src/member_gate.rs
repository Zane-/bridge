//! The one place a member's REST request, or a dispatched turn the hub owner didn't start, is
//! checked against [`crate::access::ROUTE_ACCESS`].
//!
//! It runs inside auth middleware, before any handler. MCP tool calls are checked at tool
//! dispatch instead, against `bridge_mcp::access::TOOL_ACCESS`.

use std::sync::Arc;

use axum::Json;
use axum::RequestExt;
use axum::body::{Body, to_bytes};
use axum::extract::{MatchedPath, Query, RawPathParams, Request};
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Response};
use bridge_core::access::MemberAccess;
use bridge_core::{BridgeError, BridgeStore};
use bridge_mcp::{
    ITEM_GITHUB_FIELDS, MILESTONE_ADMIN_FIELDS, McpCaller, authorize_held_turn, authorize_member,
};
use serde_json::{Value, json};

use crate::access::route_access;
use crate::error::ApiError;
use crate::routes::{MAX_ATTACHMENT_UPLOAD_BODY_BYTES, MAX_PROFILE_AVATAR_BODY_BYTES};

/// Largest JSON body read for any other route (axum's own default for `Json`).
const MAX_BODY_BYTES: usize = 2 * 1024 * 1024;

fn refuse(err: BridgeError) -> Response {
    ApiError(err).into_response()
}

fn refuse_held(err: BridgeError) -> Response {
    match err {
        BridgeError::Forbidden => (
            StatusCode::FORBIDDEN,
            Json(json!({
                "error": "the hub owner did not start this turn, so it reaches only its own project, or none when the hub can't tell which run it is",
                "code": "forbidden",
            })),
        )
            .into_response(),
        other => refuse(other),
    }
}

/// Dispatcher mutations that span all projects and cannot be scoped to a single held run.
fn is_global_dispatch_mutation(method: &Method, path: &str) -> bool {
    matches!(
        (method, path),
        (
            &Method::POST,
            "/api/dispatch/cursor" | "/api/dispatch/runs/retire-stale"
        )
    )
}

/// Extracts `(path, query, body)` fields from `req` without losing the body bytes.
async fn extract_request_fields(
    method: &Method,
    path: &str,
    mut req: Request,
) -> Result<
    (
        axum::http::request::Parts,
        axum::body::Bytes,
        Vec<(String, Value)>,
    ),
    Response,
> {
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
    // half a handler ignores could name a project it never sees, so restricted callers may not send
    // one.
    let reads_body = matches!(*method, Method::POST | Method::PATCH | Method::PUT);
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
    Ok((parts, bytes, fields))
}

/// Returns the request, with its body intact, if the caller may make it.
///
/// For a dispatched session serving a turn the hub owner didn't start, also narrows
/// `caller.held_to` to that turn's project(s) so downstream list and stream handlers stay inside
/// them.
pub(crate) async fn authorize_request(
    store: &dyn BridgeStore,
    caller: &mut McpCaller,
    req: Request,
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
    if caller.member.is_some() && access == MemberAccess::OwnerOnly {
        return Err(refuse(BridgeError::Forbidden));
    }

    let held_projects = if caller.dispatched {
        store
            .session_projects(caller.session())
            .await
            .map_err(refuse)?
    } else {
        None
    };

    if caller.member.is_none() && held_projects.is_none() {
        return Ok(req);
    }

    if held_projects.is_some()
        && (access == MemberAccess::OwnerOnly || is_global_dispatch_mutation(&method, &path))
    {
        return Err(refuse_held(BridgeError::Forbidden));
    }

    let (parts, bytes, fields) = extract_request_fields(&method, &path, req).await?;

    if let Some(scope) = caller.member.as_deref() {
        let mut member_fields = fields.clone();
        if matches!(
            (&method, path.as_str()),
            (&Method::PATCH, "/api/me/profile")
        ) {
            // Human profile display names never touch the agent roster or mention routing.
            member_fields.retain(|(key, _)| key != "display_name");
        }
        if matches!(
            (&method, path.as_str()),
            (&Method::GET, "/api/projects/{slug}/memories")
        ) {
            // `source` here is a read-only facet filter (`human`/`agent`/`repo`/`import`), not a
            // write-side message/evidence source.
            member_fields.retain(|(key, _)| key != "source");
        }
        if matches!(
            (&method, path.as_str()),
            (&Method::POST, "/api/projects/{slug}/memories/recall")
        ) {
            let writes_telemetry = member_fields
                .iter()
                .any(|(key, value)| key == "record_telemetry" && value.as_bool() == Some(true));
            if !writes_telemetry {
                // Read-only Live Recall Tester lets viewers simulate any agent's scope without
                // writing.
                member_fields.retain(|(key, _)| key != "agent_id");
            }
        }
        let locked = match (&method, path.as_str()) {
            (&Method::POST, "/api/items") | (&Method::PATCH, "/api/items/{id}") => {
                ITEM_GITHUB_FIELDS
            }
            (&Method::PATCH, "/api/milestones/{id}") => MILESTONE_ADMIN_FIELDS,
            _ => &[],
        };
        authorize_member(
            store,
            &caller.agent_id,
            scope,
            access,
            &member_fields,
            locked,
        )
        .await
        .map_err(refuse)?;
    }

    if let Some(projects) = held_projects {
        authorize_held_turn(store, &projects, access, &fields)
            .await
            .map_err(refuse_held)?;
        caller.held_to = Some(Arc::new(projects));
    }

    Ok(Request::from_parts(parts, Body::from(bytes)))
}
