//! Admin-only REST endpoints for inspecting, validating, and live-reloading `dispatch.toml`.
//!
//! Security boundary:
//! - Every endpoint requires [`require_admin`]; agents (`AgentRole::Agent`) receive `403 Forbidden`.
//! - Writes are capped at 128 KiB, schema-validated via [`DispatchConfig::from_toml_str`],
//!   token-verified when `enabled = true`, serialized behind an in-process mutex for the
//!   optimistic SHA-256 check, write, and reload sequence, backed up to `<path>.bak`, and
//!   atomically renamed from a per-request `0600` temp file on Unix.
//! - Token file contents are never read back into any API response or error payload.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use axum::Json;
use axum::extract::{Extension, State};
use bridge_core::{AgentDispatchSettings, BridgeError};
use bridge_dispatch::{
    AgentDispatchConfig, ConfigError, DispatchConfig, starter_config_toml, validate_token_files,
};
use bridge_mcp::McpCaller;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;
use tracing::info;

use crate::auth::require_admin;
use crate::cli::default_dispatch_config_path;
use crate::cli::serve::seed_dispatch_agent_settings;
use crate::error::{ApiError, ApiResult};
use crate::routes::extract_caller;
use crate::state::AppState;

const MAX_DISPATCH_TOML_BYTES: usize = 128 * 1024;

/// Serializes read-check-write-reload updates to `dispatch.toml` within this hub process.
static DISPATCH_CONFIG_SAVE_LOCK: Mutex<()> = Mutex::const_new(());

/// Parsed per-project summary returned alongside TOML validation results.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DispatchConfigProjectSummary {
    pub slug: String,
    pub enabled: bool,
    pub cwd: String,
    pub allow_agent_worktree_edit: bool,
    pub allow_approval_gated_merge: bool,
    pub lead_agent: Option<String>,
}

/// Parsed per-agent summary returned alongside TOML validation results.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DispatchConfigAgentSummary {
    pub agent_id: String,
    pub display_name: Option<String>,
    pub runtime: String,
    pub enabled: bool,
    pub permission_profile: String,
    pub model: Option<String>,
    pub allowed_projects: Vec<String>,
    pub max_concurrent: usize,
    pub daily_turn_cap: u64,
    pub turn_timeout_secs: u64,
    pub rotate_after_turns: i64,
    pub rotate_after_idle_secs: u64,
    pub max_agent_bounces: i64,
    pub custom_allowed_tools_count: usize,
    pub extra_args_count: usize,
}

/// High-level summary of a parsed `dispatch.toml`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DispatchConfigSummary {
    pub enabled: bool,
    pub hub_url: String,
    pub poll_interval_secs: u64,
    pub waiter_grace_secs: u64,
    pub projects: Vec<DispatchConfigProjectSummary>,
    pub agents: Vec<DispatchConfigAgentSummary>,
}

/// Validation outcome for a candidate `dispatch.toml` document.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DispatchConfigValidation {
    pub valid: bool,
    pub error: Option<String>,
    pub line: Option<usize>,
    pub column: Option<usize>,
    pub warnings: Vec<String>,
    pub summary: Option<DispatchConfigSummary>,
}

/// Response body for `GET /api/dispatch/config`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DispatchConfigDocumentResponse {
    pub path: String,
    pub exists: bool,
    pub content: String,
    pub sha256: String,
    pub dispatcher_active: bool,
    pub starter_template: String,
    pub validation: DispatchConfigValidation,
}

/// Request body for `POST /api/dispatch/config/validate`.
#[derive(Debug, Deserialize)]
pub struct ValidateDispatchConfigRequest {
    pub content: String,
}

/// Request body for `PUT /api/dispatch/config`.
#[derive(Debug, Deserialize)]
pub struct SaveDispatchConfigRequest {
    pub content: String,
    #[serde(default)]
    pub expected_sha256: Option<String>,
    #[serde(default)]
    pub force: bool,
}

/// Response body for `PUT /api/dispatch/config`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SaveDispatchConfigResponse {
    pub path: String,
    pub content: String,
    pub sha256: String,
    pub dispatcher_active: bool,
    pub reloaded: bool,
    pub restart_required: bool,
    pub reload_note: String,
    pub validation: DispatchConfigValidation,
}

