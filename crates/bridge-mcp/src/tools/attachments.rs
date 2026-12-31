//! MCP tool handlers for uploading, reading, and listing project file & image attachments.

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

use bridge_core::{
    BridgeError, BridgeResult, CreateAttachment, DispatchRun, DispatchRunFilter, DispatchRunState,
    FileKind, MAX_ATTACHMENT_BYTES, PermissionProfile, ProjectFilesQuery, StoredAttachment,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::protocol::ToolCallResult;
use crate::state::{McpCaller, McpState};
use crate::tools::{parse_args, require_non_empty};

pub(super) fn clean_opt(value: Option<String>) -> Option<String> {
    value
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Default character window returned by `bridge_attachment_read` for text attachments.
const DEFAULT_READ_MAX_CHARS: usize = 65_536;
/// Hard ceiling on characters returned in a single `bridge_attachment_read` call.
const MAX_READ_CHARS: usize = 262_144;
/// Default raw byte chunk returned when `include_base64: true` is passed for binary attachments.
const DEFAULT_READ_MAX_BYTES: usize = 1024 * 1024;
/// Maximum raw byte size allowed when returning an inline base64 image or binary chunk over MCP.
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
    #[serde(default)]
    filename: Option<String>,
    #[serde(default)]
    content_type: Option<String>,
    #[serde(default)]
    text_content: Option<String>,
    #[serde(default)]
    data_base64: Option<String>,
    #[serde(default)]
    file_path: Option<String>,
    #[serde(default)]
    branch: Option<String>,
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

pub(super) fn decode_base64(raw: &str, max_bytes: usize) -> BridgeResult<Vec<u8>> {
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
    let explicit_filename = clean_opt(args.filename);
    let file_path = clean_opt(args.file_path);

    let (data, inferred_filename) = match (args.text_content, args.data_base64, file_path) {
        (Some(text), None, None) => {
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
            (bytes, None)
        }
        (None, Some(b64), None) => (decode_base64(&b64, MAX_ATTACHMENT_BYTES)?, None),
        (None, None, Some(path)) => {
            crate::tools::local_files::read_local_upload_file(
                state,
                caller,
                Some(&project_slug),
                args.branch.as_deref(),
                &path,
                MAX_ATTACHMENT_BYTES,
            )
            .await?
        }
        (None, None, None) => {
            return Err(BridgeError::InvalidInput(
                "provide one of 'text_content' (UTF-8), 'data_base64' (binary), or 'file_path' (local workspace file)".to_string(),
            ));
        }
        _ => {
            return Err(BridgeError::InvalidInput(
                "provide only one of 'text_content', 'data_base64', or 'file_path'".to_string(),
            ));
        }
    };

    let filename = explicit_filename
        .or(inferred_filename)
        .ok_or_else(|| BridgeError::InvalidInput("'filename' must not be empty".to_string()))?;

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
    #[serde(default)]
    offset_bytes: Option<usize>,
    #[serde(default)]
    max_bytes: Option<usize>,
    #[serde(default)]
    stage_to_workspace: Option<bool>,
    #[serde(default)]
    branch: Option<String>,
}

fn sanitize_staged_leaf(filename: &str) -> String {
    let leaf = filename
        .trim()
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .trim();
    let cleaned: String = leaf
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .take(80)
        .collect();
    let trimmed = cleaned.trim_matches(['.', '_']);
    if trimmed.is_empty() {
        "attachment.bin".to_string()
    } else {
        trimmed.to_string()
    }
}

fn write_staged_file(
    dir: &Path,
    write_gitignore: bool,
    attachment_id: &str,
    filename: &str,
    data: &[u8],
) -> BridgeResult<PathBuf> {
    fs::create_dir_all(dir)
        .map_err(|err| BridgeError::Storage(format!("create staged attachment dir: {err}")))?;
    #[cfg(unix)]
    if !write_gitignore {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    }
    if write_gitignore {
        let gitignore = dir.join(".gitignore");
        if !gitignore.exists() {
            let _ = fs::write(&gitignore, "*\n");
        }
    }

    let safe_name = format!("{attachment_id}-{}", sanitize_staged_leaf(filename));
    let final_path = dir.join(&safe_name);
    let tmp_path = dir.join(format!(".{safe_name}.tmp"));
    let mut file = File::create(&tmp_path)
        .map_err(|err| BridgeError::Storage(format!("create staged attachment file: {err}")))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = file.set_permissions(fs::Permissions::from_mode(0o600));
    }
    if let Err(err) = file.write_all(data).and_then(|()| file.sync_data()) {
        let _ = fs::remove_file(&tmp_path);
        return Err(BridgeError::Storage(format!(
            "write staged attachment file: {err}"
        )));
    }
    fs::rename(&tmp_path, &final_path).map_err(|err| {
        let _ = fs::remove_file(&tmp_path);
        BridgeError::Storage(format!("finalize staged attachment file: {err}"))
    })?;
    Ok(final_path)
}

fn is_active_run_state(state: DispatchRunState) -> bool {
    matches!(state, DispatchRunState::Claimed | DispatchRunState::Running)
}

pub(super) async fn resolve_active_worktree_run(
    state: &McpState,
    caller: &McpCaller,
    project_slug: Option<&str>,
    branch_hint: Option<&str>,
) -> BridgeResult<DispatchRun> {
    if let Some(run_id) = caller.dispatched_run_id.as_deref() {
        let run = state
            .store
            .get_dispatch_run(run_id)
            .await?
            .ok_or_else(|| BridgeError::NotFound(format!("dispatch run {run_id}")))?;
        if !run.agent_id.eq_ignore_ascii_case(&caller.agent_id) {
            return Err(BridgeError::Forbidden);
        }
        if run.permission_profile != PermissionProfile::WorktreeEdit {
            return Err(BridgeError::Forbidden);
        }
        if !is_active_run_state(run.state) {
            return Err(BridgeError::Conflict(format!(
                "dispatch run {run_id} is not active"
            )));
        }
        return Ok(run);
    }

    // Drivers with static MCP server configs (without per-run headers) resolve their active
    // worktree_edit run by agent + project, optionally disambiguated by current git branch.
    let mut active: Vec<DispatchRun> = if let Some(slug) = project_slug {
        state
            .store
            .query_dispatch_runs(DispatchRunFilter {
                agent_id: Some(caller.agent_id.clone()),
                project_slug: Some(slug.to_string()),
                limit: Some(20),
                ..DispatchRunFilter::default()
            })
            .await?
            .into_iter()
            .filter(|r| {
                is_active_run_state(r.state)
                    && r.permission_profile == PermissionProfile::WorktreeEdit
            })
            .collect()
    } else {
        Vec::new()
    };

    if active.is_empty() && caller.held_to.is_none() {
        active = state
            .store
            .query_dispatch_runs(DispatchRunFilter {
                agent_id: Some(caller.agent_id.clone()),
                limit: Some(20),
                ..DispatchRunFilter::default()
            })
            .await?
            .into_iter()
            .filter(|r| {
                is_active_run_state(r.state)
                    && r.permission_profile == PermissionProfile::WorktreeEdit
            })
            .collect();
    }

    if let Some(hint) = branch_hint.map(str::trim).filter(|s| !s.is_empty()) {
        active.retain(|r| r.worktree_branch.as_deref() == Some(hint));
    }

    match active.len() {
        0 => Err(BridgeError::NotFound(format!(
            "active worktree_edit dispatch run for '{}'",
            caller.agent_id
        ))),
        1 => Ok(active.remove(0)),
        _ => {
            let branches: Vec<&str> = active
                .iter()
                .filter_map(|r| r.worktree_branch.as_deref())
                .collect();
            Err(BridgeError::InvalidInput(format!(
                "multiple active worktree_edit sessions found for '{}'; pass branch=<your current git branch> (active: {})",
                caller.agent_id,
                branches.join(", ")
            )))
        }
    }
}

async fn resolve_stage_dir(
    state: &McpState,
    caller: &McpCaller,
    project_slug: &str,
    branch_hint: Option<&str>,
) -> BridgeResult<(PathBuf, bool)> {
    if caller.member.is_some() {
        return Err(BridgeError::Forbidden);
    }
    if caller.dispatched {
        if caller.dispatched_profile != Some(PermissionProfile::WorktreeEdit) {
            return Err(BridgeError::InvalidInput(
                "stage_to_workspace requires a worktree_edit dispatched session (read_review_reply sessions cannot write into shared checkouts); use include_base64=true with offset_bytes/max_bytes instead"
                    .to_string(),
            ));
        }
        let run =
            resolve_active_worktree_run(state, caller, Some(project_slug), branch_hint).await?;
        let route = state
            .store
            .get_session_route(&run.route_id)
            .await?
            .ok_or_else(|| BridgeError::NotFound(format!("session route {}", run.route_id)))?;
        let cwd = route.cwd.trim();
        let cwd_path = PathBuf::from(cwd);
        if cwd.is_empty() || !cwd_path.is_dir() {
            return Err(BridgeError::InvalidInput(
                "dispatched session has no active local workspace directory".to_string(),
            ));
        }
        return Ok((cwd_path.join(".bridge-attachments"), true));
    }

    let cache_dir = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map_or_else(
            || std::env::temp_dir().join("bridge-attachments"),
            |home| PathBuf::from(home).join(".cache/bridge/attachments"),
        );
    Ok((cache_dir, false))
}

async fn handle_stage_to_workspace(
    state: &McpState,
    caller: &McpCaller,
    stored: StoredAttachment,
    branch_hint: Option<&str>,
) -> BridgeResult<ToolCallResult> {
    let (stage_dir, write_gitignore) =
        resolve_stage_dir(state, caller, &stored.meta.project_slug, branch_hint).await?;
    let id = stored.meta.id.clone();
    let filename = stored.meta.filename.clone();
    let size_bytes = stored.data.len();
    let data = stored.data;
    let staged_path = tokio::task::spawn_blocking(move || {
        write_staged_file(&stage_dir, write_gitignore, &id, &filename, &data)
    })
    .await
    .map_err(|err| BridgeError::Storage(format!("join attachment stager: {err}")))??;

    Ok(ToolCallResult::ok_json(&json!({
        "attachment": stored.meta,
        "encoding": "staged",
        "staged_path": staged_path.to_string_lossy(),
        "size_bytes": size_bytes,
        "note": "Staged read-ready copy on local disk (gitignored). Pass staged_path directly to local scripts/tools and do not commit it.",
    })))
}

pub(super) async fn handle_attachment_read(
    state: &McpState,
    caller: &McpCaller,
    raw_args: Value,
) -> BridgeResult<ToolCallResult> {
    let args: AttachmentReadArgs = parse_args(raw_args)?;
    let id = require_non_empty(
        "attachment_id",
        normalize_attachment_id(&args.attachment_id),
    )?;
    let stored = state.store.get_attachment(&id).await?;
    if stored.meta.includes_private_activity
        && !caller.can_see_private_activity(&stored.meta.project_slug)
    {
        return Err(BridgeError::Forbidden);
    }

    if args.stage_to_workspace == Some(true) {
        return handle_stage_to_workspace(state, caller, stored, args.branch.as_deref()).await;
    }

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
                "Image is {} bytes (exceeds {MAX_INLINE_BASE64_BYTES}-byte inline MCP image limit). Pass stage_to_workspace=true in a hub-local or worktree_edit session to stage it on disk.",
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
        let total_bytes = stored.data.len();
        let offset = args.offset_bytes.unwrap_or(0).min(total_bytes);
        let max_bytes = args
            .max_bytes
            .unwrap_or(DEFAULT_READ_MAX_BYTES)
            .clamp(1, MAX_INLINE_BASE64_BYTES);
        let end = offset.saturating_add(max_bytes).min(total_bytes);
        let slice = &stored.data[offset..end];
        let returned_bytes = slice.len();
        let truncated = end < total_bytes;
        return Ok(ToolCallResult::ok_json(&json!({
            "attachment": stored.meta,
            "encoding": "base64",
            "data_base64": encode_base64(slice),
            "offset_bytes": offset,
            "returned_bytes": returned_bytes,
            "total_bytes": total_bytes,
            "truncated": truncated,
            "next_offset_bytes": truncated.then_some(end),
        })));
    }

    Ok(ToolCallResult::ok_json(&json!({
        "attachment": stored.meta,
        "encoding": "binary",
        "note": format!(
            "Binary attachment ({}, {} bytes). Pass stage_to_workspace=true (recommended for hub-local or worktree_edit sessions) to get a gitignored local file path, or include_base64=true with offset_bytes/max_bytes (up to {} bytes per call) to read raw base64 chunks.",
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
    let include_private_activity = caller.can_see_private_activity(&project.slug);

    let response = state
        .store
        .list_project_files(ProjectFilesQuery {
            project_slug: project.slug,
            channel: clean_opt(args.channel),
            q: clean_opt(args.q),
            kind: args.kind,
            limit: args.limit,
            offset: args.offset.unwrap_or(0),
            same_project_only: true,
            archived: args.archived.unwrap_or(false),
            include_private_activity,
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
