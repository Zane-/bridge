//! Authenticated file and image attachment upload & download REST handlers.

use axum::Json;
use axum::extract::{Extension, Path, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use bridge_core::{AttachmentMeta, BridgeError, CreateAttachment, MAX_ATTACHMENT_BYTES};
use bridge_mcp::McpCaller;
use serde::Deserialize;

use crate::auth::require_write;
use crate::error::{ApiError, ApiResult};
use crate::routes::extract_caller;
use crate::state::AppState;

/// Maximum JSON request body for `/api/attachments` (70 MiB to hold up to 50 MiB base64 payload).
pub const MAX_ATTACHMENT_UPLOAD_BODY_BYTES: usize = 70 * 1024 * 1024;

#[derive(Debug, Deserialize)]
pub struct UploadAttachmentRequest {
    #[serde(default, alias = "project")]
    pub project_slug: Option<String>,
    pub filename: String,
    #[serde(default)]
    pub content_type: Option<String>,
    pub data_base64: String,
}

fn decode_b64_char(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' | b'-' => Some(62),
        b'/' | b'_' => Some(63),
        _ => None,
    }
}

/// Decodes standard/URL-safe base64 (stripping an optional `data:<mime>;base64,` prefix).
pub(crate) fn decode_base64_payload(
    raw: &str,
    max_decoded_bytes: usize,
) -> Result<(Option<String>, Vec<u8>), ApiError> {
    let trimmed = raw.trim();
    let (data_uri_mime, b64_part) = if let Some(rest) = trimmed.strip_prefix("data:") {
        let Some((header_part, payload_part)) = rest.split_once(',') else {
            return Err(ApiError::bad_request("invalid data URI attachment payload"));
        };
        let mime = header_part
            .split(';')
            .next()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        (mime, payload_part)
    } else {
        (None, trimmed)
    };

    let clean: Vec<u8> = b64_part
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    if clean.is_empty() {
        return Err(ApiError::bad_request("attachment data_base64 is empty"));
    }

    let estimated = (clean.len() / 4) * 3 + 3;
    if estimated > max_decoded_bytes + 3 {
        return Err(ApiError::bad_request(format!(
            "attachment exceeds maximum size of {max_decoded_bytes} bytes"
        )));
    }

    let mut out = Vec::with_capacity(estimated);
    let mut chunk_vals = [0u8; 4];
    let mut chunk_len = 0usize;
    let mut seen_pad = 0usize;

    for &b in &clean {
        if b == b'=' {
            seen_pad += 1;
            if seen_pad > 2 {
                return Err(ApiError::bad_request("invalid base64 padding"));
            }
            chunk_vals[chunk_len] = 0;
            chunk_len += 1;
        } else {
            if seen_pad > 0 {
                return Err(ApiError::bad_request(
                    "unexpected base64 character after padding",
                ));
            }
            let Some(val) = decode_b64_char(b) else {
                return Err(ApiError::bad_request("invalid base64 character"));
            };
            chunk_vals[chunk_len] = val;
            chunk_len += 1;
        }

        if chunk_len == 4 {
            let b0 = (chunk_vals[0] << 2) | (chunk_vals[1] >> 4);
            out.push(b0);
            if seen_pad < 2 {
                let b1 = (chunk_vals[1] << 4) | (chunk_vals[2] >> 2);
                out.push(b1);
            }
            if seen_pad == 0 {
                let b2 = (chunk_vals[2] << 6) | chunk_vals[3];
                out.push(b2);
            }
            if out.len() > max_decoded_bytes {
                return Err(ApiError::bad_request(format!(
                    "attachment exceeds maximum size of {max_decoded_bytes} bytes"
                )));
            }
            chunk_len = 0;
        }
    }

    // Support unpadded base64 tail of 2 or 3 chars.
    match chunk_len {
        0 => {}
        2 if seen_pad == 0 => {
            out.push((chunk_vals[0] << 2) | (chunk_vals[1] >> 4));
        }
        3 if seen_pad == 0 => {
            out.push((chunk_vals[0] << 2) | (chunk_vals[1] >> 4));
            out.push((chunk_vals[1] << 4) | (chunk_vals[2] >> 2));
        }
        _ => return Err(ApiError::bad_request("truncated base64 payload")),
    }

    if out.len() > max_decoded_bytes {
        return Err(ApiError::bad_request(format!(
            "attachment exceeds maximum size of {max_decoded_bytes} bytes"
        )));
    }
    if out.is_empty() {
        return Err(ApiError::bad_request("attachment data must not be empty"));
    }

    Ok((data_uri_mime, out))
}