/// `GET /api/dispatch/config` (admin only)
pub async fn get_dispatch_config(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
) -> ApiResult<Json<DispatchConfigDocumentResponse>> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;

    let path = resolve_config_path(&state);
    let starter = starter_config_toml();
    let (exists, content) = read_or_starter(&path, &starter)?;
    let sha256 = sha256_hex(&content);
    let validation = inspect_toml(&content);

    Ok(Json(DispatchConfigDocumentResponse {
        path: path.display().to_string(),
        exists,
        content,
        sha256,
        dispatcher_active: state.dispatch_baseline.reloader().is_some(),
        starter_template: starter,
        validation,
    }))
}

/// `POST /api/dispatch/config/validate` (admin only)
pub async fn validate_dispatch_config(
    caller_ext: Option<Extension<McpCaller>>,
    Json(body): Json<ValidateDispatchConfigRequest>,
) -> ApiResult<Json<DispatchConfigValidation>> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    check_size_limit(&body.content)?;
    Ok(Json(inspect_toml(&body.content)))
}

/// `PUT /api/dispatch/config` (admin only)
pub async fn save_dispatch_config(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Json(body): Json<SaveDispatchConfigRequest>,
) -> ApiResult<Json<SaveDispatchConfigResponse>> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    check_size_limit(&body.content)?;

    let _save_guard = DISPATCH_CONFIG_SAVE_LOCK.lock().await;

    let path = resolve_config_path(&state);
    let starter = starter_config_toml();
    let (existed, current_disk) = read_or_starter(&path, &starter)?;
    let current_sha = sha256_hex(&current_disk);

    if !body.force
        && let Some(expected) = body
            .expected_sha256
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        && existed
        && !expected.eq_ignore_ascii_case(&current_sha)
    {
        return Err(BridgeError::Conflict(
            "dispatch.toml changed on disk since you loaded it; reload or confirm overwrite"
                .to_string(),
        )
        .into());
    }

    let parsed = DispatchConfig::from_toml_str(&body.content).map_err(|err| {
        ApiError(BridgeError::InvalidInput(format_config_error(
            &body.content,
            &err,
        )))
    })?;

    if parsed.enabled {
        validate_token_files(&parsed).map_err(|err| {
            ApiError(BridgeError::InvalidInput(format!(
                "token configuration check failed: {err}"
            )))
        })?;
    }

    let prev_parsed = DispatchConfig::from_toml_str(&current_disk).ok();

    let normalized = normalize_trailing_newline(&body.content);
    write_toml_atomically(&path, &normalized)?;

    state.dispatch_baseline.apply_dispatch_config(&parsed);
    seed_dispatch_agent_settings(&state.store, &parsed.agents).await;
    sync_changed_agent_allowed_projects(
        &state.store,
        prev_parsed.as_ref(),
        &parsed,
        &caller.agent_id,
    )
    .await;

    let (reloaded, restart_required, reload_note) = apply_live_reload(&state, &parsed);
    let sha256 = sha256_hex(&normalized);
    let validation = inspect_toml(&normalized);
    Ok(Json(SaveDispatchConfigResponse {
        path: path.display().to_string(),
        content: normalized,
        sha256,
        dispatcher_active: state.dispatch_baseline.reloader().is_some(),
        reloaded,
        restart_required,
        reload_note,
        validation,
    }))
}

/// Result of automatically enrolling a newly created project in `dispatch.toml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DispatchEnrollOutcome {
    /// Added `[projects.<slug>]` and/or updated agents' `allowed_projects` and reloaded live.
    Enrolled,
    /// Project and every configured agent already included `<slug>`.
    AlreadyConfigured,
    /// No configured `dispatch.toml` file exists on this hub (nothing to touch).
    Skipped,
}

/// Picks a local checkout directory for a newly created project from its `codepaths` (ignoring URLs)
/// or an already-existing `~/Projects/<slug>` folder on disk.
pub(crate) fn resolve_local_checkout_dir(slug: &str, codepaths: &[String]) -> Option<PathBuf> {
    for raw in codepaths {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with("http://") || trimmed.starts_with("https://") {
            continue;
        }
        let expanded = DispatchConfig::expand_tilde(Path::new(trimmed));
        if expanded.is_dir() {
            return Some(expanded);
        }
    }
    let home = std::env::var_os("HOME").filter(|h| !h.is_empty())?;
    let candidate = PathBuf::from(home).join("Projects").join(slug);
    candidate.is_dir().then_some(candidate)
}

