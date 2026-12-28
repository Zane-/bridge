//! MCP tool handlers for uploading, reading, and listing project file & image attachments.

use bridge_core::{
    BridgeError, BridgeResult, CreateAttachment, FileKind, MAX_ATTACHMENT_BYTES, ProjectFilesQuery,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::protocol::ToolCallResult;
use crate::state::{McpCaller, McpState};
use crate::tools::{parse_args, require_non_empty};

fn clean_opt(value: Option<String>) -> Option<String> {
    value
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Default character window returned by `bridge_attachment_read` for text attachments.
const DEFAULT_READ_MAX_CHARS: usize = 65_536;
/// Hard ceiling on characters returned in a single `bridge_attachment_read` call.
const MAX_READ_CHARS: usize = 262_144;
/// Maximum raw byte size allowed when returning an inline base64 image or binary payload over MCP.
const MAX_INLINE_BASE64_BYTES: usize = 4 * 1024 * 1024;
const B64_ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Normalizes an attachment identifier or `/api/attachments/<id>` URL to its bare attachment ID.
#[must_use]
pub(super) fn normalize_attachment_id(raw: &str) -> &str {
    let trimmed = raw.trim();
    let without_query = trimmed.split(['?', '#']).next().unwrap_or(trimmed).trim();
    if let Some((_, tail)) = without_query.rsplit_once("/api/attachments/") {
        tail.trim_matches('/')
    } else if let Some(tail) = without_query.strip_prefix("api/attachments/") {
        tail.trim_matches('/')
    } else {
        without_query
    }
}

/// Encodes raw bytes using standard RFC 4648 base64.
#[must_use]
fn encode_base64(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0];
        let b1 = chunk.get(1).copied().unwrap_or(0);
        let b2 = chunk.get(2).copied().unwrap_or(0);
        out.push(B64_ALPHABET[(b0 >> 2) as usize] as char);
        out.push(B64_ALPHABET[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
        if chunk.len() > 1 {
            out.push(B64_ALPHABET[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(B64_ALPHABET[(b2 & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn is_text_content_type(content_type: &str) -> bool {
    let ct = content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    ct.starts_with("text/")
        || matches!(
            ct.as_str(),
            "application/json"
                | "application/xml"
                | "application/xhtml+xml"
                | "application/javascript"
                | "application/typescript"
                | "application/toml"
                | "application/yaml"
                | "application/x-yaml"
                | "image/svg+xml"
        )
}

#[derive(Debug, Deserialize)]
struct AttachmentUploadArgs {
    #[serde(alias = "project")]
    project_slug: String,
    filename: String,
    #[serde(default)]
    content_type: Option<String>,
    #[serde(default)]
    text_content: Option<String>,
    #[serde(default)]
    data_base64: Option<String>,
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

fn decode_base64(raw: &str, max_bytes: usize) -> BridgeResult<Vec<u8>> {
    let trimmed = raw.trim();
    let b64_part = trimmed
        .strip_prefix("data:")
        .and_then(|rest| rest.split_once(',').map(|(_, payload)| payload))
        .unwrap_or(trimmed);
    let clean: Vec<u8> = b64_part
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    if clean.is_empty() {
        return Err(BridgeError::InvalidInput(
            "data_base64 must not be empty".to_string(),
        ));
    }
    let estimated = (clean.len() / 4) * 3 + 3;
    if estimated > max_bytes + 3 {
        return Err(BridgeError::InvalidInput(format!(
            "attachment exceeds maximum size of {max_bytes} bytes"
        )));
    }
    let mut out = Vec::with_capacity(estimated);
    let mut chunk = [0u8; 4];
    let mut len = 0usize;
    let mut pad = 0usize;

    for &b in &clean {
        if b == b'=' {
            pad += 1;
            if pad > 2 {
                return Err(BridgeError::InvalidInput(
                    "invalid base64 padding".to_string(),
                ));
            }
            chunk[len] = 0;
            len += 1;
        } else {
            if pad > 0 {
                return Err(BridgeError::InvalidInput(
                    "unexpected base64 character after padding".to_string(),
                ));
            }
            let Some(val) = decode_b64_char(b) else {
                return Err(BridgeError::InvalidInput(
                    "invalid base64 character".to_string(),
                ));
            };
            chunk[len] = val;
            len += 1;
        }
        if len == 4 {
            out.push((chunk[0] << 2) | (chunk[1] >> 4));
            if pad < 2 {
                out.push((chunk[1] << 4) | (chunk[2] >> 2));
            }
            if pad == 0 {
                out.push((chunk[2] << 6) | chunk[3]);
            }
            if out.len() > max_bytes {
                return Err(BridgeError::InvalidInput(format!(
                    "attachment exceeds maximum size of {max_bytes} bytes"
                )));
            }
            len = 0;
        }
    }
    match len {
        0 => {}
        2 if pad == 0 => out.push((chunk[0] << 2) | (chunk[1] >> 4)),
        3 if pad == 0 => {
            out.push((chunk[0] << 2) | (chunk[1] >> 4));
            out.push((chunk[1] << 4) | (chunk[2] >> 2));
        }
        _ => {
            return Err(BridgeError::InvalidInput(
                "truncated base64 payload".to_string(),
            ));
        }
    }
    if out.is_empty() {
        return Err(BridgeError::InvalidInput(
            "attachment data must not be empty".to_string(),
        ));
    }
    Ok(out)
}

pub(super) async fn handle_attachment_upload(
    state: &McpState,
    caller: &McpCaller,
    raw_args: Value,
) -> BridgeResult<Value> {
    let args: AttachmentUploadArgs = parse_args(raw_args)?;
    let project_slug = require_non_empty("project_slug", &args.project_slug)?;
    let filename = require_non_empty("filename", &args.filename)?;

    let data = match (args.text_content, args.data_base64) {
        (Some(text), None) => {
            if text.is_empty() {
                return Err(BridgeError::InvalidInput(
                    "text_content must not be empty".to_string(),
                ));
            }
            let bytes = text.into_bytes();
            if bytes.len() > MAX_ATTACHMENT_BYTES {
                return Err(BridgeError::InvalidInput(format!(
                    "attachment exceeds maximum size of {MAX_ATTACHMENT_BYTES} bytes"
                )));
            }
            bytes
        }
        (None, Some(b64)) => decode_base64(&b64, MAX_ATTACHMENT_BYTES)?,
        (Some(_), Some(_)) => {
            return Err(BridgeError::InvalidInput(
                "provide either 'text_content' or 'data_base64', not both".to_string(),
            ));
        }
        (None, None) => {
            return Err(BridgeError::InvalidInput(
                "provide either 'text_content' (UTF-8) or 'data_base64' (binary)".to_string(),
            ));
        }
    };

    let meta = state
        .store
        .create_attachment(CreateAttachment {
            project_slug,
            uploader_id: caller.agent_id.clone(),
            filename,
            content_type: args.content_type.unwrap_or_default(),
            data,
        })
        .await?;

    let markdown_link = if meta.is_image {
        format!("![{}]({})", meta.filename, meta.url)
    } else {
        format!("[{}]({})", meta.filename, meta.url)
    };

    Ok(json!({
        "attachment": meta,
        "markdown": markdown_link,
    }))
}

#[derive(Debug, Deserialize)]
struct AttachmentReadArgs {
    #[serde(alias = "id", alias = "url")]
    attachment_id: String,
    #[serde(default)]
    offset_chars: Option<usize>,
    #[serde(default)]
    max_chars: Option<usize>,
    #[serde(default)]
    include_base64: Option<bool>,
}

pub(super) async fn handle_attachment_read(
    state: &McpState,
    raw_args: Value,
) -> BridgeResult<ToolCallResult> {
    let args: AttachmentReadArgs = parse_args(raw_args)?;
    let id = require_non_empty(
        "attachment_id",
        normalize_attachment_id(&args.attachment_id),
    )?;
    let stored = state.store.get_attachment(&id).await?;

    if stored.meta.is_image {
        if stored.data.len() <= MAX_INLINE_BASE64_BYTES {
            let b64 = encode_base64(&stored.data);
            let meta_payload = json!({
                "attachment": stored.meta,
                "encoding": "image",
                "note": "Image attached as an MCP image content block.",
            });
            return Ok(ToolCallResult::ok_json_with_image(
                &meta_payload,
                b64,
                stored.meta.content_type,
            ));
        }
        return Ok(ToolCallResult::ok_json(&json!({
            "attachment": stored.meta,
            "encoding": "image_too_large",
            "note": format!(
                "Image is {} bytes (exceeds {MAX_INLINE_BASE64_BYTES}-byte inline MCP image limit).",
                stored.data.len()
            ),
        })));
    }

    let wants_text = is_text_content_type(&stored.meta.content_type)
        || (stored.meta.content_type == "application/octet-stream"
            && std::str::from_utf8(&stored.data).is_ok());

    if wants_text && let Ok(full_text) = std::str::from_utf8(&stored.data) {
        let offset = args.offset_chars.unwrap_or(0);
        let max_chars = args
            .max_chars
            .unwrap_or(DEFAULT_READ_MAX_CHARS)
            .clamp(1, MAX_READ_CHARS);
        let total_chars = full_text.chars().count();
        let slice: String = full_text.chars().skip(offset).take(max_chars).collect();
        let returned_chars = slice.chars().count();
        let next_offset = offset.saturating_add(returned_chars);
        let truncated = next_offset < total_chars;

        return Ok(ToolCallResult::ok_json(&json!({
            "attachment": stored.meta,
            "encoding": "utf-8",
            "content": slice,
            "offset_chars": offset,
            "returned_chars": returned_chars,
            "total_chars": total_chars,
            "truncated": truncated,
            "next_offset_chars": truncated.then_some(next_offset),
        })));
    }

    if args.include_base64 == Some(true) {
        if stored.data.len() > MAX_INLINE_BASE64_BYTES {
            return Err(BridgeError::InvalidInput(format!(
                "binary attachment is {} bytes, exceeding the {MAX_INLINE_BASE64_BYTES}-byte inline base64 limit",
                stored.data.len()
            )));
        }
        return Ok(ToolCallResult::ok_json(&json!({
            "attachment": stored.meta,
            "encoding": "base64",
            "data_base64": encode_base64(&stored.data),
        })));
    }

    Ok(ToolCallResult::ok_json(&json!({
        "attachment": stored.meta,
        "encoding": "binary",
        "note": format!(
            "Binary attachment ({}, {} bytes). Pass include_base64=true (up to {} bytes) to retrieve raw base64 bytes.",
            stored.meta.content_type,
            stored.data.len(),
            MAX_INLINE_BASE64_BYTES
        ),
    })))
}

#[derive(Debug, Deserialize)]
struct FileListArgs {
    #[serde(alias = "project")]
    project_slug: String,
    #[serde(default)]
    channel: Option<String>,
    #[serde(default)]
    q: Option<String>,
    #[serde(default)]
    kind: Option<FileKind>,
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    offset: Option<usize>,
    #[serde(default)]
    archived: Option<bool>,
}

pub(super) async fn handle_file_list(
    state: &McpState,
    caller: &McpCaller,
    raw_args: Value,
) -> BridgeResult<Value> {
    let args: FileListArgs = parse_args(raw_args)?;
    let clean_slug = require_non_empty("project_slug", &args.project_slug)?.to_ascii_lowercase();
    let project = state
        .store
        .get_project(&clean_slug)
        .await?
        .ok_or_else(|| BridgeError::NotFound(format!("project '{clean_slug}'")))?;

    let response = state
        .store
        .list_project_files(ProjectFilesQuery {
            project_slug: project.slug,
            channel: clean_opt(args.channel),
            q: clean_opt(args.q),
            kind: args.kind,
            limit: args.limit,
            offset: args.offset.unwrap_or(0),
            same_project_only: caller.member.is_some(),
            archived: args.archived.unwrap_or(false),
        })
        .await?;
    serde_json::to_value(response)
        .map_err(|err| BridgeError::Storage(format!("serialize project files: {err}")))
}

#[cfg(test)]
mod tests {
    use super::{decode_base64, encode_base64, normalize_attachment_id};

    #[test]
    fn normalizes_uuid_and_attachment_url_paths() {
        assert_eq!(
            normalize_attachment_id("79a4709f-e430-49b8-841a-7ccf9387a2ff"),
            "79a4709f-e430-49b8-841a-7ccf9387a2ff"
        );
        assert_eq!(
            normalize_attachment_id("/api/attachments/79a4709f-e430-49b8-841a-7ccf9387a2ff"),
            "79a4709f-e430-49b8-841a-7ccf9387a2ff"
        );
        assert_eq!(
            normalize_attachment_id(
                "https://hub.ts.net/api/attachments/79a4709f-e430-49b8-841a-7ccf9387a2ff?download=1"
            ),
            "79a4709f-e430-49b8-841a-7ccf9387a2ff"
        );
    }

    #[test]
    fn base64_roundtrips_all_padding_lengths() {
        for sample in [b"a".as_slice(), b"ab", b"abc", b"Hello Bridge!"] {
            let encoded = encode_base64(sample);
            let decoded = decode_base64(&encoded, 1024).expect("decode");
            assert_eq!(decoded, sample);
        }
    }
}