/// `POST /api/attachments`
pub async fn upload_attachment(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Json(body): Json<UploadAttachmentRequest>,
) -> ApiResult<(StatusCode, Json<AttachmentMeta>)> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;

    let (data_uri_mime, bytes) = decode_base64_payload(&body.data_base64, MAX_ATTACHMENT_BYTES)?;
    let project_slug = body
        .project_slug
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("default")
        .to_string();
    let content_type = body
        .content_type
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or(data_uri_mime)
        .unwrap_or_default();

    let meta = state
        .store
        .create_attachment(CreateAttachment {
            project_slug,
            uploader_id: caller.agent_id,
            filename: body.filename,
            content_type,
            data: bytes,
        })
        .await?;

    Ok((StatusCode::CREATED, Json(meta)))
}

/// `GET /api/attachments/{id}`
pub async fn get_attachment(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
) -> ApiResult<Response> {
    let caller = extract_caller(caller_ext)?;
    let stored = state.store.get_attachment(&id).await?;
    if stored.meta.includes_private_activity
        && !caller.can_see_private_activity(&stored.meta.project_slug)
    {
        return Err(BridgeError::Forbidden.into());
    }

    let mut resp = Response::new(axum::body::Body::from(stored.data));
    *resp.status_mut() = StatusCode::OK;
    let headers = resp.headers_mut();
    // Never serve active HTML/SVG payloads directly as executable content on the Bridge origin.
    // The app's sandboxed mockup viewer fetches raw UTF-8 text and renders inside an originless
    // sandboxed iframe/WKWebView with an egress-blocking CSP.
    let served_content_type = if stored.meta.is_image {
        stored.meta.content_type.as_str()
    } else if stored.meta.content_type == "text/html" {
        "text/plain; charset=utf-8"
    } else {
        stored.meta.content_type.as_str()
    };
    let content_type = HeaderValue::from_str(served_content_type)
        .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream"));
    headers.insert(header::CONTENT_TYPE, content_type);
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("sandbox; default-src 'none'"),
    );
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=31536000, immutable"),
    );
    if let Ok(orig_ct) = HeaderValue::from_str(&stored.meta.content_type) {
        headers.insert(
            axum::http::HeaderName::from_static("x-bridge-original-content-type"),
            orig_ct,
        );
    }

    let safe_name = stored.meta.filename.replace(['"', '\\', '\r', '\n'], "_");
    let disp = if stored.meta.is_image {
        format!("inline; filename=\"{safe_name}\"")
    } else {
        format!("attachment; filename=\"{safe_name}\"")
    };
    if let Ok(val) = HeaderValue::from_str(&disp) {
        headers.insert(header::CONTENT_DISPOSITION, val);
    }

    Ok(resp.into_response())
}

#[derive(Debug, Deserialize)]
pub struct UpdateAttachmentRequest {
    pub archived: bool,
}

/// `PATCH /api/attachments/{id}` — archives (`archived = true`) or restores (`archived = false`)
/// an attachment in the project file explorer.
pub async fn update_attachment(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
    Json(body): Json<UpdateAttachmentRequest>,
) -> ApiResult<Json<AttachmentMeta>> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;

    let meta = state
        .store
        .set_attachment_archived(&id, body.archived)
        .await?;
    Ok(Json(meta))
}

/// `DELETE /api/attachments/{id}` — permanently removes an attachment (admin or original uploader).
pub async fn delete_attachment(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;

    let existing = state.store.get_attachment(&id).await?;
    let is_owner = existing
        .meta
        .uploader_id
        .eq_ignore_ascii_case(&caller.agent_id);
    if caller.role != bridge_core::AgentRole::Admin && !is_owner {
        return Err(ApiError(bridge_core::BridgeError::Forbidden));
    }

    state.store.delete_attachment(&id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::decode_base64_payload;

    #[test]
    fn decodes_standard_and_data_uri_base64() {
        let (mime, bytes) = decode_base64_payload("SGVsbG8gQnJpZGdlIQ==", 1024).unwrap();
        assert_eq!(mime, None);
        assert_eq!(bytes, b"Hello Bridge!");

        let (mime2, bytes2) =
            decode_base64_payload("data:image/png;base64,iVBORw0K", 1024).unwrap();
        assert_eq!(mime2.as_deref(), Some("image/png"));
        assert_eq!(bytes2, [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A]);
    }

    #[test]
    fn rejects_invalid_and_oversized_base64() {
        assert!(decode_base64_payload("", 1024).is_err());
        assert!(decode_base64_payload("not*valid", 1024).is_err());
        assert!(decode_base64_payload("SGVsbG8gQnJpZGdlIQ==", 4).is_err());
    }
}