/// Enrolls a newly created project into the Hub's configured `dispatch.toml` (when one exists)
/// and hot-reloads the live dispatcher without interrupting in-flight turns.
///
/// Requires an explicit `config_path` on `dispatch_baseline` (set by `bridge serve`) so hermetic
/// tests without a configured `dispatch.toml` never touch the operator's live config file.
pub(crate) async fn enroll_new_project_in_dispatch(
    state: &AppState,
    slug: &str,
    cwd: &Path,
) -> Result<DispatchEnrollOutcome, String> {
    let Some(path) = state.dispatch_baseline.config_path() else {
        return Ok(DispatchEnrollOutcome::Skipped);
    };
    let _save_guard = DISPATCH_CONFIG_SAVE_LOCK.lock().await;
    if !path.exists() {
        return Ok(DispatchEnrollOutcome::Skipped);
    }
    let current = std::fs::read_to_string(&path)
        .map_err(|err| format!("failed to read '{}': {err}", path.display()))?;
    let Some(updated) = patch_toml_enroll_project(&current, slug, cwd)? else {
        if let Ok(parsed) = DispatchConfig::from_toml_str(&current) {
            sync_agent_allowed_projects_for_slug(
                &state.store,
                &parsed.agents,
                slug,
                "dispatch.toml",
            )
            .await;
        }
        return Ok(DispatchEnrollOutcome::AlreadyConfigured);
    };
    let parsed = DispatchConfig::from_toml_str(&updated)
        .map_err(|err| format_config_error(&updated, &err))?;
    if parsed.enabled {
        validate_token_files(&parsed)
            .map_err(|err| format!("token configuration check failed: {err}"))?;
    }
    write_toml_atomically(&path, &updated).map_err(|err| err.0.to_string())?;
    state.dispatch_baseline.apply_dispatch_config(&parsed);
    seed_dispatch_agent_settings(&state.store, &parsed.agents).await;
    sync_agent_allowed_projects_for_slug(&state.store, &parsed.agents, slug, "dispatch.toml").await;
    let (_reloaded, _restart_required, reload_note) = apply_live_reload(state, &parsed);
    info!(
        slug = %slug,
        cwd = %cwd.display(),
        reload_note = %reload_note,
        "enrolled new project in dispatch config"
    );
    Ok(DispatchEnrollOutcome::Enrolled)
}

fn normalized_project_set(projects: &[String]) -> BTreeSet<String> {
    projects
        .iter()
        .map(|p| p.trim().to_ascii_lowercase())
        .filter(|p| !p.is_empty())
        .collect()
}

/// Ensures existing `dispatch_agent_settings` DB rows include `slug` whenever the agent's
/// `dispatch.toml` entry allows `slug`, preventing stale DB snapshots from shadowing enrollment.
async fn sync_agent_allowed_projects_for_slug(
    store: &std::sync::Arc<dyn bridge_core::BridgeStore>,
    agents: &[AgentDispatchConfig],
    slug: &str,
    actor: &str,
) {
    let Ok(existing) = store.list_agent_dispatch_settings().await else {
        return;
    };
    let slug_lower = slug.trim().to_ascii_lowercase();
    if slug_lower.is_empty() {
        return;
    }
    for agent in agents {
        if !agent.allows_project(&slug_lower) {
            continue;
        }
        let Some(row) = existing
            .iter()
            .find(|r| r.agent_id.eq_ignore_ascii_case(&agent.agent_id))
        else {
            continue;
        };
        let Some(mut projects) = row.allowed_projects.clone() else {
            continue;
        };
        if projects.iter().any(|p| p.eq_ignore_ascii_case(&slug_lower)) {
            continue;
        }
        projects.push(slug_lower.clone());
        let _ = store
            .upsert_agent_dispatch_settings(
                AgentDispatchSettings {
                    agent_id: row.agent_id.clone(),
                    allowed_projects: Some(projects),
                    ..Default::default()
                },
                actor,
            )
            .await;
    }
}

/// When an admin edits `allowed_projects` for an agent in `dispatch.toml`, propagates that change
/// to its `dispatch_agent_settings` DB row so stale DB overrides never shadow explicit TOML edits.
async fn sync_changed_agent_allowed_projects(
    store: &std::sync::Arc<dyn bridge_core::BridgeStore>,
    previous: Option<&DispatchConfig>,
    next: &DispatchConfig,
    actor: &str,
) {
    let Ok(existing) = store.list_agent_dispatch_settings().await else {
        return;
    };
    for agent in &next.agents {
        let Some(row) = existing
            .iter()
            .find(|r| r.agent_id.eq_ignore_ascii_case(&agent.agent_id))
        else {
            continue;
        };
        let next_set = normalized_project_set(&agent.allowed_projects);
        let prev_set = previous.and_then(|cfg| {
            cfg.agents
                .iter()
                .find(|a| a.agent_id.eq_ignore_ascii_case(&agent.agent_id))
                .map(|a| normalized_project_set(&a.allowed_projects))
        });
        if prev_set.as_ref() == Some(&next_set) {
            continue;
        }
        let _ = store
            .upsert_agent_dispatch_settings(
                AgentDispatchSettings {
                    agent_id: row.agent_id.clone(),
                    allowed_projects: Some(agent.allowed_projects.clone()),
                    ..Default::default()
                },
                actor,
            )
            .await;
    }
}

