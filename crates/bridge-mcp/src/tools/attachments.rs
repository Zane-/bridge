//! MCP tool handler for uploading file, image, and sandboxed HTML mockup attachments.

use bridge_core::{BridgeError, BridgeResult, CreateAttachment, MAX_ATTACHMENT_BYTES};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::state::{McpCaller, McpState};
use crate::tools::{parse_args, require_non_empty};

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