fn format_toml_project_key(slug: &str) -> String {
    if !slug.is_empty()
        && slug
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        slug.to_string()
    } else {
        toml::Value::String(slug.to_string()).to_string()
    }
}

fn bracket_delta_outside_strings(line: &str) -> i32 {
    let mut delta = 0_i32;
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    for ch in line.chars() {
        if in_double {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_double = false;
            }
            continue;
        }
        if in_single {
            if ch == '\'' {
                in_single = false;
            }
            continue;
        }
        match ch {
            '#' => break,
            '"' => in_double = true,
            '\'' => in_single = true,
            '[' => delta += 1,
            ']' => delta -= 1,
            _ => {}
        }
    }
    delta
}

fn trailing_comment_after_array(line: &str) -> Option<&str> {
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    let mut last_close = None;
    for (idx, ch) in line.char_indices() {
        if in_double {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_double = false;
            }
            continue;
        }
        if in_single {
            if ch == '\'' {
                in_single = false;
            }
            continue;
        }
        match ch {
            '#' => {
                if last_close.is_some() {
                    return Some(&line[idx..]);
                }
                return None;
            }
            '"' => in_double = true,
            '\'' => in_single = true,
            ']' => last_close = Some(idx),
            _ => {}
        }
    }
    None
}

fn is_agents_array_header(trimmed: &str) -> bool {
    if let Some(rest) = trimmed.strip_prefix("[[agents]]") {
        let rest = rest.trim();
        rest.is_empty() || rest.starts_with('#')
    } else {
        false
    }
}

fn is_allowed_projects_key(trimmed: &str) -> bool {
    trimmed
        .strip_prefix("allowed_projects")
        .is_some_and(|rest| rest.trim_start().starts_with('='))
}

fn format_allowed_projects_line(indent: &str, items: &[String], comment: Option<&str>) -> String {
    let rendered: Vec<String> = items
        .iter()
        .map(|s| toml::Value::String(s.clone()).to_string())
        .collect();
    match comment {
        Some(c) => format!("{indent}allowed_projects = [{}] {c}", rendered.join(", ")),
        None => format!("{indent}allowed_projects = [{}]", rendered.join(", ")),
    }
}

fn flush_missing_allowed_projects(out: &mut Vec<String>, slug: &str) {
    let insert_at = out
        .iter()
        .rposition(|l| !l.trim().is_empty())
        .map_or(out.len(), |idx| idx + 1);
    out.insert(
        insert_at,
        format_allowed_projects_line("", &[slug.to_string()], None),
    );
}

fn patch_agent_allowed_projects(content: &str, slug: &str) -> Result<String, String> {
    let lines: Vec<&str> = content.lines().collect();
    let mut out: Vec<String> = Vec::with_capacity(lines.len() + 8);
    let mut in_agent = false;
    let mut saw_allowed = false;
    let mut i = 0;

    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();
        if trimmed.starts_with('[') && !trimmed.starts_with('#') {
            if in_agent && !saw_allowed {
                flush_missing_allowed_projects(&mut out, slug);
            }
            in_agent = is_agents_array_header(trimmed);
            saw_allowed = false;
            out.push(line.to_string());
            i += 1;
            continue;
        }
        if in_agent && is_allowed_projects_key(trimmed) {
            let mut end = i;
            let mut depth = bracket_delta_outside_strings(line);
            while depth > 0 && end + 1 < lines.len() {
                end += 1;
                depth += bracket_delta_outside_strings(lines[end]);
            }
            let snippet = lines[i..=end].join("\n");
            let parsed_tbl: toml::Table = toml::from_str(&snippet)
                .map_err(|err| format!("failed to parse allowed_projects: {err}"))?;
            let Some(arr) = parsed_tbl
                .get("allowed_projects")
                .and_then(toml::Value::as_array)
            else {
                return Err("allowed_projects is not a TOML array".to_string());
            };
            let mut items: Vec<String> = arr
                .iter()
                .filter_map(|v| v.as_str().map(ToString::to_string))
                .collect();
            if items.iter().any(|p| p.eq_ignore_ascii_case(slug)) {
                for orig in &lines[i..=end] {
                    out.push((*orig).to_string());
                }
            } else {
                items.push(slug.to_string());
                let indent_len = line.len() - line.trim_start().len();
                let indent = &line[..indent_len];
                let comment = trailing_comment_after_array(lines[end]);
                out.push(format_allowed_projects_line(indent, &items, comment));
            }
            saw_allowed = true;
            i = end + 1;
            continue;
        }
        out.push(line.to_string());
        i += 1;
    }
    if in_agent && !saw_allowed {
        flush_missing_allowed_projects(&mut out, slug);
    }
    Ok(normalize_trailing_newline(&out.join("\n")))
}

/// Inserts `[projects.<slug>]` (if missing) and appends `<slug>` to every `[[agents]]` entry's
/// `allowed_projects`, preserving existing comments and formatting. Returns `Ok(None)` when no
/// changes are needed.
pub(crate) fn patch_toml_enroll_project(
    content: &str,
    slug: &str,
    cwd: &Path,
) -> Result<Option<String>, String> {
    let parsed =
        DispatchConfig::from_toml_str(content).map_err(|err| format_config_error(content, &err))?;
    let has_project = parsed.projects.keys().any(|k| k.eq_ignore_ascii_case(slug));
    let all_agents_allow = parsed.agents.iter().all(|a| a.allows_project(slug));
    if has_project && all_agents_allow {
        return Ok(None);
    }

    let mut updated = content.to_string();
    if !has_project {
        let key = format_toml_project_key(slug);
        let cwd_toml = toml::Value::String(cwd.to_string_lossy().into_owned()).to_string();
        let block = format!(
            "[projects.{key}]\nenabled = true\ncwd = {cwd_toml}\n\
             allow_agent_worktree_edit = true\nallow_approval_gated_merge = false\n"
        );
        let lines: Vec<&str> = updated.lines().collect();
        if let Some(agent_idx) = lines.iter().position(|l| is_agents_array_header(l.trim())) {
            let mut before = lines[..agent_idx].join("\n");
            if !before.ends_with('\n') && !before.is_empty() {
                before.push('\n');
            }
            if !before.ends_with("\n\n") && !before.is_empty() {
                before.push('\n');
            }
            let after = lines[agent_idx..].join("\n");
            updated = format!("{before}{block}\n{after}\n");
        } else {
            let trimmed = updated.trim_end();
            updated = if trimmed.is_empty() {
                block
            } else {
                format!("{trimmed}\n\n{block}")
            };
        }
    }

    if all_agents_allow {
        updated = normalize_trailing_newline(&updated);
    } else {
        updated = patch_agent_allowed_projects(&updated, slug)?;
    }

    let reparsed = DispatchConfig::from_toml_str(&updated)
        .map_err(|err| format_config_error(&updated, &err))?;
    if !reparsed
        .projects
        .keys()
        .any(|k| k.eq_ignore_ascii_case(slug))
        || !reparsed.agents.iter().all(|a| a.allows_project(slug))
    {
        return Err(format!(
            "patched dispatch.toml failed verification for project '{slug}'"
        ));
    }
    Ok(Some(updated))
}

fn apply_live_reload(state: &AppState, parsed: &DispatchConfig) -> (bool, bool, String) {
    if let Some(reloader) = state.dispatch_baseline.reloader() {
        match reloader.reload(parsed.clone()) {
            Ok(outcome) if outcome.hub_url_changed => (
                true,
                true,
                "Saved & applied projects/agents live; restart Hub to reconnect to the new hub_url."
                    .to_string(),
            ),
            Ok(outcome) if !outcome.enabled => (
                true,
                false,
                "Saved & applied live — dispatcher paused (enabled = false); in-flight runs unaffected."
                    .to_string(),
            ),
            Ok(outcome) => (
                true,
                false,
                format!(
                    "Saved & applied live ({} project{}, {} agent{}, 0 in-flight runs interrupted).",
                    outcome.project_count,
                    if outcome.project_count == 1 { "" } else { "s" },
                    outcome.agent_count,
                    if outcome.agent_count == 1 { "" } else { "s" },
                ),
            ),
            Err(err) => (
                false,
                true,
                format!("Saved to disk, but live reload failed ({err}); restart Hub to apply."),
            ),
        }
    } else if parsed.enabled {
        (
            false,
            true,
            "Saved to disk & updated project baselines — restart Hub once to start the embedded dispatcher."
                .to_string(),
        )
    } else {
        (
            false,
            false,
            "Saved to disk & updated project baselines (dispatcher remains off while enabled = false)."
                .to_string(),
        )
    }
}

fn resolve_config_path(state: &AppState) -> PathBuf {
    state
        .dispatch_baseline
        .config_path()
        .unwrap_or_else(default_dispatch_config_path)
}

fn read_or_starter(path: &Path, starter: &str) -> ApiResult<(bool, String)> {
    if !path.exists() {
        return Ok((false, starter.to_string()));
    }
    let content = std::fs::read_to_string(path).map_err(|err| {
        ApiError(BridgeError::Storage(format!(
            "failed to read '{}': {err}",
            path.display()
        )))
    })?;
    Ok((true, content))
}

fn check_size_limit(content: &str) -> ApiResult<()> {
    if content.len() > MAX_DISPATCH_TOML_BYTES {
        return Err(BridgeError::InvalidInput(format!(
            "dispatch.toml exceeds maximum allowed size of {} KiB",
            MAX_DISPATCH_TOML_BYTES / 1024
        ))
        .into());
    }
    Ok(())
}

fn sha256_hex(content: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(content.as_bytes());
    hex::encode(hasher.finalize())
}

fn normalize_trailing_newline(content: &str) -> String {
    if content.is_empty() || content.ends_with('\n') {
        content.to_string()
    } else {
        format!("{content}\n")
    }
}

fn byte_offset_to_line_col(content: &str, offset: usize) -> (usize, usize) {
    let clamped = offset.min(content.len());
    let mut boundary = clamped;
    while boundary > 0 && !content.is_char_boundary(boundary) {
        boundary -= 1;
    }
    let prefix = &content[..boundary];
    let line = prefix.bytes().filter(|&b| b == b'\n').count() + 1;
    let col = prefix
        .rsplit_once('\n')
        .map_or(prefix.chars().count(), |(_, tail)| tail.chars().count())
        + 1;
    (line, col)
}

fn format_config_error(content: &str, err: &ConfigError) -> String {
    match err {
        ConfigError::Parse(parse_err) => {
            if let Some(span) = parse_err.span() {
                let (line, col) = byte_offset_to_line_col(content, span.start);
                format!("Line {line}, col {col}: {}", parse_err.message())
            } else {
                parse_err.message().to_string()
            }
        }
        other => other.to_string(),
    }
}

fn inspect_toml(content: &str) -> DispatchConfigValidation {
    let mut warnings = Vec::new();
    if content.contains(['\u{201C}', '\u{201D}', '\u{2018}', '\u{2019}']) {
        warnings.push(
            "Smart/curly quotes detected — use straight ASCII quotes (\" or ') for valid TOML."
                .to_string(),
        );
    }

    match DispatchConfig::from_toml_str(content) {
        Ok(cfg) => {
            collect_config_warnings(&cfg, &mut warnings);
            DispatchConfigValidation {
                valid: true,
                error: None,
                line: None,
                column: None,
                warnings,
                summary: Some(summarize_config(&cfg)),
            }
        }
        Err(err) => {
            let (line, column) = match &err {
                ConfigError::Parse(parse_err) => parse_err
                    .span()
                    .map(|span| byte_offset_to_line_col(content, span.start))
                    .map_or((None, None), |(l, c)| (Some(l), Some(c))),
                _ => (None, None),
            };
            DispatchConfigValidation {
                valid: false,
                error: Some(format_config_error(content, &err)),
                line,
                column,
                warnings,
                summary: None,
            }
        }
    }
}

fn collect_config_warnings(cfg: &DispatchConfig, warnings: &mut Vec<String>) {
    if !cfg.enabled {
        warnings.push("Global `enabled = false` — auto-dispatch will stay idle.".to_string());
    }
    if let Some(ref token_path) = cfg.token_file {
        let expanded = DispatchConfig::expand_tilde(token_path);
        if !expanded.exists() {
            warnings.push(format!(
                "Top-level token_file '{}' does not exist on disk.",
                token_path.display()
            ));
        }
    }
    for (slug, proj) in &cfg.projects {
        let expanded = DispatchConfig::expand_tilde(&proj.cwd);
        if !expanded.exists() {
            warnings.push(format!(
                "Project [{slug}] cwd '{}' does not exist on disk.",
                proj.cwd.display()
            ));
        }
        if let Some(ref lead) = proj.lead_agent {
            let trimmed = lead.trim();
            if !trimmed.is_empty()
                && !cfg
                    .agents
                    .iter()
                    .any(|a| a.agent_id.eq_ignore_ascii_case(trimmed))
            {
                warnings.push(format!(
                    "Project [{slug}] lead_agent '{trimmed}' does not match any [[agents]] entry."
                ));
            }
        }
    }
    for agent in &cfg.agents {
        if let Some(ref token_path) = agent.token_file {
            let expanded = DispatchConfig::expand_tilde(token_path);
            if !expanded.exists() {
                warnings.push(format!(
                    "Agent '{}' token_file '{}' does not exist on disk.",
                    agent.agent_id,
                    token_path.display()
                ));
            }
        }
        for allowed in &agent.allowed_projects {
            let key = allowed.trim();
            if !key.is_empty() && !cfg.projects.keys().any(|p| p.eq_ignore_ascii_case(key)) {
                warnings.push(format!(
                    "Agent '{}' lists allowed project '{key}' which has no [projects.{key}] table.",
                    agent.agent_id
                ));
            }
        }
    }
}

fn summarize_config(cfg: &DispatchConfig) -> DispatchConfigSummary {
    let projects = cfg
        .projects
        .iter()
        .map(|(slug, p)| DispatchConfigProjectSummary {
            slug: slug.clone(),
            enabled: p.enabled,
            cwd: p.cwd.display().to_string(),
            allow_agent_worktree_edit: p.allow_agent_worktree_edit,
            allow_approval_gated_merge: p.allow_approval_gated_merge,
            lead_agent: p.lead_agent.clone(),
        })
        .collect();
    let agents = cfg
        .agents
        .iter()
        .map(|a| DispatchConfigAgentSummary {
            agent_id: a.agent_id.clone(),
            display_name: a.display_name.clone(),
            runtime: a.runtime.as_str().to_string(),
            enabled: a.enabled,
            permission_profile: a.permission_profile.as_str().to_string(),
            model: a.model.clone(),
            allowed_projects: a.allowed_projects.clone(),
            max_concurrent: a.max_concurrent,
            daily_turn_cap: a.daily_turn_cap,
            turn_timeout_secs: a.turn_timeout_secs,
            rotate_after_turns: a.rotate_after_turns,
            rotate_after_idle_secs: a.rotate_after_idle_secs,
            max_agent_bounces: a.max_agent_bounces,
            custom_allowed_tools_count: a.allowed_tools.len(),
            extra_args_count: a.extra_args.len(),
        })
        .collect();
    DispatchConfigSummary {
        enabled: cfg.enabled,
        hub_url: cfg.hub_url.clone(),
        poll_interval_secs: cfg.poll_interval_secs,
        waiter_grace_secs: cfg.waiter_grace_secs,
        projects,
        agents,
    }
}

fn write_toml_atomically(path: &Path, content: &str) -> ApiResult<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|err| {
            ApiError(BridgeError::Storage(format!(
                "failed to create directory '{}': {err}",
                parent.display()
            )))
        })?;
    }

    if path.exists() {
        let mut backup_name = path
            .file_name()
            .map_or_else(|| "dispatch.toml".into(), std::ffi::OsStr::to_os_string);
        backup_name.push(".bak");
        let backup_path = path.with_file_name(backup_name);
        if let Ok(prev) = std::fs::read(path) {
            let _ = write_file_secure(&backup_path, &prev, false);
        }
    }

    let tmp_path = temp_path_for(path);
    write_file_secure(&tmp_path, content.as_bytes(), true).map_err(|err| {
        ApiError(BridgeError::Storage(format!(
            "failed to stage '{}': {err}",
            tmp_path.display()
        )))
    })?;
    std::fs::rename(&tmp_path, path).map_err(|err| {
        let _ = std::fs::remove_file(&tmp_path);
        ApiError(BridgeError::Storage(format!(
            "failed to replace '{}': {err}",
            path.display()
        )))
    })?;
    Ok(())
}

fn temp_path_for(path: &Path) -> PathBuf {
    static NEXT_TMP_ID: AtomicU64 = AtomicU64::new(0);
    let seq = NEXT_TMP_ID.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let tmp_name = format!(
        ".{}.tmp.{}.{}.{}",
        path.file_name()
            .and_then(std::ffi::OsStr::to_str)
            .unwrap_or("dispatch.toml"),
        std::process::id(),
        nanos,
        seq
    );
    path.with_file_name(tmp_name)
}

fn write_file_secure(path: &Path, bytes: &[u8], create_new: bool) -> std::io::Result<()> {
    use std::io::Write;
    let mut opts = std::fs::OpenOptions::new();
    if create_new {
        opts.create_new(true).write(true);
    } else {
        opts.create(true).write(true).truncate(true);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(path)?;
    if let Err(err) = file.write_all(bytes).and_then(|()| file.sync_all()) {
        if create_new {
            let _ = std::fs::remove_file(path);
        }
        return Err(err);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::sync::{Arc, Barrier};

    use super::*;

    fn unique_test_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "bridge-dispatch-cfg-unit-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn temp_path_for_returns_unique_sibling_names() {
        let path = Path::new("/tmp/bridge/dispatch.toml");
        let names: BTreeSet<PathBuf> = (0..16).map(|_| temp_path_for(path)).collect();
        assert_eq!(names.len(), 16);
        let prefix = format!(".dispatch.toml.tmp.{}.", std::process::id());
        for candidate in names {
            assert_eq!(candidate.parent(), path.parent());
            let name = candidate.file_name().unwrap().to_str().unwrap();
            assert!(name.starts_with(&prefix), "unexpected temp name: {name}");
        }
    }

    #[test]
    fn write_toml_atomically_handles_concurrent_writers_without_temp_collisions() {
        let dir = unique_test_dir("concurrent");
        let target = dir.join("dispatch.toml");
        let workers = 8usize;
        let barrier = Arc::new(Barrier::new(workers));
        let payloads: Vec<String> = (0..workers)
            .map(|i| {
                format!(
                    "enabled = false\npoll_interval_secs = {}\n# {}\n",
                    10 + i,
                    "x".repeat(4096)
                )
            })
            .collect();

        std::thread::scope(|scope| {
            let handles: Vec<_> = payloads
                .iter()
                .map(|payload| {
                    let barrier = Arc::clone(&barrier);
                    let target = target.clone();
                    let payload = payload.clone();
                    scope.spawn(move || {
                        barrier.wait();
                        write_toml_atomically(&target, &payload)
                    })
                })
                .collect();
            for handle in handles {
                assert!(handle.join().unwrap().is_ok());
            }
        });

        let final_content = std::fs::read_to_string(&target).unwrap();
        assert!(
            payloads.iter().any(|p| p == &final_content),
            "final file did not match any complete payload"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&target).unwrap().permissions().mode();
            assert_eq!(
                mode & 0o077,
                0,
                "expected owner-only permissions, got {mode:o}"
            );
        }
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains(".tmp."))
            .collect();
        assert!(leftovers.is_empty(), "leftover temp files: {leftovers:?}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_file_secure_refuses_to_overwrite_existing_temp_file() {
        let dir = unique_test_dir("create-new");
        let staged = dir.join(".dispatch.toml.tmp.existing");
        std::fs::write(&staged, "keep-me").unwrap();

        let err = write_file_secure(&staged, b"clobber", true).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read_to_string(&staged).unwrap(), "keep-me");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn patch_toml_enroll_project_adds_section_and_updates_every_agent_shape() {
        let initial = r#"# User comment stays intact
enabled = true
hub_url = "http://127.0.0.1:7777"

[projects.bridge]
enabled = true
cwd = "/tmp/bridge"
allow_agent_worktree_edit = true
allow_approval_gated_merge = false

[[agents]]
agent_id = "opus-mac"
runtime = "claude"
enabled = true
allowed_projects = ["bridge"] # keep note
permission_profile = "worktree_edit"

[[agents]]
agent_id = "neon-mac"
runtime = "agy"
enabled = true
allowed_projects = [
  "bridge",
]
permission_profile = "worktree_edit"

[[agents]]
agent_id = "helper-mac"
runtime = "claude"
enabled = true
permission_profile = "read_review_reply"
"#;

        let patched =
            patch_toml_enroll_project(initial, "key", Path::new("/Users/me/My Projects/key"))
                .expect("patch succeeds")
                .expect("expected changes");
        assert!(patched.contains("# User comment stays intact"));
        assert!(patched.contains("# keep note"));
        assert!(patched.contains("[projects.key]"));

        let cfg = DispatchConfig::from_toml_str(&patched).expect("valid reparsed config");
        let proj = cfg.projects.get("key").expect("key project present");
        assert!(proj.enabled);
        assert_eq!(proj.cwd, PathBuf::from("/Users/me/My Projects/key"));
        assert!(proj.allow_agent_worktree_edit);
        assert!(!proj.allow_approval_gated_merge);
        assert_eq!(cfg.agents.len(), 3);
        for agent in &cfg.agents {
            assert!(
                agent.allows_project("key"),
                "agent {} missing key in {:?}",
                agent.agent_id,
                agent.allowed_projects
            );
        }

        // Running again is a no-op.
        let second =
            patch_toml_enroll_project(&patched, "key", Path::new("/Users/me/My Projects/key"))
                .expect("idempotent check");
        assert!(second.is_none());
    }
}
