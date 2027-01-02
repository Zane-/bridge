//! Runtime drivers (`ClaudeDriver`, `AgyDriver`, `MockDriver`) with honest capability
//! declarations, stdin-only prompt delivery, strict MCP isolation, and wall-clock timeouts.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use bridge_core::{
    CORE_READ_ONLY_COMMANDS, DEFAULT_FALLBACK_TOOLCHAINS, DISPATCHED_PROFILE_HEADER,
    DISPATCHED_RUN_HEADER, DISPATCHED_SESSION_HEADER, DriverCapabilities, PermissionProfile,
    RunEventData, RunUsage, SessionCost, ToolchainPreset, UsageLimit, UsdCost,
    extract_approvable_command, now_utc, validate_allowed_command,
};
use jiff::Timestamp;
use serde_json::{Value, json};
use thiserror::Error;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{ChildStdin, Command};
use uuid::Uuid;

use crate::config::AgentDispatchConfig;
use crate::lease_shims::TurnLeaseEnv;

/// Explicit minimal built-in tools enabled under `claude --restricted --tools` in `ReadReviewReply`.
///
/// Subagents spawned via `Agent` strictly inherit `--restricted`, `--permission-mode dontAsk`,
/// `--allowedTools`, `--disallowedTools`, and `--strict-mcp-config`.
pub const CLAUDE_READ_ONLY_TOOLS: &str = "Read,Grep,Glob,Bash,Agent,SendMessage,TaskStop";

/// Explicit built-in tools enabled under `claude --restricted --tools` in `WorktreeEdit` (confined to worktree `cwd`).
pub const CLAUDE_WORKTREE_EDIT_TOOLS: &str =
    "Read,Grep,Glob,Write,Edit,MultiEdit,NotebookEdit,Bash,Agent,SendMessage,TaskStop";

/// Hard-denied secrets, merge, force-push, and live-service commands passed via `--disallowedTools`
/// in `WorktreeEdit` mode.
pub const CLAUDE_WORKTREE_EDIT_DISALLOWED_TOOLS: &[&str] = &[
    "WebFetch",
    "Bash(gh pr merge:*)",
    "Bash(bash:*)",
    "Bash(sh:*)",
    "Bash(cat:*)",
    "Bash(git push * main*)",
    "Bash(git push * master*)",
    "Bash(git push * :main*)",
    "Bash(git push * :master*)",
    "Bash(git push * HEAD:main*)",
    "Bash(git push * HEAD:master*)",
    "Bash(git push *:main*)",
    "Bash(git push *:master*)",
    "Bash(git push *:refs/*)",
    "Bash(git push * +*)",
    "Bash(git push --force*)",
    "Bash(git push * --force*)",
    "Bash(git push -f*)",
    "Bash(git push * -f*)",
    "Bash(git push --no-verify*)",
    "Bash(git push * --delete*)",
    "Bash(git push * -d *)",
    "Bash(launchctl:*)",
    "Bash(xcrun bash:*)",
    "Bash(xcrun sh:*)",
    "Bash(xcrun zsh:*)",
    "Bash(xcrun env:*)",
    "Bash(xcrun devicectl:*)",
    "Bash(docker compose * up*)",
    "Bash(rm -rf /*)",
    "Bash(find *-exec*)",
    "Bash(find *-execdir*)",
    "Bash(find *-ok*)",
    "Bash(find *-okdir*)",
    "Bash(find *-delete*)",
    "Bash(find *-fprint*)",
    "Read(.env)",
    "Read(.env.*)",
    "Read(**/.env)",
    "Read(**/.env.*)",
    "Read(*.token)",
    "Read(**/*.token)",
    "Read(*.local.toml)",
    "Read(**/*.local.toml)",
    "Grep(.env)",
    "Grep(.env.*)",
    "Grep(**/.env)",
    "Grep(**/.env.*)",
    "Grep(*.token)",
    "Grep(**/*.token)",
    "Grep(*.local.toml)",
    "Grep(**/*.local.toml)",
    "Edit(.env)",
    "Edit(.env.*)",
    "Edit(**/.env)",
    "Edit(**/.env.*)",
    "Edit(*.token)",
    "Edit(**/*.token)",
    "Edit(*.local.toml)",
    "Edit(**/*.local.toml)",
    "Write(.env)",
    "Write(.env.*)",
    "Write(**/.env)",
    "Write(**/.env.*)",
    "Write(*.token)",
    "Write(**/*.token)",
    "Write(*.local.toml)",
    "Write(**/*.local.toml)",
];

/// Hard-denied write, code-execution, git `--output`, and secret-read rules passed via
/// `--disallowedTools` in `ReadReviewReply` mode.
pub const CLAUDE_READ_ONLY_DISALLOWED_TOOLS: &[&str] = &[
    "Write",
    "Edit",
    "MultiEdit",
    "NotebookEdit",
    "WebFetch",
    "Bash(git diff:*)",
    "Bash(git diff *--output*)",
    "Bash(git log *--output*)",
    "Bash(git show *--output*)",
    "Bash(git diff *--ext-diff*)",
    "Bash(git * -o *)",
    "Bash(sort *-o*)",
    "Bash(sort *--output*)",
    "Read(.env)",
    "Read(.env.*)",
    "Read(**/.env)",
    "Read(**/.env.*)",
    "Read(*.token)",
    "Read(**/*.token)",
    "Read(*.local.toml)",
    "Read(**/*.local.toml)",
    "Grep(.env)",
    "Grep(.env.*)",
    "Grep(**/.env)",
    "Grep(**/.env.*)",
    "Grep(*.token)",
    "Grep(**/*.token)",
    "Grep(*.local.toml)",
    "Grep(**/*.local.toml)",
];

/// Dangerous `rtk` subcommands that must never be permitted via CLI proxy in dispatched turns
/// (prevents env dumps, arbitrary file reads, network fetches, or wrapping arbitrary shells).
const RTK_DENIED_SUBCOMMANDS: &[&str] = &[
    "rtk env",
    "rtk read",
    "rtk curl",
    "rtk wget",
    "rtk proxy",
    "rtk err",
    "rtk summary",
    "rtk test",
    "rtk recall",
];

/// Appends `command(rtk <cmd>)` mirrors for every `command(<cmd>)` rule in `rules` so global
/// `rtk` pre-tool command-rewriting hooks preserve the exact allow/deny policy without ever
/// permitting wildcard `command(rtk)`.
fn append_rtk_command_mirrors(rules: &mut Vec<String>) {
    let mirrors: Vec<String> = rules
        .iter()
        .filter_map(|r| {
            r.strip_prefix("command(")
                .and_then(|rest| rest.strip_suffix(')'))
        })
        .filter(|inner| !inner.is_empty() && !inner.starts_with("rtk "))
        .map(|inner| format!("command(rtk {inner})"))
        .collect();
    for m in mirrors {
        if !rules.contains(&m) {
            rules.push(m);
        }
    }
}

/// Expands `Bash(<inner>)` rules with 1:1 `Bash(rtk <inner>)` mirrors so global `rtk` pre-tool
/// hooks work seamlessly under Claude Code's `--allowedTools` / `--disallowedTools` without ever
/// granting wildcard `Bash(rtk:*)`.
fn expand_bash_rules_with_rtk<'a>(rules: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut out = Vec::new();
    for rule in rules {
        let trimmed = rule.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !out.iter().any(|existing| existing == trimmed) {
            out.push(trimmed.to_string());
        }
        if let Some(inner) = trimmed
            .strip_prefix("Bash(")
            .and_then(|rest| rest.strip_suffix(')'))
            && !inner.is_empty()
            && !inner.starts_with("rtk ")
        {
            let mirrored = format!("Bash(rtk {inner})");
            if !out.iter().any(|existing| existing == &mirrored) {
                out.push(mirrored);
            }
        }
    }
    out
}

/// Maximum stdout/stderr bytes retained per turn in memory (2 MiB).
const MAX_CAPTURE_BYTES: usize = 2 * 1024 * 1024;

/// Driver execution errors.
#[derive(Debug, Error)]
pub enum DriverError {
    /// Configuration or capability mismatch prevented starting the turn.
    #[error("driver precondition failed: {0}")]
    Precondition(String),
    /// Failed to write isolated MCP/settings temp file or spawn the CLI binary.
    #[error("driver I/O error ({context}): {source}")]
    Io {
        /// Human-readable operation description.
        context: String,
        /// Underlying I/O error.
        source: std::io::Error,
    },
    /// Child process exceeded its wall-clock turn timeout and was terminated.
    #[error("driver turn timed out after {timeout_secs}s")]
    TimedOut {
        /// Timeout duration in seconds.
        timeout_secs: u64,
    },
    /// An operator cancelled the turn; the process group was stopped.
    #[error("driver turn cancelled by operator")]
    Cancelled,
    /// Child process exited with a non-zero exit code.
    #[error("driver process exited with code {code:?}: {stderr}")]
    NonZeroExit {
        /// Process exit code, if terminated normally.
        code: Option<i32>,
        /// Redacted/bounded stderr excerpt.
        stderr: String,
    },
    /// The CLI reported that the turn failed, while its process kept running.
    #[error("driver turn failed: {0}")]
    TurnFailed(String),
    /// The provider refused the turn until a usage limit resets.
    #[error("{0}")]
    UsageLimited(UsageLimit),
}

/// Complete inputs for executing one routed turn via an [`AgentDriver`].
#[derive(Debug, Clone)]
pub struct DriverTurnRequest {
    /// Bridge agent handle.
    pub agent_id: String,
    /// Claimed dispatch run this turn executes.
    pub run_id: String,
    /// Owning project slug.
    pub project_slug: String,
    /// Persistent routing scope key (`thread:<id>`, `pr:<num>`, etc.).
    pub scope_key: String,
    /// Exact reply channel (`thread:<id>`, `reviews`, etc.).
    pub reply_channel: String,
    /// Pinned repository working directory.
    pub cwd: PathBuf,
    /// Enforced permission profile.
    pub permission_profile: PermissionProfile,
    /// Reserved flag for Hub-side approval-gated PR merge execution. Raw CLI `gh pr merge`
    /// remains hard-denied in all drivers regardless of this flag.
    pub allow_approval_gated_merge: bool,
    /// Bridge Hub base URL (for isolated Bridge-only MCP config).
    pub hub_url: String,
    /// Agent-scoped Bridge bearer token (never logged; written only to `0600` temp file).
    pub bridge_token: String,
    /// Existing or pre-assigned session ID (`""` only on cold start for runtimes without pre-assignment).
    pub session_id: String,
    /// `true` when resuming a prior conversation; `false` on cold start or rotation.
    pub resume_existing: bool,
    /// Complete prompt delivered strictly via `stdin`.
    pub prompt: String,
    /// Hard wall-clock timeout in seconds.
    pub timeout_secs: u64,
    /// Optional model override.
    pub model: Option<String>,
    /// Optional reasoning effort override forwarded as `--effort <level>`.
    pub effort: Option<String>,
    /// Allowed tool patterns (used by `ClaudeDriver`).
    pub allowed_tools: Vec<String>,
    /// Active project toolchain presets layered into `WorktreeEdit` CLI command allowlists.
    pub toolchains: Vec<ToolchainPreset>,
    /// Validated extra project-level and one-time approved command prefixes layered into
    /// `WorktreeEdit` CLI command allowlists.
    pub extra_allowed_commands: Vec<String>,
    /// Extra CLI flags.
    pub extra_args: Vec<String>,
    /// Optional isolated per-worktree `CARGO_TARGET_DIR` injected ONLY for `WorktreeEdit` turns
    /// on Rust repositories so each worktree builds into its own target directory (outside the
    /// worktree) instead of sharing artifacts across worktrees or dirtying `git status`.
    pub cargo_target_dir: Option<PathBuf>,
    /// Optional POSIX `nice` increment (`> 0`) applied when spawning the CLI process so dispatched
    /// turns respect per-project [`bridge_core::BuildPriority`] without starving the Hub.
    pub nice_level: Option<i32>,
    /// Optional transparent build-lease shim environment injected ONLY for `WorktreeEdit` turns.
    pub lease_env: Option<TurnLeaseEnv>,
    /// Live hooks: operator cancel signal and stdout line streaming.
    pub hooks: TurnHooks,
}

/// Live hooks for one turn. All channels are optional; drivers that cannot honor one simply
/// ignore it (and say so in [`DriverCapabilities`]).
#[derive(Debug, Clone, Default)]
pub struct TurnHooks {
    /// Flips to `true` when an operator asks to cancel the turn.
    pub cancel: Option<tokio::sync::watch::Receiver<bool>>,
    /// Receives each stdout line as the CLI prints it (used by Claude `stream-json`).
    pub stdout_lines: Option<tokio::sync::mpsc::UnboundedSender<String>>,
    /// Receives structured [`RunEventData`] directly (used by drivers that tail transcripts,
    /// such as [`AgyDriver`]).
    pub run_events: Option<tokio::sync::mpsc::UnboundedSender<RunEventData>>,
    /// Optional handle to the active exclusive [`crate::worktree::WorktreeLock`] so the driver
    /// records the live CLI process group ID and OS start time while running and clears them once
    /// the entire process group has exited.
    pub worktree_lock: Option<crate::worktree::WorktreeLockHandle>,
}

/// Structured result of one completed driver turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriverTurnOutput {
    /// Confirmed or newly-created CLI session/conversation ID to persist on the route.
    pub session_id: Option<String>,
    /// Short human-readable summary extracted from the CLI JSON output.
    pub summary: Option<String>,
    /// Raw bounded stdout captured from the CLI process.
    pub raw_stdout: String,
    /// Final token/cost usage, when the CLI reports it.
    pub usage: Option<RunUsage>,
    /// Raw command lines blocked by CLI permission checks during this turn (used to surface
    /// one-tap "Allow once" / "Allow always" cards in Needs You for safe commands).
    pub denied_commands: Vec<String>,
}

/// Pure, inspectable subprocess specification produced before spawning.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommandSpec {
    /// Executable path or binary name.
    pub program: PathBuf,
    /// Exact argv list (NEVER contains shell strings or prompt text).
    pub args: Vec<String>,
    /// Pinned working directory.
    pub cwd: PathBuf,
    /// Prompt written strictly to child `stdin`.
    pub stdin_prompt: String,
    /// Explicit non-secret environment variables injected after clearing the parent environment
    /// (for example, isolated per-worktree `CARGO_TARGET_DIR` or turn-scoped build-lease env).
    pub env_overrides: BTreeMap<String, String>,
    /// Optional POSIX `nice` increment (`> 0`) applied at process spawn via `/usr/bin/nice -n <n>`.
    pub nice_level: Option<i32>,
}

/// Runtime-agnostic contract for invoking an agent CLI on one routed turn.
#[async_trait]
pub trait AgentDriver: Send + Sync {
    /// Honest capability declaration for this runtime.
    fn capabilities(&self) -> DriverCapabilities;

    /// Executes a single turn and returns the resulting session ID and summary.
    async fn run_turn(&self, req: DriverTurnRequest) -> Result<DriverTurnOutput, DriverError>;
}

/// RAII guard that removes a temporary secret-bearing config file on drop.
#[derive(Debug)]
pub(crate) struct TempFileGuard {
    path: PathBuf,
}

impl TempFileGuard {
    pub(crate) fn write_restricted(prefix: &str, contents: &str) -> Result<Self, DriverError> {
        let filename = format!("{prefix}-{}.json", Uuid::new_v4());
        let path = std::env::temp_dir().join(filename);
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            opts.mode(0o600);
        }
        let mut file = opts.open(&path).map_err(|source| DriverError::Io {
            context: format!("create restricted temp file '{}'", path.display()),
            source,
        })?;
        file.write_all(contents.as_bytes())
            .map_err(|source| DriverError::Io {
                context: format!("write restricted temp file '{}'", path.display()),
                source,
            })?;
        file.flush().map_err(|source| DriverError::Io {
            context: format!("flush restricted temp file '{}'", path.display()),
            source,
        })?;
        Ok(Self { path })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Builds the Bridge-only Streamable HTTP MCP JSON payload for `claude --mcp-config` with an
/// explicit server-enforced [`PermissionProfile`] header.
#[must_use]
pub fn build_bridge_only_mcp_json_for_profile(
    hub_url: &str,
    bearer_token: &str,
    profile: PermissionProfile,
) -> String {
    mcp_json(hub_url, bearer_token, profile, None)
}

/// Builds the Bridge-only Streamable HTTP MCP JSON payload for `claude --mcp-config` bound to a
/// specific active dispatch run ID (`X-Bridge-Dispatched-Run`).
#[must_use]
pub fn build_bridge_only_mcp_json_for_run(
    hub_url: &str,
    bearer_token: &str,
    profile: PermissionProfile,
    run_id: &str,
) -> String {
    mcp_json(hub_url, bearer_token, profile, Some(run_id))
}

/// The Bridge-only MCP config, naming the dispatch run when the session is serving one.
fn mcp_json(
    hub_url: &str,
    bearer_token: &str,
    profile: PermissionProfile,
    run_id: Option<&str>,
) -> String {
    let base = hub_url.trim().trim_end_matches('/');
    let mut headers = json!({
        "Authorization": format!("Bearer {}", bearer_token.trim()),
        DISPATCHED_SESSION_HEADER: "1",
        DISPATCHED_PROFILE_HEADER: profile.as_str(),
    });
    if let Some(run_id) = run_id {
        headers[DISPATCHED_RUN_HEADER] = json!(run_id);
    }
    let payload = json!({
        "mcpServers": {
            "bridge": {
                "type": "http",
                "url": format!("{base}/mcp"),
                "headers": headers,
            }
        }
    });
    serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".to_string())
}

/// Builds the Bridge-only Streamable HTTP MCP JSON payload for `claude --mcp-config` in
/// `read_review_reply` mode.
#[must_use]
pub fn build_bridge_only_mcp_json(hub_url: &str, bearer_token: &str) -> String {
    build_bridge_only_mcp_json_for_profile(
        hub_url,
        bearer_token,
        PermissionProfile::ReadReviewReply,
    )
}

/// Claude Code CLI driver (`claude -p --session-id/--resume --strict-mcp-config`).
#[derive(Debug, Clone)]
pub struct ClaudeDriver {
    binary: PathBuf,
}

impl ClaudeDriver {
    /// Creates a new `ClaudeDriver` pointing at `binary` (defaults to `"claude"`).
    #[must_use]
    pub fn new(binary: Option<PathBuf>) -> Self {
        Self {
            binary: binary.unwrap_or_else(|| PathBuf::from("claude")),
        }
    }

    /// Builds the exact non-shell subprocess command specification (testable without spawning).
    ///
    /// # Errors
    /// Returns [`DriverError::Precondition`] if a required session ID is empty or an unsupported
    /// permission profile is requested.
    pub fn build_command_spec(
        &self,
        req: &DriverTurnRequest,
        mcp_config_path: &Path,
    ) -> Result<CommandSpec, DriverError> {
        let sid = req.session_id.trim();
        if sid.is_empty() {
            return Err(DriverError::Precondition(
                "ClaudeDriver requires a non-empty pre-assigned or existing session_id".to_string(),
            ));
        }

        let (tools_arg, disallowed_tools) = match req.permission_profile {
            PermissionProfile::ReadReviewReply => {
                (CLAUDE_READ_ONLY_TOOLS, CLAUDE_READ_ONLY_DISALLOWED_TOOLS)
            }
            PermissionProfile::WorktreeEdit => (
                CLAUDE_WORKTREE_EDIT_TOOLS,
                CLAUDE_WORKTREE_EDIT_DISALLOWED_TOOLS,
            ),
        };

        let mut args = vec![
            "-p".to_string(),
            "--output-format".to_string(),
            "stream-json".to_string(),
            "--verbose".to_string(),
            "--restricted".to_string(),
            "--tools".to_string(),
            tools_arg.to_string(),
            "--permission-mode".to_string(),
            "dontAsk".to_string(),
            "--permission-prompts".to_string(),
            "none".to_string(),
        ];

        if req.resume_existing {
            args.push("--resume".to_string());
            args.push(sid.to_string());
        } else {
            args.push("--session-id".to_string());
            args.push(sid.to_string());
        }

        args.push("--mcp-config".to_string());
        args.push(mcp_config_path.to_string_lossy().to_string());
        args.push("--strict-mcp-config".to_string());

        let allowed =
            expand_bash_rules_with_rtk(req.allowed_tools.iter().map(String::as_str)).join(",");
        if !allowed.is_empty() {
            args.push("--allowedTools".to_string());
            args.push(allowed);
        }
        let mut expanded_disallowed = expand_bash_rules_with_rtk(disallowed_tools.iter().copied());
        for sub in RTK_DENIED_SUBCOMMANDS {
            let entry = format!("Bash({sub}:*)");
            if !expanded_disallowed.contains(&entry) {
                expanded_disallowed.push(entry);
            }
        }
        args.push("--disallowedTools".to_string());
        args.push(expanded_disallowed.join(","));

        if let Some(model) = req
            .model
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty())
        {
            args.push("--model".to_string());
            args.push(model.to_string());
        }

        let effort_override = req
            .effort
            .as_deref()
            .map(str::trim)
            .filter(|e| !e.is_empty());
        if let Some(effort) = effort_override {
            args.push("--effort".to_string());
            args.push(effort.to_string());
        }

        push_extra_args_filtering_effort(&mut args, &req.extra_args, effort_override.is_some());

        let mut env_overrides = BTreeMap::new();
        if req.permission_profile == PermissionProfile::WorktreeEdit {
            if let Some(ref target_dir) = req.cargo_target_dir {
                let target_str = target_dir.to_string_lossy().to_string();
                args.push("--add-dir".to_string());
                args.push(target_str.clone());
                env_overrides.insert("CARGO_TARGET_DIR".to_string(), target_str);
            }
            if let Some(ref lease_env) = req.lease_env {
                lease_env.apply_to_env(&mut env_overrides);
            }
        }

        Ok(CommandSpec {
            program: self.binary.clone(),
            args,
            cwd: req.cwd.clone(),
            stdin_prompt: req.prompt.clone(),
            env_overrides,
            nice_level: req.nice_level,
        })
    }
}

/// Appends `extra_args` into `args`, skipping any `--effort <val>` or `--effort=<val>` entry
/// when an explicit per-turn `effort` override is already being emitted.
fn push_extra_args_filtering_effort(
    args: &mut Vec<String>,
    extra_args: &[String],
    skip_effort: bool,
) {
    let mut i = 0;
    while i < extra_args.len() {
        let trimmed = extra_args[i].trim();
        if skip_effort && trimmed == "--effort" {
            i += if i + 1 < extra_args.len() { 2 } else { 1 };
            continue;
        }
        if skip_effort && trimmed.starts_with("--effort=") {
            i += 1;
            continue;
        }
        args.push(extra_args[i].clone());
        i += 1;
    }
}

/// Builds an ephemeral, strict read-only `agy --settings` JSON payload for `ReadReviewReply`
/// turns, optionally granting read-only access to a linked worktree's `.git` common dir so
/// `git status`/`git diff`/`git log` work inside linked worktrees while keeping parent `.env` denied.
#[must_use]
pub fn build_agy_read_only_settings_json_with_git_dir(
    cwd: &Path,
    git_common_dir: Option<&Path>,
) -> String {
    let cwd_str = cwd.to_string_lossy();
    let env_path = cwd.join(".env");
    let env_local_path = cwd.join(".env.local");
    let env_prod_path = cwd.join(".env.production");
    let mut allow = vec![
        format!("read_file({cwd_str})"),
        "mcp(bridge-dispatched/*)".to_string(),
        "command(git status)".to_string(),
        "command(git show)".to_string(),
        "command(git log)".to_string(),
        "command(git diff)".to_string(),
        "command(git rev-parse)".to_string(),
        "command(git merge-base)".to_string(),
        "command(git branch -a)".to_string(),
        "command(git branch -r)".to_string(),
        "command(git branch -l)".to_string(),
        "command(git branch --list)".to_string(),
        "command(git branch --show-current)".to_string(),
        "command(git worktree list)".to_string(),
        "command(git grep)".to_string(),
        "command(git ls-files)".to_string(),
        "command(git ls-tree)".to_string(),
        "command(git describe)".to_string(),
        "command(gh pr view)".to_string(),
        "command(gh pr diff)".to_string(),
        "command(gh pr checks)".to_string(),
        "command(gh pr list)".to_string(),
    ];
    for cmd in CORE_READ_ONLY_COMMANDS {
        let entry = format!("command({cmd})");
        if !allow.contains(&entry) {
            allow.push(entry);
        }
    }
    let mut deny = vec![
        "write_file(*)".to_string(),
        "mcp(bridge/*)".to_string(),
        "mcp(bridge-dispatched-edit/*)".to_string(),
        format!("read_file({})", env_path.to_string_lossy()),
        format!("read_file({})", env_local_path.to_string_lossy()),
        format!("read_file({})", env_prod_path.to_string_lossy()),
        "read_file(*.token)".to_string(),
        "read_file(**/*.token)".to_string(),
        "read_file(*.local.toml)".to_string(),
        "read_file(**/*.local.toml)".to_string(),
        "command(git log --output)".to_string(),
        "command(git show --output)".to_string(),
        "command(git diff --output)".to_string(),
        "command(git diff --no-index)".to_string(),
        "command(sort -o)".to_string(),
        "command(sort --output)".to_string(),
        "read_url(*)".to_string(),
        "execute_url(*)".to_string(),
        "download_url(*)".to_string(),
    ];
    append_rtk_command_mirrors(&mut allow);
    append_rtk_command_mirrors(&mut deny);
    for sub in RTK_DENIED_SUBCOMMANDS {
        deny.push(format!("command({sub})"));
    }
    for nm_dir in crate::worktree::resolve_symlinked_node_modules_dirs(cwd) {
        allow.push(format!("read_file({})", nm_dir.to_string_lossy()));
    }
    if let Some(git_dir) = git_common_dir {
        allow.push(format!("read_file({})", git_dir.to_string_lossy()));
        if let Some(repo_parent) = git_dir.parent() {
            deny.push(format!(
                "read_file({})",
                repo_parent.join(".env").to_string_lossy()
            ));
        }
    }
    json!({
        "agentMode": "",
        "toolPermission": "request-review",
        "allowNonWorkspaceAccess": false,
        "enableTerminalSandbox": true,
        "permissions": {
            "allow": allow,
            "deny": deny
        }
    })
    .to_string()
}

/// Builds an ephemeral, strict read-only `agy --settings` JSON payload for `ReadReviewReply`
/// turns without an extra linked `.git` common dir.
#[must_use]
pub fn build_agy_read_only_settings_json(cwd: &Path) -> String {
    build_agy_read_only_settings_json_with_git_dir(cwd, None)
}

/// Builds an ephemeral, worktree-scoped `agy --settings` JSON payload for `WorktreeEdit` turns
/// with explicit project [`ToolchainPreset`]s and validated extra command prefixes. Confines file
/// reads/writes strictly to the isolated git worktree `cwd` (plus its linked `.git` common dir and
/// any explicit `extra_rw_dirs`), enables the `bridge-dispatched-edit` MCP server, allows core +
/// project toolchain/extra commands, and hard-denies raw shells (`bash`/`sh`), `cat`, `gh pr merge`,
/// secrets, main-branch pushes, force-pushes, `launchctl`, unsafe `xcrun`, and web fetches.
#[must_use]
pub fn build_agy_worktree_edit_settings_json_with_toolchains(
    cwd: &Path,
    git_common_dir: Option<&Path>,
    _allow_approval_gated_merge: bool,
    extra_rw_dirs: &[&Path],
    toolchains: &[ToolchainPreset],
    extra_commands: &[String],
) -> String {
    let cwd_str = cwd.to_string_lossy();
    let env_path = cwd.join(".env");
    let env_local_path = cwd.join(".env.local");
    let env_prod_path = cwd.join(".env.production");
    let mut allow = vec![
        format!("read_file({cwd_str})"),
        format!("write_file({cwd_str})"),
        "mcp(bridge-dispatched-edit/*)".to_string(),
        "command(git status)".to_string(),
        "command(git show)".to_string(),
        "command(git log)".to_string(),
        "command(git diff)".to_string(),
        "command(git rev-parse)".to_string(),
        "command(git merge-base)".to_string(),
        "command(git merge-tree)".to_string(),
        "command(git branch)".to_string(),
        "command(git worktree list)".to_string(),
        "command(git grep)".to_string(),
        "command(git ls-files)".to_string(),
        "command(git ls-tree)".to_string(),
        "command(git rev-list)".to_string(),
        "command(git describe)".to_string(),
        "command(git add)".to_string(),
        "command(git commit)".to_string(),
        "command(git fetch)".to_string(),
        "command(git checkout)".to_string(),
        "command(git switch)".to_string(),
        "command(git restore)".to_string(),
        "command(git stash)".to_string(),
        "command(git rebase)".to_string(),
        "command(git merge)".to_string(),
        "command(git cherry-pick)".to_string(),
        "command(git mv)".to_string(),
        "command(git rm)".to_string(),
        "command(git push -u origin bridge/)".to_string(),
        "command(git push origin bridge/)".to_string(),
        "command(gh pr view)".to_string(),
        "command(gh pr diff)".to_string(),
        "command(gh pr checks)".to_string(),
        "command(gh pr list)".to_string(),
        "command(gh pr create)".to_string(),
        "command(gh pr edit)".to_string(),
        "command(gh pr ready)".to_string(),
        "command(scripts/dev.sh)".to_string(),
        "command(scripts/presubmit.py)".to_string(),
        "command(scripts/tasks.py)".to_string(),
        "command(scripts/cross_review.py)".to_string(),
        "command(find)".to_string(),
        "command(mkdir)".to_string(),
        "command(cp)".to_string(),
        "command(mv)".to_string(),
        "command(touch)".to_string(),
    ];
    for cmd in CORE_READ_ONLY_COMMANDS {
        let entry = format!("command({cmd})");
        if !allow.contains(&entry) {
            allow.push(entry);
        }
    }
    for preset in toolchains {
        for cmd in preset.commands() {
            let entry = format!("command({cmd})");
            if !allow.contains(&entry) {
                allow.push(entry);
            }
        }
    }
    for raw in extra_commands {
        if let Ok(valid) = validate_allowed_command(raw) {
            let entry = format!("command({valid})");
            if !allow.contains(&entry) {
                allow.push(entry);
            }
        }
    }
    let mut deny = vec![
        "mcp(bridge/*)".to_string(),
        "mcp(bridge-dispatched/*)".to_string(),
        format!("read_file({})", env_path.to_string_lossy()),
        format!("read_file({})", env_local_path.to_string_lossy()),
        format!("read_file({})", env_prod_path.to_string_lossy()),
        format!("write_file({})", env_path.to_string_lossy()),
        format!("write_file({})", env_local_path.to_string_lossy()),
        format!("write_file({})", env_prod_path.to_string_lossy()),
        "read_file(*.token)".to_string(),
        "read_file(**/*.token)".to_string(),
        "write_file(*.token)".to_string(),
        "write_file(**/*.token)".to_string(),
        "read_file(*.local.toml)".to_string(),
        "read_file(**/*.local.toml)".to_string(),
        "write_file(*.local.toml)".to_string(),
        "write_file(**/*.local.toml)".to_string(),
        "command(bash)".to_string(),
        "command(sh)".to_string(),
        "command(cat)".to_string(),
        "command(gh pr merge)".to_string(),
        "command(git push origin main)".to_string(),
        "command(git push origin master)".to_string(),
        "command(git push -u origin main)".to_string(),
        "command(git push -u origin master)".to_string(),
        "command(git push origin HEAD:main)".to_string(),
        "command(git push origin HEAD:master)".to_string(),
        "command(git push --force)".to_string(),
        "command(git push --force-with-lease)".to_string(),
        "command(git push -f)".to_string(),
        "command(git push --no-verify)".to_string(),
        "command(git push --delete)".to_string(),
        "command(launchctl)".to_string(),
        "command(xcrun bash)".to_string(),
        "command(xcrun sh)".to_string(),
        "command(xcrun zsh)".to_string(),
        "command(xcrun env)".to_string(),
        "command(xcrun devicectl)".to_string(),
        "command(rm -rf)".to_string(),
        "command(find -exec)".to_string(),
        "command(find -execdir)".to_string(),
        "command(find -ok)".to_string(),
        "command(find -okdir)".to_string(),
        "command(find -delete)".to_string(),
        "command(find -fprint)".to_string(),
        "read_url(*)".to_string(),
        "execute_url(*)".to_string(),
        "download_url(*)".to_string(),
    ];
    append_rtk_command_mirrors(&mut allow);
    append_rtk_command_mirrors(&mut deny);
    for sub in RTK_DENIED_SUBCOMMANDS {
        deny.push(format!("command({sub})"));
    }
    for nm_dir in crate::worktree::resolve_symlinked_node_modules_dirs(cwd) {
        allow.push(format!("read_file({})", nm_dir.to_string_lossy()));
    }
    if let Some(git_dir) = git_common_dir {
        let git_str = git_dir.to_string_lossy();
        allow.push(format!("read_file({git_str})"));
        allow.push(format!("write_file({git_str})"));
        if let Some(repo_parent) = git_dir.parent() {
            deny.push(format!(
                "read_file({})",
                repo_parent.join(".env").to_string_lossy()
            ));
            deny.push(format!(
                "write_file({})",
                repo_parent.join(".env").to_string_lossy()
            ));
        }
    }
    for extra_dir in extra_rw_dirs {
        let dir_str = extra_dir.to_string_lossy();
        allow.push(format!("read_file({dir_str})"));
        allow.push(format!("write_file({dir_str})"));
    }
    json!({
        "agentMode": "",
        "toolPermission": "request-review",
        "allowNonWorkspaceAccess": false,
        "enableTerminalSandbox": true,
        "permissions": {
            "allow": allow,
            "deny": deny
        }
    })
    .to_string()
}

/// Builds an ephemeral, worktree-scoped `agy --settings` JSON payload for `WorktreeEdit` turns
/// using the default fallback toolchains (`rust`, `node`, `python`).
#[must_use]
pub fn build_agy_worktree_edit_settings_json_with_extra_dirs(
    cwd: &Path,
    git_common_dir: Option<&Path>,
    allow_approval_gated_merge: bool,
    extra_rw_dirs: &[&Path],
) -> String {
    build_agy_worktree_edit_settings_json_with_toolchains(
        cwd,
        git_common_dir,
        allow_approval_gated_merge,
        extra_rw_dirs,
        DEFAULT_FALLBACK_TOOLCHAINS,
        &[],
    )
}

/// Builds an ephemeral, worktree-scoped `agy --settings` JSON payload for `WorktreeEdit` turns
/// without extra read-write cache directories.
#[must_use]
pub fn build_agy_worktree_edit_settings_json_with_options(
    cwd: &Path,
    git_common_dir: Option<&Path>,
    allow_approval_gated_merge: bool,
) -> String {
    build_agy_worktree_edit_settings_json_with_extra_dirs(
        cwd,
        git_common_dir,
        allow_approval_gated_merge,
        &[],
    )
}

/// Builds an ephemeral, worktree-scoped `agy --settings` JSON payload for `WorktreeEdit` turns
/// with `allow_approval_gated_merge = false`.
#[must_use]
pub fn build_agy_worktree_edit_settings_json_with_git_dir(
    cwd: &Path,
    git_common_dir: Option<&Path>,
) -> String {
    build_agy_worktree_edit_settings_json_with_options(cwd, git_common_dir, false)
}

/// Builds an ephemeral, worktree-scoped `agy --settings` JSON payload for `WorktreeEdit` turns
/// without an extra linked `.git` common dir.
#[must_use]
pub fn build_agy_worktree_edit_settings_json(cwd: &Path) -> String {
    build_agy_worktree_edit_settings_json_with_git_dir(cwd, None)
}

#[async_trait]
impl AgentDriver for ClaudeDriver {
    fn capabilities(&self) -> DriverCapabilities {
        DriverCapabilities {
            runtime: "claude".to_string(),
            supports_resume: true,
            resume_needs_session: true,
            supports_preassigned_session_id: true,
            // Live-verified via `claude_restricted_blocks_writes_despite_permissive_settings`:
            // blocks writes, `git log --output`, `git diff --no-index`, and `.env` reads/greps.
            enforces_read_only: true,
            enforces_strict_mcp_isolation: true,
            supports_stdin_prompt: true,
            max_supported_profile: PermissionProfile::WorktreeEdit,
            // `--output-format stream-json --verbose` prints one JSON event per line.
            streams_events: true,
            reports_usage: true,
            supports_cancel: true,
            supports_mid_turn_steer: false,
        }
    }

    async fn run_turn(&self, req: DriverTurnRequest) -> Result<DriverTurnOutput, DriverError> {
        let config = mcp_json(
            &req.hub_url,
            &req.bridge_token,
            req.permission_profile,
            Some(&req.run_id),
        );
        let guard = TempFileGuard::write_restricted("bridge-claude-mcp", &config)?;
        let spec = self.build_command_spec(&req, guard.path())?;
        let raw = execute_command_spec_with_hooks(&spec, req.timeout_secs, &req.hooks).await?;
        let parsed = parse_cli_json_output(&raw);
        let confirmed_sid = parsed
            .session_id
            .or_else(|| (!req.session_id.trim().is_empty()).then(|| req.session_id.clone()));
        let usage = parsed.usage.and_then(|usage| {
            // `--fork-session` copies the old session's total into a session the hub never saw.
            let forked =
                req.resume_existing && confirmed_sid.as_deref() != Some(req.session_id.trim());
            let scope = if forked {
                ClaudeCostScope::Unknown
            } else {
                claude_cost_scope(&raw, req.resume_existing)
            };
            scope_claude_cost(usage, scope, confirmed_sid.as_deref())
        });
        Ok(DriverTurnOutput {
            session_id: confirmed_sid,
            summary: parsed.summary,
            raw_stdout: raw,
            usage,
            denied_commands: parsed.denied_commands,
        })
    }
}

/// First Claude Code release whose `-p --resume` turns report the whole session's cost. Earlier
/// ones started the total at zero on every call.
const CLAUDE_SESSION_COST_SINCE: (u64, u64, u64) = (2, 1, 277);

/// What Claude's `total_cost_usd` covers on one turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClaudeCostScope {
    /// This turn only, and the CLI keeps no session total.
    Turn,
    /// The first turn of a session whose total carries over to later turns.
    FirstOfSession,
    /// Every turn of the session so far.
    Session,
    /// A resumed turn from a CLI that did not say which version it is, or a forked session.
    Unknown,
}

fn claude_cost_scope(raw_stdout: &str, resumed: bool) -> ClaudeCostScope {
    let keeps_total = claude_code_version(raw_stdout).map(|v| v >= CLAUDE_SESSION_COST_SINCE);
    match (keeps_total, resumed) {
        (Some(true), true) => ClaudeCostScope::Session,
        (Some(true), false) => ClaudeCostScope::FirstOfSession,
        (Some(false), _) | (None, false) => ClaudeCostScope::Turn,
        (None, true) => ClaudeCostScope::Unknown,
    }
}

/// `claude_code_version` from the stream's `init` line.
fn claude_code_version(raw_stdout: &str) -> Option<(u64, u64, u64)> {
    let init = raw_stdout
        .lines()
        .filter(|line| line.contains("\"claude_code_version\""))
        .filter_map(|line| serde_json::from_str::<Value>(line.trim()).ok())
        .find(|val| val.get("subtype").and_then(Value::as_str) == Some("init"))?;
    let version = init.get("claude_code_version")?.as_str()?;
    let mut parts = version
        .split(['-', '+'])
        .next()?
        .split('.')
        .map(|part| part.parse::<u64>().ok());
    Some((parts.next()??, parts.next()??, parts.next()??))
}

/// Separates a turn's own cost from its session's running total. A zero figure is what the CLI
/// prints when a turn crashed or never reached the API, so it counts as not reported.
fn scope_claude_cost(
    mut usage: RunUsage,
    scope: ClaudeCostScope,
    session_id: Option<&str>,
) -> Option<RunUsage> {
    let reported = usage.cost_usd.take().filter(|cost| cost.0 > 0);
    if matches!(
        scope,
        ClaudeCostScope::Turn | ClaudeCostScope::FirstOfSession
    ) {
        usage.cost_usd = reported;
        usage.cost_is_per_turn = reported.is_some();
    }
    if matches!(
        scope,
        ClaudeCostScope::Session | ClaudeCostScope::FirstOfSession
    ) {
        usage.session_cost = reported
            .zip(session_id)
            .map(|(total_usd, session_id)| SessionCost {
                session_id: session_id.to_string(),
                total_usd,
            });
    }
    (usage != RunUsage::default()).then_some(usage)
}

/// Antigravity CLI driver (`agy --output-format json --sandbox --settings <ro> --print=<prompt>`).
#[derive(Debug, Clone)]
pub struct AgyDriver {
    binary: PathBuf,
    brain_dir: Option<PathBuf>,
}

impl AgyDriver {
    /// Creates a new `AgyDriver` pointing at `binary` (defaults to `"agy"`).
    #[must_use]
    pub fn new(binary: Option<PathBuf>) -> Self {
        Self {
            binary: binary.unwrap_or_else(|| PathBuf::from("agy")),
            brain_dir: None,
        }
    }

    /// Overrides the Antigravity CLI brain directory used for live transcript tailing (useful
    /// in hermetic tests).
    #[must_use]
    pub fn with_brain_dir(mut self, brain_dir: PathBuf) -> Self {
        self.brain_dir = Some(brain_dir);
        self
    }

    /// Builds the exact non-shell subprocess command specification (testable without spawning).
    ///
    /// # Errors
    /// Returns [`DriverError::Precondition`] if an unsupported permission profile is requested.
    pub fn build_command_spec(
        &self,
        req: &DriverTurnRequest,
        settings_path: &Path,
    ) -> Result<CommandSpec, DriverError> {
        if req.prompt.trim().is_empty() {
            return Err(DriverError::Precondition(
                "AgyDriver requires a non-empty prompt".to_string(),
            ));
        }

        let mut args = vec![
            "--output-format".to_string(),
            "json".to_string(),
            "--sandbox".to_string(),
            "--settings".to_string(),
            settings_path.to_string_lossy().to_string(),
            "--disable-slash-commands".to_string(),
        ];
        if req.timeout_secs > 0 {
            args.push("--print-timeout".to_string());
            args.push(format!("{}s", req.timeout_secs));
        }
        args.push("--add-dir".to_string());
        args.push(req.cwd.to_string_lossy().to_string());
        if let Some(git_dir) = crate::worktree::resolve_git_common_dir(&req.cwd) {
            args.push("--add-dir".to_string());
            args.push(git_dir.to_string_lossy().to_string());
        }
        let mut env_overrides = BTreeMap::new();
        if req.permission_profile == PermissionProfile::WorktreeEdit {
            for nm_dir in crate::worktree::resolve_symlinked_node_modules_dirs(&req.cwd) {
                args.push("--add-dir".to_string());
                args.push(nm_dir.to_string_lossy().to_string());
            }
            if let Some(ref target_dir) = req.cargo_target_dir {
                let target_str = target_dir.to_string_lossy().to_string();
                args.push("--add-dir".to_string());
                args.push(target_str.clone());
                env_overrides.insert("CARGO_TARGET_DIR".to_string(), target_str);
            }
            if let Some(ref lease_env) = req.lease_env {
                lease_env.apply_to_env(&mut env_overrides);
            }
        }

        let sid = req.session_id.trim();
        if req.resume_existing && !sid.is_empty() {
            args.push("--resume".to_string());
            args.push(sid.to_string());
        }

        if let Some(model) = req
            .model
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty())
        {
            args.push("--model".to_string());
            args.push(model.to_string());
        }

        let effort_override = req
            .effort
            .as_deref()
            .map(str::trim)
            .filter(|e| !e.is_empty());
        if let Some(effort) = effort_override {
            args.push("--effort".to_string());
            args.push(effort.to_string());
        }

        push_extra_args_filtering_effort(&mut args, &req.extra_args, effort_override.is_some());
        // Go flag parser requires `--print=<prompt>` attached so arbitrary prompts never collide with flags.
        args.push(format!("--print={}", req.prompt));

        Ok(CommandSpec {
            program: self.binary.clone(),
            args,
            cwd: req.cwd.clone(),
            stdin_prompt: String::new(),
            env_overrides,
            nice_level: req.nice_level,
        })
    }
}

#[async_trait]
impl AgentDriver for AgyDriver {
    fn capabilities(&self) -> DriverCapabilities {
        DriverCapabilities {
            runtime: "agy".to_string(),
            supports_resume: true,
            // Not confirmed for a conversation that is gone.
            resume_needs_session: false,
            supports_preassigned_session_id: false,
            // Live-verified via `agy_sandbox_blocks_writes_and_env_leaks_and_resumes`:
            // OS sandbox + ephemeral `--settings` denies all writes, `.env`, and outside reads.
            enforces_read_only: true,
            enforces_strict_mcp_isolation: false,
            supports_stdin_prompt: false,
            max_supported_profile: PermissionProfile::WorktreeEdit,
            // Live tool-call/result events and cumulative token usage are tailed from Agy's
            // `<brain_dir>/<session_id>/.system_generated/logs/transcript.jsonl` during the turn.
            streams_events: true,
            reports_usage: true,
            supports_cancel: true,
            supports_mid_turn_steer: false,
        }
    }

    async fn run_turn(&self, req: DriverTurnRequest) -> Result<DriverTurnOutput, DriverError> {
        let settings_json = build_agy_settings_for_request(&req);
        let mcp_server_name = match req.permission_profile {
            PermissionProfile::ReadReviewReply => "bridge-dispatched",
            PermissionProfile::WorktreeEdit => "bridge-dispatched-edit",
        };
        let guard = TempFileGuard::write_restricted("bridge-agy-settings", &settings_json)?;
        let spec = self.build_command_spec(&req, guard.path())?;

        // Start tailing Agy's transcript.jsonl before spawning so we capture every step and
        // never replay history from prior turns.
        let known_sid = req
            .resume_existing
            .then_some(req.session_id.trim())
            .filter(|s| !s.is_empty());
        let tailer = self.start_tailer(&req, known_sid);

        // Do not forward Agy's final JSON stdout to Claude's `stream-json` parser; live events
        // flow through `hooks.run_events` from the transcript tailer.
        let cmd_hooks = TurnHooks {
            cancel: req.hooks.cancel.clone(),
            stdout_lines: None,
            run_events: None,
            worktree_lock: req.hooks.worktree_lock.clone(),
        };
        let raw = match execute_command_spec_with_hooks(&spec, req.timeout_secs, &cmd_hooks).await {
            Ok(raw) => raw,
            Err(err) => {
                if let Some(t) = tailer {
                    let _ = t.finish(known_sid).await;
                }
                return Err(err);
            }
        };
        let parsed = parse_cli_json_output(&raw);
        let confirmed_sid = parsed
            .session_id
            .clone()
            .or_else(|| (!req.session_id.trim().is_empty()).then(|| req.session_id.clone()));

        // In headless `request-review` mode, any unlisted tool/command hits `Ask`, which causes
        // `agy` to exit 0 immediately with `denied_actions` and an empty `response` before the
        // agent can post its reply. Automatically run one resume recovery turn so the agent
        // finishes and posts its reply instead of leaving the user on read.
        let aborted_on_ask = !parsed.denied_actions.is_empty()
            && parsed
                .summary
                .as_deref()
                .is_none_or(|s| s.trim().is_empty());
        if aborted_on_ask {
            let tailer_outcome = match tailer {
                Some(t) => t.finish(confirmed_sid.as_deref()).await,
                None => crate::agy_stream::AgyTailerOutcome::default(),
            };
            let denied_commands =
                merge_denied_commands(tailer_outcome.denied_commands, parsed.denied_commands);
            let prior_usage = parsed.usage.clone().or(tailer_outcome.usage);
            if let Some(paused) = try_pause_for_tool_approval(
                req.permission_profile,
                confirmed_sid.clone(),
                raw.clone(),
                prior_usage.clone(),
                denied_commands.clone(),
            ) {
                return Ok(paused);
            }
            let denied_summary =
                format_denied_actions_summary(&parsed.denied_actions, &denied_commands);
            return self
                .run_sandbox_recovery_turn(
                    &req,
                    guard.path(),
                    mcp_server_name,
                    &denied_summary,
                    confirmed_sid,
                    known_sid,
                    &cmd_hooks,
                    prior_usage,
                )
                .await;
        }

        let tailer_outcome = match tailer {
            Some(t) => t.finish(confirmed_sid.as_deref()).await,
            None => crate::agy_stream::AgyTailerOutcome::default(),
        };
        let denied_commands =
            merge_denied_commands(tailer_outcome.denied_commands, parsed.denied_commands);
        Ok(DriverTurnOutput {
            session_id: confirmed_sid,
            summary: parsed.summary,
            raw_stdout: raw,
            usage: parsed.usage.or(tailer_outcome.usage),
            denied_commands,
        })
    }
}

fn build_agy_settings_for_request(req: &DriverTurnRequest) -> String {
    let git_common_dir = crate::worktree::resolve_git_common_dir(&req.cwd);
    match req.permission_profile {
        PermissionProfile::ReadReviewReply => {
            build_agy_read_only_settings_json_with_git_dir(&req.cwd, git_common_dir.as_deref())
        }
        PermissionProfile::WorktreeEdit => {
            let mut extra_rw_owned: Vec<PathBuf> = Vec::new();
            if let Some(ref target_dir) = req.cargo_target_dir {
                extra_rw_owned.push(target_dir.clone());
            }
            let mut read_only_owned: Vec<PathBuf> = Vec::new();
            if let Some(ref lease) = req.lease_env {
                push_path_with_canonical(&mut read_only_owned, &lease.shim_dir);
                push_path_with_canonical(&mut read_only_owned, &lease.bridge_bin);
                if let Some(ref sock) = lease.lease_sock {
                    push_socket_path_with_canonical_parent(&mut extra_rw_owned, sock);
                }
            }
            let extra_rw: Vec<&Path> = extra_rw_owned.iter().map(PathBuf::as_path).collect();
            let read_only_paths: Vec<&Path> =
                read_only_owned.iter().map(PathBuf::as_path).collect();
            let toolchains = if req.toolchains.is_empty() {
                DEFAULT_FALLBACK_TOOLCHAINS
            } else {
                req.toolchains.as_slice()
            };
            let settings = build_agy_worktree_edit_settings_json_with_toolchains(
                &req.cwd,
                git_common_dir.as_deref(),
                req.allow_approval_gated_merge,
                &extra_rw,
                toolchains,
                &req.extra_allowed_commands,
            );
            add_agy_read_only_dirs(settings, &read_only_paths)
        }
    }
}

fn push_unique_path(dest: &mut Vec<PathBuf>, path: PathBuf) {
    if !dest.iter().any(|existing| existing == &path) {
        dest.push(path);
    }
}

fn push_path_with_canonical(dest: &mut Vec<PathBuf>, path: &Path) {
    push_unique_path(dest, path.to_path_buf());
    if let Ok(canon) = std::fs::canonicalize(path) {
        push_unique_path(dest, canon);
    }
}

fn push_socket_path_with_canonical_parent(dest: &mut Vec<PathBuf>, sock: &Path) {
    push_unique_path(dest, sock.to_path_buf());
    if let (Some(parent), Some(name)) = (sock.parent(), sock.file_name())
        && let Ok(canon_parent) = std::fs::canonicalize(parent)
    {
        push_unique_path(dest, canon_parent.join(name));
    }
}

/// Appends read-only `read_file(<dir>)` allow rules without granting write access so sandboxed
/// turns can invoke transparent build-lease shims without modifying them.
fn add_agy_read_only_dirs(settings_json: String, extra_ro_dirs: &[&Path]) -> String {
    if extra_ro_dirs.is_empty() {
        return settings_json;
    }
    let Ok(mut val) = serde_json::from_str::<Value>(&settings_json) else {
        return settings_json;
    };
    if let Some(allow) = val
        .get_mut("permissions")
        .and_then(|p| p.get_mut("allow"))
        .and_then(Value::as_array_mut)
    {
        for dir in extra_ro_dirs {
            let rule = Value::String(format!("read_file({})", dir.to_string_lossy()));
            if !allow.contains(&rule) {
                allow.push(rule);
            }
        }
    }
    val.to_string()
}

impl AgyDriver {
    fn start_tailer(
        &self,
        req: &DriverTurnRequest,
        known_sid: Option<&str>,
    ) -> Option<crate::agy_stream::AgyTranscriptTailer> {
        let brain = self
            .brain_dir
            .clone()
            .or_else(crate::agy_stream::default_agy_brain_dir)?;
        let fp = crate::agy_stream::prompt_fingerprint(&req.prompt, &req.scope_key);
        Some(crate::agy_stream::AgyTranscriptTailer::start(
            brain,
            known_sid,
            fp,
            req.cwd.clone(),
            req.hooks.run_events.clone(),
        ))
    }
}

fn merge_denied_commands(mut primary: Vec<String>, extra: Vec<String>) -> Vec<String> {
    for cmd in extra {
        if !primary.contains(&cmd) {
            primary.push(cmd);
        }
    }
    primary
}

fn try_pause_for_tool_approval(
    profile: PermissionProfile,
    session_id: Option<String>,
    raw_stdout: String,
    usage: Option<RunUsage>,
    denied_commands: Vec<String>,
) -> Option<DriverTurnOutput> {
    if profile != PermissionProfile::WorktreeEdit {
        return None;
    }
    let approvable: Vec<String> = denied_commands
        .iter()
        .filter_map(|cmd| extract_approvable_command(cmd))
        .collect();
    if approvable.is_empty() {
        return None;
    }
    Some(DriverTurnOutput {
        session_id,
        summary: Some(format!(
            "Waiting for approval to run: {}",
            approvable.join(", ")
        )),
        raw_stdout,
        usage,
        denied_commands,
    })
}

fn combine_opt_i64(a: Option<i64>, b: Option<i64>) -> Option<i64> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.saturating_add(y)),
        (Some(x), None) | (None, Some(x)) => Some(x),
        (None, None) => None,
    }
}

fn combine_run_usage(prior: Option<RunUsage>, next: Option<RunUsage>) -> Option<RunUsage> {
    match (prior, next) {
        (None, None) => None,
        // Recovery ran without reporting usage: preserve observed primary tokens, but never emit
        // an under-counted per-turn cost or a stale pre-recovery session total.
        (Some(a), None) => Some(RunUsage {
            input_tokens: a.input_tokens,
            output_tokens: a.output_tokens,
            cache_read_tokens: a.cache_read_tokens,
            cost_usd: None,
            cost_is_per_turn: false,
            session_cost: None,
        }),
        // Primary reported no usage: keep recovery tokens and latest post-recovery session total,
        // but omit per-turn cost because the primary turn's spend is unknown.
        (None, Some(b)) => Some(RunUsage {
            input_tokens: b.input_tokens,
            output_tokens: b.output_tokens,
            cache_read_tokens: b.cache_read_tokens,
            cost_usd: None,
            cost_is_per_turn: false,
            session_cost: b.session_cost,
        }),
        (Some(a), Some(b)) => {
            let (cost_usd, cost_is_per_turn) = match (
                a.cost_is_per_turn,
                b.cost_is_per_turn,
                a.cost_usd,
                b.cost_usd,
            ) {
                (true, true, Some(ca), Some(cb)) => {
                    (Some(bridge_core::UsdCost(ca.0.saturating_add(cb.0))), true)
                }
                _ => (None, false),
            };
            Some(RunUsage {
                input_tokens: combine_opt_i64(a.input_tokens, b.input_tokens),
                output_tokens: combine_opt_i64(a.output_tokens, b.output_tokens),
                cache_read_tokens: combine_opt_i64(a.cache_read_tokens, b.cache_read_tokens),
                cost_usd,
                cost_is_per_turn,
                session_cost: b.session_cost,
            })
        }
    }
}

fn is_generic_bash_denied_action(entry: &str) -> bool {
    let trimmed = entry.trim();
    trimmed.eq_ignore_ascii_case("Bash: command")
        || trimmed.eq_ignore_ascii_case("Bash")
        || trimmed.eq_ignore_ascii_case("run_command: command")
        || trimmed.eq_ignore_ascii_case("run_command")
}

fn compact_command_preview(cmd: &str, max_chars: usize) -> String {
    // Redact secrets BEFORE clipping so credential prefixes are never sliced before matching.
    let redacted = bridge_core::redact_secrets(cmd);
    let single_line: String = redacted.split_whitespace().collect::<Vec<_>>().join(" ");
    if single_line.chars().count() <= max_chars {
        return single_line;
    }
    let mut clipped: String = single_line
        .chars()
        .take(max_chars.saturating_sub(1))
        .collect();
    clipped.push('…');
    clipped
}

fn format_denied_actions_summary(denied_actions: &[String], denied_commands: &[String]) -> String {
    let mut parts: Vec<String> = denied_actions
        .iter()
        .filter(|entry| denied_commands.is_empty() || !is_generic_bash_denied_action(entry))
        .map(|entry| compact_command_preview(entry, 160))
        .filter(|s| !s.is_empty())
        .collect();
    for cmd in denied_commands {
        let formatted = format!("Bash: {}", compact_command_preview(cmd, 140));
        if !parts.iter().any(|existing| existing == &formatted) {
            parts.push(formatted);
        }
    }
    compact_command_preview(&parts.join("; "), MAX_FAILURE_CHARS)
}

impl AgyDriver {
    /// Used only for `ReadReviewReply` and `WorktreeEdit` turns. Voice call sessions run via
    /// [`crate::call_session_agy::AgyCallSession`] (`agy acp`) and never ask the model to call
    /// `bridge_post`.
    #[allow(clippy::too_many_arguments)]
    async fn run_sandbox_recovery_turn(
        &self,
        req: &DriverTurnRequest,
        settings_path: &Path,
        mcp_server_name: &str,
        denied_summary: &str,
        confirmed_sid: Option<String>,
        _known_sid: Option<&str>,
        cmd_hooks: &TurnHooks,
        prior_usage: Option<RunUsage>,
    ) -> Result<DriverTurnOutput, DriverError> {
        let Some(ref sid) = confirmed_sid else {
            return Err(DriverError::NonZeroExit {
                code: Some(0),
                stderr: format!("agy turn aborted on denied_actions: {denied_summary}"),
            });
        };
        let mut recovery_req = req.clone();
        recovery_req.session_id = sid.clone();
        recovery_req.resume_existing = true;
        recovery_req.prompt = format!(
            "[SANDBOX RECOVERY]\n\
             Your previous tool call was blocked by the {} sandbox ({denied_summary}).\n\
             Do NOT retry that blocked command or any disallowed shell chain (`&&`, `|`, etc.).\n\
             Using only permitted tools and the `{mcp_server_name}` MCP server, \
             finish answering the user and call `bridge_post` right now to project='{}', channel='{}'.",
            req.permission_profile, req.project_slug, req.reply_channel
        );
        let rec_spec = self.build_command_spec(&recovery_req, settings_path)?;
        // Tail the resumed transcript from its current EOF so Run Inspector streams recovery
        // steps live and denied shell commands are captured for approval pause or diagnostics.
        let tailer = self.start_tailer(&recovery_req, Some(sid));
        let rec_raw =
            match execute_command_spec_with_hooks(&rec_spec, req.timeout_secs, cmd_hooks).await {
                Ok(raw) => raw,
                Err(err) => {
                    if let Some(t) = tailer {
                        let _ = t.finish(Some(sid)).await;
                    }
                    return Err(err);
                }
            };
        let rec_parsed = parse_cli_json_output(&rec_raw);
        let rec_sid = rec_parsed.session_id.or(confirmed_sid);
        let rec_tailer_outcome = match tailer {
            Some(t) => t.finish(rec_sid.as_deref()).await,
            None => crate::agy_stream::AgyTailerOutcome::default(),
        };
        let rec_denied_commands = merge_denied_commands(
            rec_tailer_outcome.denied_commands,
            rec_parsed.denied_commands,
        );
        let combined_usage =
            combine_run_usage(prior_usage, rec_parsed.usage.or(rec_tailer_outcome.usage));
        let still_aborted = !rec_parsed.denied_actions.is_empty()
            && rec_parsed
                .summary
                .as_deref()
                .is_none_or(|s| s.trim().is_empty());
        if still_aborted {
            if let Some(paused) = try_pause_for_tool_approval(
                req.permission_profile,
                rec_sid,
                rec_raw,
                combined_usage,
                rec_denied_commands.clone(),
            ) {
                return Ok(paused);
            }
            let detail =
                format_denied_actions_summary(&rec_parsed.denied_actions, &rec_denied_commands);
            return Err(DriverError::NonZeroExit {
                code: Some(0),
                stderr: format!("agy turn aborted on denied_actions even after recovery: {detail}"),
            });
        }
        Ok(DriverTurnOutput {
            session_id: rec_sid,
            summary: rec_parsed.summary,
            raw_stdout: rec_raw,
            usage: combined_usage,
            denied_commands: rec_denied_commands,
        })
    }
}

/// Deterministic in-process mock driver for hermetic unit and end-to-end runner tests.
#[derive(Debug, Default)]
pub struct MockDriver {
    supports_preassigned: bool,
    calls: Mutex<Vec<DriverTurnRequest>>,
    next_error: Mutex<Option<String>>,
    delay: Mutex<Option<Duration>>,
}

impl MockDriver {
    /// Creates a new `MockDriver`.
    #[must_use]
    pub fn new(supports_preassigned: bool) -> Self {
        Self {
            supports_preassigned,
            calls: Mutex::new(Vec::new()),
            next_error: Mutex::new(None),
            delay: Mutex::new(None),
        }
    }

    /// Configures the next turn to fail with `message`.
    pub fn fail_next(&self, message: impl Into<String>) {
        if let Ok(mut guard) = self.next_error.lock() {
            *guard = Some(message.into());
        }
    }

    /// Configures an artificial execution delay per turn (e.g. for concurrency/coalescing tests).
    pub fn set_delay(&self, delay: Option<Duration>) {
        if let Ok(mut guard) = self.delay.lock() {
            *guard = delay;
        }
    }

    /// Returns all recorded [`DriverTurnRequest`] invocations.
    #[must_use]
    pub fn recorded_calls(&self) -> Vec<DriverTurnRequest> {
        self.calls
            .lock()
            .map_or_else(|_| Vec::new(), |guard| guard.clone())
    }
}

#[async_trait]
impl AgentDriver for MockDriver {
    fn capabilities(&self) -> DriverCapabilities {
        DriverCapabilities {
            runtime: "mock".to_string(),
            supports_resume: true,
            resume_needs_session: true,
            supports_preassigned_session_id: self.supports_preassigned,
            enforces_read_only: true,
            enforces_strict_mcp_isolation: true,
            supports_stdin_prompt: true,
            max_supported_profile: PermissionProfile::WorktreeEdit,
            streams_events: true,
            reports_usage: true,
            supports_cancel: true,
            supports_mid_turn_steer: false,
        }
    }

    async fn run_turn(&self, req: DriverTurnRequest) -> Result<DriverTurnOutput, DriverError> {
        if let Ok(mut guard) = self.calls.lock() {
            guard.push(req.clone());
        }
        // Emit Claude-shaped stream-json lines so the runner's live event path is exercised.
        if let Some(ref lines) = req.hooks.stdout_lines {
            let _ = lines.send(MOCK_TOOL_USE_LINE.to_string());
            let _ = lines.send(MOCK_TOOL_RESULT_LINE.to_string());
        }
        let sleep_dur = self.delay.lock().ok().and_then(|g| *g);
        if let Some(dur) = sleep_dur {
            let mut cancel = req.hooks.cancel.clone();
            tokio::select! {
                () = tokio::time::sleep(dur) => {}
                () = wait_for_cancel(cancel.as_mut()) => return Err(DriverError::Cancelled),
            }
        }
        if let Some(ref lines) = req.hooks.stdout_lines {
            let _ = lines.send(MOCK_RESULT_LINE.to_string());
        }
        let forced_err = self.next_error.lock().ok().and_then(|mut g| g.take());
        if let Some(err) = forced_err {
            return Err(DriverError::NonZeroExit {
                code: Some(1),
                stderr: err,
            });
        }
        let sid = if req.session_id.trim().is_empty() {
            format!("mock-sess-{}", Uuid::new_v4())
        } else {
            req.session_id.clone()
        };
        Ok(DriverTurnOutput {
            session_id: Some(sid),
            summary: Some(format!(
                "mock turn ok for {} in {}",
                req.agent_id, req.scope_key
            )),
            raw_stdout: r#"{"ok":true}"#.to_string(),
            usage: Some(RunUsage {
                input_tokens: Some(120),
                output_tokens: Some(30),
                cache_read_tokens: None,
                cost_usd: Some(UsdCost::from_usd(0.001)),
                cost_is_per_turn: true,
                session_cost: None,
            }),
            denied_commands: Vec::new(),
        })
    }
}

const MOCK_TOOL_USE_LINE: &str = r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Checking the tests."},{"type":"tool_use","id":"mock-1","name":"Bash","input":{"command":"cargo test -p bridge-store"}}]}}"#;
const MOCK_TOOL_RESULT_LINE: &str = r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"mock-1","is_error":false,"content":"test result: ok"}]}}"#;
const MOCK_RESULT_LINE: &str = r#"{"type":"result","subtype":"success","is_error":false,"result":"done","usage":{"input_tokens":120,"output_tokens":30},"total_cost_usd":0.001}"#;

/// Resolves once `cancel` flips to `true`; never resolves when there is no cancel hook or the
/// sender is gone without cancelling.
pub(crate) async fn wait_for_cancel(cancel: Option<&mut tokio::sync::watch::Receiver<bool>>) {
    let Some(rx) = cancel else {
        return std::future::pending().await;
    };
    loop {
        if *rx.borrow_and_update() {
            return;
        }
        if rx.changed().await.is_err() {
            return std::future::pending().await;
        }
    }
}

/// Instantiates the concrete [`AgentDriver`] for an [`AgentDispatchConfig`].
#[must_use]
pub fn driver_for_agent(agent: &AgentDispatchConfig) -> Arc<dyn AgentDriver> {
    match agent.runtime {
        crate::config::DriverRuntime::Claude => Arc::new(ClaudeDriver::new(agent.binary.clone())),
        crate::config::DriverRuntime::Agy => Arc::new(AgyDriver::new(agent.binary.clone())),
        crate::config::DriverRuntime::Mock => Arc::new(MockDriver::new(true)),
    }
}

/// Parsed session ID, short summary, and any denied tool actions extracted from CLI stdout JSON.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedCliOutput {
    /// Extracted `session_id` or `conversation_id`, if present.
    pub session_id: Option<String>,
    /// Short human-readable summary excerpt, if present.
    pub summary: Option<String>,
    /// Concise descriptions of any `denied_actions` reported by the CLI (e.g. `agy` headless `Ask` aborts).
    pub denied_actions: Vec<String>,
    /// Raw shell commands reported in `permission_denials` / `denied_actions` by the CLI.
    pub denied_commands: Vec<String>,
    /// Token/cost usage from the final result document, when present.
    pub usage: Option<RunUsage>,
}

/// Reads `usage` / `total_cost_usd` from a CLI result document (Claude `result` shape; other
/// CLIs only when they use the same keys). Returns `None` when nothing is reported.
///
/// The cost is passed on as printed. On a resumed Claude turn it can cover the whole session, which
/// [`ClaudeDriver`] sorts out.
#[must_use]
pub fn usage_from_result(val: &Value) -> Option<RunUsage> {
    let usage = val.get("usage");
    let tokens = |key: &str| usage.and_then(|u| u.get(key)).and_then(Value::as_i64);
    let cost = val
        .get("total_cost_usd")
        .or_else(|| val.get("cost_usd"))
        .and_then(Value::as_f64)
        .map(UsdCost::from_usd);
    let out = RunUsage {
        input_tokens: tokens("input_tokens"),
        output_tokens: tokens("output_tokens"),
        cache_read_tokens: tokens("cache_read_input_tokens"),
        cost_usd: cost,
        cost_is_per_turn: false,
        session_cost: None,
    };
    (out != RunUsage::default()).then_some(out)
}

/// Extracts `session_id`/`conversation_id`, summary, and `denied_actions` from CLI JSON output without panicking.
#[must_use]
pub fn parse_cli_json_output(raw_stdout: &str) -> ParsedCliOutput {
    let trimmed = raw_stdout.trim();
    if trimmed.is_empty() {
        return ParsedCliOutput {
            session_id: None,
            summary: None,
            denied_actions: Vec::new(),
            denied_commands: Vec::new(),
            usage: None,
        };
    }

    // Try full-document JSON first, then fall back to the last JSON line (NDJSON / banner noise).
    let parsed_val: Option<Value> = serde_json::from_str::<Value>(trimmed).ok().or_else(|| {
        trimmed
            .lines()
            .rev()
            .find_map(|line| serde_json::from_str::<Value>(line.trim()).ok())
    });

    let Some(val) = parsed_val else {
        let excerpt: String = trimmed.chars().take(200).collect();
        return ParsedCliOutput {
            session_id: None,
            summary: (!excerpt.is_empty()).then_some(excerpt),
            denied_actions: Vec::new(),
            denied_commands: Vec::new(),
            usage: None,
        };
    };

    let session_id = [
        "session_id",
        "sessionId",
        "conversation_id",
        "conversationId",
    ]
    .into_iter()
    .find_map(|key| {
        val.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
    });

    let summary = ["result", "response", "text", "message"]
        .into_iter()
        .find_map(|key| {
            val.get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| s.chars().take(240).collect::<String>())
        });

    let denied_actions = val
        .get("denied_actions")
        .and_then(Value::as_array)
        .map_or_else(Vec::new, |items| {
            items
                .iter()
                .filter_map(|entry| {
                    if let Some(s) = entry.as_str() {
                        let t = s.trim();
                        return (!t.is_empty()).then(|| t.chars().take(160).collect());
                    }
                    let tool = entry
                        .get("display_name")
                        .or_else(|| entry.get("tool"))
                        .or_else(|| entry.get("tool_name"))
                        .or_else(|| entry.get("name"))
                        .and_then(Value::as_str)
                        .map_or("tool", str::trim);
                    let detail = entry
                        .get("command")
                        .or_else(|| entry.get("target"))
                        .or_else(|| entry.get("action"))
                        .or_else(|| entry.get("description"))
                        .or_else(|| entry.get("reason"))
                        .or_else(|| entry.get("detail"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    let text = detail.map_or_else(
                        || tool.to_string(),
                        |d| format!("{tool}: {}", d.chars().take(140).collect::<String>()),
                    );
                    Some(text)
                })
                .collect()
        });

    let denied_commands = extract_denied_commands_from_json(&val);

    ParsedCliOutput {
        session_id,
        summary,
        denied_actions,
        denied_commands,
        usage: usage_from_result(&val),
    }
}

fn extract_denied_commands_from_json(val: &Value) -> Vec<String> {
    let mut denied_commands = Vec::new();
    if let Some(items) = val.get("denied_actions").and_then(Value::as_array) {
        for entry in items {
            if let Some(cmd) = entry
                .get("command")
                .or_else(|| entry.get("tool_input").and_then(|ti| ti.get("command")))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                && !denied_commands.iter().any(|existing| existing == cmd)
            {
                denied_commands.push(cmd.to_string());
            }
        }
    }
    if let Some(items) = val.get("permission_denials").and_then(Value::as_array) {
        for entry in items {
            let is_bash = entry
                .get("tool_name")
                .or_else(|| entry.get("tool"))
                .and_then(Value::as_str)
                .is_none_or(|t| {
                    t.eq_ignore_ascii_case("bash") || t.eq_ignore_ascii_case("run_command")
                });
            if is_bash
                && let Some(cmd) = entry
                    .get("tool_input")
                    .and_then(|ti| ti.get("command").or_else(|| ti.get("CommandLine")))
                    .or_else(|| entry.get("command"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                && !denied_commands.iter().any(|existing| existing == cmd)
            {
                denied_commands.push(cmd.to_string());
            }
        }
    }
    denied_commands
}

pub(crate) async fn read_bounded<R: tokio::io::AsyncRead + Unpin>(mut reader: R) -> String {
    let mut buf = Vec::new();
    let mut chunk = [0_u8; 4_096];
    while let Ok(n) = reader.read(&mut chunk).await {
        if n == 0 {
            break;
        }
        let remaining = MAX_CAPTURE_BYTES.saturating_sub(buf.len());
        if remaining > 0 {
            let take = n.min(remaining);
            buf.extend_from_slice(&chunk[..take]);
        }
    }
    String::from_utf8_lossy(&buf).into_owned()
}

/// The stream-json line that says how the account's usage limits stand.
const LIMIT_EVENT: &str = "rate_limit_event";

/// Longest single stdout line forwarded to the live event stream; longer lines are cut.
const MAX_STREAM_LINE_BYTES: usize = 256 * 1024;

/// Like [`read_bounded`], but also forwards each complete line to `lines` as it arrives.
async fn read_bounded_streaming<R: tokio::io::AsyncRead + Unpin>(
    mut reader: R,
    lines: tokio::sync::mpsc::UnboundedSender<String>,
) -> String {
    let mut buf = Vec::new();
    let mut pending: Vec<u8> = Vec::new();
    // The result comes on the last line, which must survive when a long turn exceeds the cap.
    let mut last = String::new();
    // So must the latest word on usage limits, which says why such a turn was refused.
    let mut limits = String::new();
    let mut cut = false;
    let mut chunk = [0_u8; 4_096];
    while let Ok(n) = reader.read(&mut chunk).await {
        if n == 0 {
            break;
        }
        let remaining = MAX_CAPTURE_BYTES.saturating_sub(buf.len());
        if remaining > 0 {
            buf.extend_from_slice(&chunk[..n.min(remaining)]);
        }
        cut |= n > remaining;
        for &b in &chunk[..n] {
            if b == b'\n' {
                last = String::from_utf8_lossy(&pending).into_owned();
                if last.contains(LIMIT_EVENT) {
                    limits.clone_from(&last);
                }
                let _ = lines.send(last.clone());
                pending.clear();
            } else if pending.len() < MAX_STREAM_LINE_BYTES {
                pending.push(b);
            }
        }
    }
    if !pending.is_empty() {
        last = String::from_utf8_lossy(&pending).into_owned();
        let _ = lines.send(last.clone());
    }
    let mut out = String::from_utf8_lossy(&buf).into_owned();
    if cut {
        for line in [&limits, &last] {
            out.push('\n');
            out.push_str(line);
        }
    }
    out
}

/// Grace period between SIGTERM and SIGKILL when an operator cancels a turn.
const CANCEL_GRACE: Duration = Duration::from_secs(5);

/// SIGTERM the whole process group, wait up to [`CANCEL_GRACE`], then SIGKILL.
async fn graceful_terminate(child: &mut tokio::process::Child, pgid: Option<u32>) {
    #[cfg(unix)]
    if let Some(pid) = pgid {
        let _ = Command::new("/bin/kill")
            .args(["-TERM", "--", &format!("-{pid}")])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;
        if tokio::time::timeout(CANCEL_GRACE, child.wait())
            .await
            .is_ok()
        {
            // Leader exited; still sweep any stragglers left in the group.
            terminate_process_group(child, pgid).await;
            return;
        }
    }
    terminate_process_group(child, pgid).await;
}

pub(crate) async fn terminate_process_group(child: &mut tokio::process::Child, pgid: Option<u32>) {
    #[cfg(unix)]
    if let Some(pid) = pgid {
        let _ = Command::new("/bin/kill")
            .args(["-KILL", "--", &format!("-{pid}")])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;
    }
    let _ = child.kill().await;
    let _ = child.wait().await;
    #[cfg(unix)]
    if let Some(pid) = pgid {
        let _ = tokio::task::spawn_blocking(move || {
            let _ = crate::worktree::terminate_and_wait_process_group(
                pid,
                Duration::ZERO,
                Duration::from_secs(2),
            );
        })
        .await;
    }
    #[cfg(not(unix))]
    let _ = pgid;
}

/// Sweeps any background processes left in `pgid` after the leader exited on its own.
async fn sweep_process_group_after_exit(pgid: Option<u32>, leader_lstart: Option<&str>) {
    #[cfg(unix)]
    if let Some(pid) = pgid {
        let expected = leader_lstart.map(ToString::to_string);
        let _ = tokio::task::spawn_blocking(move || {
            if crate::worktree::process_group_matches_recorded(pid, expected.as_deref()) {
                let _ = crate::worktree::terminate_and_wait_process_group(
                    pid,
                    Duration::from_millis(200),
                    Duration::from_secs(2),
                );
            }
        })
        .await;
    }
    #[cfg(not(unix))]
    let _ = (pgid, leader_lstart);
}

/// Best-effort kills the entire spawned process group if the turn future is aborted/dropped before
/// normal waiting or explicit termination runs (`tokio::process::Child::kill_on_drop` only kills
/// the direct child PID, which can leave grandchild commands editing a worktree).
struct ProcessGroupKillGuard {
    pgid: Option<u32>,
    armed: bool,
}

impl ProcessGroupKillGuard {
    const fn new(pgid: Option<u32>) -> Self {
        Self { pgid, armed: true }
    }

    const fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for ProcessGroupKillGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        #[cfg(unix)]
        if let Some(pid) = self.pgid {
            let _ = std::process::Command::new("/bin/kill")
                .args(["-KILL", "--", &format!("-{pid}")])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}

/// Minimal non-secret environment variables forwarded to spawned CLI driver processes.
///
/// Using an explicit allow-list (`env_clear()` + allow-list) ensures secrets present in the
/// parent Hub process (such as `DISCORD_BOT_TOKEN`, `BRIDGE_TOKEN`, broker keys, or database
/// passwords sourced from `.env`) are NEVER inherited by routed agent turns or their MCP plugins.
const ALLOWED_CHILD_ENV_KEYS: &[&str] = &[
    "HOME",
    "USER",
    "LOGNAME",
    "PATH",
    "SHELL",
    "TERM",
    "LANG",
    "TMPDIR",
    "SSH_AUTH_SOCK",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_CACHE_HOME",
    "XDG_STATE_HOME",
    "COLORTERM",
    "NO_COLOR",
];

fn configure_sanitized_env(cmd: &mut Command) {
    cmd.env_clear();
    for (key, val) in std::env::vars_os() {
        let Some(k) = key.to_str() else {
            continue;
        };
        if ALLOWED_CHILD_ENV_KEYS.contains(&k) || k.starts_with("LC_") {
            cmd.env(k, val);
        }
    }
}

/// Spawns `spec` without a shell in its own process group, feeds `stdin_prompt` over stdin,
/// clears parent secrets from the child environment, enforces a single wall-clock timeout
/// covering stdin write, child execution, and stdout/stderr draining, and terminates the entire
/// process group on timeout or error.
///
/// # Errors
/// Returns [`DriverError::Io`], [`DriverError::TimedOut`], or [`DriverError::NonZeroExit`].
pub async fn execute_command_spec(
    spec: &CommandSpec,
    timeout_secs: u64,
) -> Result<String, DriverError> {
    execute_command_spec_with_hooks(spec, timeout_secs, &TurnHooks::default()).await
}

#[cfg(unix)]
const UNIX_NICE_BIN: &str = "/usr/bin/nice";

pub(crate) fn build_spawn_command(spec: &CommandSpec) -> Command {
    #[cfg(unix)]
    let mut cmd = if let Some(level) = spec.nice_level.filter(|&n| n > 0)
        && Path::new(UNIX_NICE_BIN).is_file()
    {
        let mut c = Command::new(UNIX_NICE_BIN);
        c.arg("-n")
            .arg(level.min(20).to_string())
            .arg(&spec.program);
        c
    } else {
        Command::new(&spec.program)
    };
    #[cfg(not(unix))]
    let mut cmd = Command::new(&spec.program);

    configure_sanitized_env(&mut cmd);
    for (k, v) in &spec.env_overrides {
        cmd.env(k, v);
    }
    cmd.args(&spec.args)
        .current_dir(&spec.cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    {
        cmd.process_group(0);
    }
    cmd
}

fn spawn_sanitized_process_group(
    spec: &CommandSpec,
) -> Result<(tokio::process::Child, ProcessGroupKillGuard), DriverError> {
    let mut cmd = build_spawn_command(spec);
    let child = cmd.spawn().map_err(|source| DriverError::Io {
        context: format!("spawn '{}'", spec.program.display()),
        source,
    })?;
    let pg_guard = ProcessGroupKillGuard::new(child.id());
    Ok((child, pg_guard))
}

fn spawn_record_worktree_lock_pgid(
    pgid: Option<u32>,
    worktree_lock: Option<crate::worktree::WorktreeLockHandle>,
) -> tokio::task::JoinHandle<Option<String>> {
    tokio::task::spawn_blocking(move || {
        let group_id = pgid?;
        let leader_lstart = crate::worktree::process_start_time(group_id);
        if let Some(lock) = worktree_lock {
            lock.record_process_group(group_id, leader_lstart.as_deref());
        }
        leader_lstart
    })
}

fn clear_worktree_lock_pgid(hooks: &TurnHooks) {
    if let Some(lock) = hooks.worktree_lock.as_ref() {
        lock.clear_process_group();
    }
}

/// [`execute_command_spec`] plus live hooks: each stdout line is forwarded to
/// `hooks.stdout_lines`, and when `hooks.cancel` flips to `true` the process group gets SIGTERM,
/// then SIGKILL after a short grace period, and the call returns [`DriverError::Cancelled`].
///
/// # Errors
/// Returns [`DriverError::Io`], [`DriverError::TimedOut`], [`DriverError::Cancelled`], or
/// [`DriverError::NonZeroExit`].
pub async fn execute_command_spec_with_hooks(
    spec: &CommandSpec,
    timeout_secs: u64,
    hooks: &TurnHooks,
) -> Result<String, DriverError> {
    let (mut child, mut pg_guard) = spawn_sanitized_process_group(spec)?;
    let pgid = child.id();

    let stdin_pipe = child.stdin.take();
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();

    let line_tx = hooks.stdout_lines.clone();
    let mut stdout_task = tokio::spawn(async move {
        match (stdout_pipe, line_tx) {
            (Some(r), Some(tx)) => read_bounded_streaming(r, tx).await,
            (Some(r), None) => read_bounded(r).await,
            (None, _) => String::new(),
        }
    });
    let mut stderr_task = tokio::spawn(async move {
        match stderr_pipe {
            Some(r) => read_bounded(r).await,
            None => String::new(),
        }
    });
    let lstart_task = spawn_record_worktree_lock_pgid(pgid, hooks.worktree_lock.clone());

    let prompt_bytes = spec.stdin_prompt.as_bytes();
    let full_turn = async {
        // A write fails when the child exits or closes stdin with the prompt unread. Its exit status
        // and output say why, so a failed exit is reported ahead of this error.
        let written = match stdin_pipe {
            Some(stdin) => write_prompt(stdin, prompt_bytes).await,
            None => Ok(()),
        };
        let status = child.wait().await.map_err(|source| DriverError::Io {
            context: "wait for driver process".to_string(),
            source,
        })?;
        let stdout = (&mut stdout_task).await.unwrap_or_default();
        let stderr = (&mut stderr_task).await.unwrap_or_default();
        Ok::<_, DriverError>((status, stdout, stderr, written))
    };

    let timed = async {
        if timeout_secs == 0 {
            Ok(full_turn.await)
        } else {
            tokio::time::timeout(Duration::from_secs(timeout_secs), full_turn).await
        }
    };
    let mut cancel = hooks.cancel.clone();
    let outcome = tokio::select! {
        res = timed => Some(res),
        () = wait_for_cancel(cancel.as_mut()) => None,
    };
    let Some(outcome) = outcome else {
        graceful_terminate(&mut child, pgid).await;
        pg_guard.disarm();
        let _ = lstart_task.await;
        clear_worktree_lock_pgid(hooks);
        stdout_task.abort();
        stderr_task.abort();
        return Err(DriverError::Cancelled);
    };
    let (status, stdout, stderr, written) = match outcome {
        Ok(Ok(res)) => {
            let leader_lstart = lstart_task.await.ok().flatten();
            sweep_process_group_after_exit(pgid, leader_lstart.as_deref()).await;
            pg_guard.disarm();
            clear_worktree_lock_pgid(hooks);
            res
        }
        Ok(Err(err)) => {
            terminate_process_group(&mut child, pgid).await;
            pg_guard.disarm();
            let _ = lstart_task.await;
            clear_worktree_lock_pgid(hooks);
            stdout_task.abort();
            stderr_task.abort();
            return Err(err);
        }
        Err(_) => {
            terminate_process_group(&mut child, pgid).await;
            pg_guard.disarm();
            let _ = lstart_task.await;
            clear_worktree_lock_pgid(hooks);
            stdout_task.abort();
            stderr_task.abort();
            return Err(DriverError::TimedOut { timeout_secs });
        }
    };

    if !status.success() {
        if let Some(limit) = refused_by_limit(&stdout, now_utc()) {
            return Err(DriverError::UsageLimited(limit));
        }
        return Err(DriverError::NonZeroExit {
            code: status.code(),
            stderr: failure_detail(&stdout, &stderr),
        });
    }
    // A clean exit without the whole prompt is not a finished turn.
    written.map_err(|source| DriverError::Io {
        context: "write prompt to child stdin".to_string(),
        source,
    })?;

    Ok(stdout)
}

/// Writes the whole prompt, then closes stdin so the child sees its end.
async fn write_prompt(mut stdin: ChildStdin, prompt: &[u8]) -> std::io::Result<()> {
    stdin.write_all(prompt).await?;
    let _ = stdin.shutdown().await;
    Ok(())
}

/// The longest usage limits are weekly. A reset further off than this is not believed.
const LONGEST_LIMIT_SECS: i64 = 8 * 24 * 60 * 60;

/// The usage limit a failed Claude turn was refused over, with a reset still to come. Claude Code
/// prints a `rate_limit_event` whenever the state of the account's limits changes, so the last one
/// says how they stood when the turn ended:
///
/// ```json
/// {"type":"rate_limit_event","rate_limit_info":{"status":"rejected","resetsAt":1798534662,
///  "rateLimitType":"five_hour","isUsingOverage":false}}
/// ```
///
/// Without a reset time the failure is treated like any other.
pub(crate) fn refused_by_limit(stdout: &str, now: Timestamp) -> Option<UsageLimit> {
    let parse = |line: &str| serde_json::from_str::<Value>(line.trim()).ok();
    let is_type = |val: &Value, kind: &str| val.get("type").and_then(Value::as_str) == Some(kind);
    let result = stdout
        .lines()
        .rev()
        .filter(|line| line.contains("\"result\""))
        .filter_map(parse)
        .find(|val| is_type(val, "result"))?;
    if result.get("is_error").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    let event = stdout
        .lines()
        .rev()
        .filter(|line| line.contains(LIMIT_EVENT))
        .filter_map(parse)
        .find(|val| is_type(val, LIMIT_EVENT))?;
    let info = event.get("rate_limit_info")?;
    // Past the limit, a plan with extra usage turned on keeps going.
    if info.get("status").and_then(Value::as_str) != Some("rejected")
        || info.get("isUsingOverage").and_then(Value::as_bool) == Some(true)
    {
        return None;
    }
    let resets_at = info.get("resetsAt").and_then(Value::as_i64)?;
    let wait = resets_at.checked_sub(now.as_second())?;
    if !(1..=LONGEST_LIMIT_SECS).contains(&wait) {
        return None;
    }
    let name = info
        .get("rateLimitType")
        .and_then(Value::as_str)
        .filter(|name| {
            name.len() <= 64 && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        })
        .unwrap_or("unnamed");
    Some(UsageLimit {
        name: name.to_string(),
        resets_at: Timestamp::from_second(resets_at).ok()?,
    })
}

/// Longest failure text kept on a run.
const MAX_FAILURE_CHARS: usize = 600;

/// Why a process failed, with secrets masked. The CLIs report refused sign-ins and rate limits on
/// stdout, often with a silent stderr.
fn failure_detail(stdout: &str, stderr: &str) -> String {
    let stderr = stderr.trim();
    let reported = stdout_error(stdout);
    // JSON output that names no error is the turn's transcript, so only plain text is quoted.
    let is_plain = !stdout.lines().any(|l| l.trim_start().starts_with('{'));
    if reported.is_none() && stderr.is_empty() && is_plain {
        let text = bridge_core::redact_secrets(stdout.trim());
        let skipped = text.chars().count().saturating_sub(MAX_FAILURE_CHARS);
        return text.chars().skip(skipped).collect();
    }
    let detail = [reported.as_deref().unwrap_or_default(), stderr]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    bridge_core::redact_secrets(&detail)
        .chars()
        .take(MAX_FAILURE_CHARS)
        .collect()
}

/// The error a CLI put in its JSON output: a Claude `result` marked `is_error`, or a top-level
/// `error` or `errors`.
fn stdout_error(stdout: &str) -> Option<String> {
    let message = |json: &str| -> Option<String> {
        let value: Value = serde_json::from_str(json.trim()).ok()?;
        let failed = value.get("is_error").and_then(Value::as_bool) == Some(true);
        let keys: &[&str] = if failed {
            &["result", "error", "errors", "subtype"]
        } else {
            &["error", "errors"]
        };
        keys.iter()
            .find_map(|key| value.get(key).and_then(error_text))
    };
    message(stdout).or_else(|| stdout.lines().rev().find_map(message))
}

/// Flattens an error given as text, as an object such as
/// `{"code": 429, "status": "RESOURCE_EXHAUSTED", "message": "…"}`, or as a list of either.
fn error_text(value: &Value) -> Option<String> {
    let text = match value {
        Value::String(s) => s.trim().to_string(),
        Value::Number(n) => n.to_string(),
        Value::Array(errors) => errors
            .iter()
            .filter_map(error_text)
            .collect::<Vec<_>>()
            .join("; "),
        Value::Object(fields) => ["code", "status", "type", "message"]
            .iter()
            .filter_map(|key| fields.get(*key).and_then(error_text))
            .collect::<Vec<_>>()
            .join(": "),
        Value::Null | Value::Bool(_) => String::new(),
    };
    (!text.is_empty()).then_some(text)
}

#[cfg(test)]
mod mcp_config_tests {
    use bridge_core::{DISPATCHED_RUN_HEADER, PermissionProfile};

    use super::{build_bridge_only_mcp_json_for_profile, mcp_json};

    #[test]
    fn the_run_is_named_only_when_the_session_serves_one() {
        let profile = PermissionProfile::ReadReviewReply;
        let header = format!("\"{DISPATCHED_RUN_HEADER}\": \"drun-1\"");
        let named = mcp_json("http://127.0.0.1:7777", "tok", profile, Some("drun-1"));
        assert!(named.contains(&header), "{named}");

        let unnamed = build_bridge_only_mcp_json_for_profile("http://127.0.0.1:7777", "t", profile);
        assert!(!unnamed.contains(DISPATCHED_RUN_HEADER), "{unnamed}");
    }
}

#[cfg(all(test, unix))]
mod exit_error_tests {
    use super::{CommandSpec, DriverError, execute_command_spec, failure_detail};

    #[tokio::test]
    async fn a_failed_exit_keeps_the_error_printed_on_stdout() {
        let result = r#"{"type":"result","is_error":true,"result":"Please run /login"}"#;
        let spec = CommandSpec {
            program: "/bin/sh".into(),
            args: vec![
                "-c".to_string(),
                format!("printf '%s\\n' '{result}'; echo noise >&2; exit 1"),
            ],
            cwd: std::env::temp_dir(),
            stdin_prompt: String::new(),
            env_overrides: std::collections::BTreeMap::new(),
            nice_level: None,
        };
        let err = execute_command_spec(&spec, 30).await.err();
        assert!(
            matches!(&err, Some(DriverError::NonZeroExit { stderr, .. })
                if stderr == "Please run /login\nnoise"),
            "{err:?}"
        );
    }

    #[test]
    fn errors_are_found_in_every_shape_the_clis_print() {
        for (stdout, expected) in [
            (
                r#"{"error":{"code":429,"status":"RESOURCE_EXHAUSTED","message":"Quota hit"}}"#,
                "429: RESOURCE_EXHAUSTED: Quota hit",
            ),
            (
                r#"{"type":"error","error":{"type":"authentication_error","message":"Bad key"}}"#,
                "authentication_error: Bad key",
            ),
            (r#"{"is_error":true,"error":"No quota"}"#, "No quota"),
            (
                r#"{"is_error":true,"subtype":"error_during_execution","errors":["One","Two"]}"#,
                "One; Two",
            ),
            (
                r#"{"is_error":true,"subtype":"error_during_execution","errors":[]}"#,
                "error_during_execution",
            ),
            ("Please sign in\n", "Please sign in"),
            ("{\"type\":\"assistant\",\"text\":\"rate limit\"}\nbye", ""),
        ] {
            assert_eq!(failure_detail(stdout, ""), expected, "{stdout}");
        }
    }

    #[test]
    fn plain_stdout_is_quoted_from_its_end_and_only_without_stderr() {
        let stdout = format!("{}\nlast words", "x ".repeat(1_000));
        let detail = failure_detail(&stdout, "");
        assert_eq!(detail.chars().count(), 600);
        assert!(detail.ends_with("last words"), "{detail}");
        assert_eq!(failure_detail(&stdout, "boom"), "boom");
    }

    #[test]
    fn secrets_are_masked_wherever_they_were_printed() {
        let secret = "ghp_abcdefghijklmnop1234";
        for (stdout, stderr) in [
            (format!(r#"{{"error":"bad {secret}"}}"#), String::new()),
            (format!("bad {secret}"), String::new()),
            (String::new(), format!("bad {secret}")),
        ] {
            let detail = failure_detail(&stdout, &stderr);
            assert!(detail.starts_with("bad "), "{detail}");
            assert!(!detail.contains("abcdefghijklmnop"), "{detail}");
        }
    }
}

#[cfg(test)]
mod allowlist_tests {
    use std::path::Path;

    use crate::config::{DEFAULT_CLAUDE_READ_REVIEW_TOOLS, DEFAULT_CLAUDE_WORKTREE_EDIT_TOOLS};

    use super::{
        CLAUDE_READ_ONLY_DISALLOWED_TOOLS, CLAUDE_READ_ONLY_TOOLS,
        CLAUDE_WORKTREE_EDIT_DISALLOWED_TOOLS, CLAUDE_WORKTREE_EDIT_TOOLS,
        build_agy_read_only_settings_json, build_agy_worktree_edit_settings_json,
    };

    #[test]
    fn subagents_enabled_for_claude_while_hard_denies_remain() {
        for tool in ["Agent", "SendMessage", "TaskStop"] {
            assert!(
                CLAUDE_READ_ONLY_TOOLS.split(',').any(|t| t == tool),
                "missing {tool} in CLAUDE_READ_ONLY_TOOLS"
            );
            assert!(
                CLAUDE_WORKTREE_EDIT_TOOLS.split(',').any(|t| t == tool),
                "missing {tool} in CLAUDE_WORKTREE_EDIT_TOOLS"
            );
            assert!(
                DEFAULT_CLAUDE_READ_REVIEW_TOOLS.contains(&tool),
                "missing {tool} in DEFAULT_CLAUDE_READ_REVIEW_TOOLS"
            );
            assert!(
                DEFAULT_CLAUDE_WORKTREE_EDIT_TOOLS.contains(&tool),
                "missing {tool} in DEFAULT_CLAUDE_WORKTREE_EDIT_TOOLS"
            );
        }
        assert!(!CLAUDE_READ_ONLY_DISALLOWED_TOOLS.contains(&"Agent"));
        assert!(!CLAUDE_WORKTREE_EDIT_DISALLOWED_TOOLS.contains(&"Agent"));
        // Read-only writes and secret reads remain hard-denied (inherited by subagents).
        assert!(CLAUDE_READ_ONLY_DISALLOWED_TOOLS.contains(&"Write"));
        assert!(CLAUDE_READ_ONLY_DISALLOWED_TOOLS.contains(&"Edit"));
        assert!(CLAUDE_READ_ONLY_DISALLOWED_TOOLS.contains(&"Read(.env)"));
        assert!(CLAUDE_WORKTREE_EDIT_DISALLOWED_TOOLS.contains(&"Read(.env)"));
        assert!(CLAUDE_WORKTREE_EDIT_DISALLOWED_TOOLS.contains(&"Bash(gh pr merge:*)"));
    }

    #[test]
    fn secret_file_rules_match_between_read_only_and_worktree_edit() {
        fn secret_rules<'a>(rules: &[&'a str]) -> Vec<&'a str> {
            rules
                .iter()
                .copied()
                .filter(|rule| rule.starts_with("Read(") || rule.starts_with("Grep("))
                .collect()
        }
        let read_only = secret_rules(CLAUDE_READ_ONLY_DISALLOWED_TOOLS);
        let worktree_edit = secret_rules(CLAUDE_WORKTREE_EDIT_DISALLOWED_TOOLS);
        assert_eq!(read_only, worktree_edit);
        for rule in ["Grep(*.token)", "Grep(**/*.token)"] {
            assert!(
                read_only.contains(&rule),
                "missing {rule} in CLAUDE_READ_ONLY_DISALLOWED_TOOLS"
            );
        }
    }

    #[test]
    fn safe_git_inspection_and_merge_allowed_while_dangers_stay_denied() {
        let ro_json = build_agy_read_only_settings_json(Path::new("/tmp/wt"));
        assert!(ro_json.contains("command(git worktree list)"));
        assert!(ro_json.contains("command(git ls-tree)"));
        assert!(!ro_json.contains("command(git merge)"));

        let edit_json = build_agy_worktree_edit_settings_json(Path::new("/tmp/wt"));
        assert!(edit_json.contains("command(git worktree list)"));
        assert!(edit_json.contains("command(git merge)"));
        assert!(edit_json.contains("command(git ls-tree)"));
        assert!(edit_json.contains("command(git cherry-pick)"));
        assert!(edit_json.contains("command(gh pr merge)"));
        assert!(edit_json.contains("command(bash)"));

        assert!(DEFAULT_CLAUDE_READ_REVIEW_TOOLS.contains(&"mcp__bridge__bridge_item_get"));
        assert!(DEFAULT_CLAUDE_READ_REVIEW_TOOLS.contains(&"mcp__bridge__bridge_goal_list"));
        assert!(DEFAULT_CLAUDE_READ_REVIEW_TOOLS.contains(&"mcp__bridge__bridge_goal_get"));
        assert!(
            DEFAULT_CLAUDE_READ_REVIEW_TOOLS.contains(&"mcp__bridge__bridge_goal_experiment_list")
        );
        assert!(!DEFAULT_CLAUDE_READ_REVIEW_TOOLS.contains(&"mcp__bridge__bridge_goal_upsert"));
        assert!(!DEFAULT_CLAUDE_READ_REVIEW_TOOLS.contains(&"mcp__bridge__bridge_goal_link"));
        assert!(
            !DEFAULT_CLAUDE_READ_REVIEW_TOOLS.contains(&"mcp__bridge__bridge_goal_evidence_record")
        );
        assert!(
            !DEFAULT_CLAUDE_READ_REVIEW_TOOLS
                .contains(&"mcp__bridge__bridge_goal_experiment_upsert")
        );
        assert!(
            !DEFAULT_CLAUDE_READ_REVIEW_TOOLS.contains(&"mcp__bridge__bridge_goal_step_submit")
        );
        assert!(
            !DEFAULT_CLAUDE_READ_REVIEW_TOOLS
                .contains(&"mcp__bridge__bridge_goal_meeting_finalize")
        );
        assert!(DEFAULT_CLAUDE_READ_REVIEW_TOOLS.contains(&"Bash(git worktree list:*)"));
        assert!(DEFAULT_CLAUDE_WORKTREE_EDIT_TOOLS.contains(&"mcp__bridge__bridge_goal_list"));
        assert!(DEFAULT_CLAUDE_WORKTREE_EDIT_TOOLS.contains(&"mcp__bridge__bridge_goal_get"));
        assert!(DEFAULT_CLAUDE_WORKTREE_EDIT_TOOLS.contains(&"mcp__bridge__bridge_goal_upsert"));
        assert!(DEFAULT_CLAUDE_WORKTREE_EDIT_TOOLS.contains(&"mcp__bridge__bridge_goal_link"));
        assert!(
            DEFAULT_CLAUDE_WORKTREE_EDIT_TOOLS
                .contains(&"mcp__bridge__bridge_goal_evidence_record")
        );
        assert!(
            DEFAULT_CLAUDE_WORKTREE_EDIT_TOOLS
                .contains(&"mcp__bridge__bridge_goal_experiment_list")
        );
        assert!(
            DEFAULT_CLAUDE_WORKTREE_EDIT_TOOLS
                .contains(&"mcp__bridge__bridge_goal_experiment_upsert")
        );
        assert!(
            DEFAULT_CLAUDE_WORKTREE_EDIT_TOOLS.contains(&"mcp__bridge__bridge_goal_step_submit")
        );
        assert!(
            DEFAULT_CLAUDE_WORKTREE_EDIT_TOOLS
                .contains(&"mcp__bridge__bridge_goal_meeting_finalize")
        );
        assert!(DEFAULT_CLAUDE_WORKTREE_EDIT_TOOLS.contains(&"Bash(git worktree list:*)"));
        assert!(DEFAULT_CLAUDE_WORKTREE_EDIT_TOOLS.contains(&"Bash(git merge:*)"));
        assert!(DEFAULT_CLAUDE_WORKTREE_EDIT_TOOLS.contains(&"Bash(git grep:*)"));
    }

    #[test]
    fn goal_mcp_tool_allowlists_separate_read_from_write_across_all_lists() {
        use crate::config::{
            CLAUDE_WORKTREE_EDIT_CORE_TOOLS, PERMITTED_READ_REVIEW_TOOLS,
            PERMITTED_WORKTREE_EDIT_TOOLS,
        };

        const READ_GOAL_TOOLS: &[&str] = &[
            "mcp__bridge__bridge_goal_list",
            "mcp__bridge__bridge_goal_get",
            "mcp__bridge__bridge_goal_experiment_list",
        ];
        const WRITE_GOAL_TOOLS: &[&str] = &[
            "mcp__bridge__bridge_goal_upsert",
            "mcp__bridge__bridge_goal_link",
            "mcp__bridge__bridge_goal_evidence_record",
            "mcp__bridge__bridge_goal_experiment_upsert",
            "mcp__bridge__bridge_goal_step_submit",
            "mcp__bridge__bridge_goal_meeting_finalize",
        ];

        for tool in READ_GOAL_TOOLS {
            assert!(
                DEFAULT_CLAUDE_READ_REVIEW_TOOLS.contains(tool),
                "missing {tool} in DEFAULT_CLAUDE_READ_REVIEW_TOOLS"
            );
            assert!(
                PERMITTED_READ_REVIEW_TOOLS.contains(tool),
                "missing {tool} in PERMITTED_READ_REVIEW_TOOLS"
            );
            assert!(
                CLAUDE_WORKTREE_EDIT_CORE_TOOLS.contains(tool),
                "missing {tool} in CLAUDE_WORKTREE_EDIT_CORE_TOOLS"
            );
            assert!(
                DEFAULT_CLAUDE_WORKTREE_EDIT_TOOLS.contains(tool),
                "missing {tool} in DEFAULT_CLAUDE_WORKTREE_EDIT_TOOLS"
            );
            assert!(
                PERMITTED_WORKTREE_EDIT_TOOLS.contains(tool),
                "missing {tool} in PERMITTED_WORKTREE_EDIT_TOOLS"
            );
        }

        for tool in WRITE_GOAL_TOOLS {
            assert!(
                !DEFAULT_CLAUDE_READ_REVIEW_TOOLS.contains(tool),
                "{tool} must NEVER appear in DEFAULT_CLAUDE_READ_REVIEW_TOOLS"
            );
            assert!(
                !PERMITTED_READ_REVIEW_TOOLS.contains(tool),
                "{tool} must NEVER appear in PERMITTED_READ_REVIEW_TOOLS"
            );
            assert!(
                CLAUDE_WORKTREE_EDIT_CORE_TOOLS.contains(tool),
                "missing {tool} in CLAUDE_WORKTREE_EDIT_CORE_TOOLS"
            );
            assert!(
                DEFAULT_CLAUDE_WORKTREE_EDIT_TOOLS.contains(tool),
                "missing {tool} in DEFAULT_CLAUDE_WORKTREE_EDIT_TOOLS"
            );
            assert!(
                PERMITTED_WORKTREE_EDIT_TOOLS.contains(tool),
                "missing {tool} in PERMITTED_WORKTREE_EDIT_TOOLS"
            );
        }
    }

    #[test]
    fn goal_mcp_tool_config_validation_and_downgrade_enforce_profile_separation() {
        use bridge_core::PermissionProfile;

        use crate::config::DispatchConfig;

        for tool in [
            "mcp__bridge__bridge_goal_experiment_upsert",
            "mcp__bridge__bridge_goal_step_submit",
            "mcp__bridge__bridge_goal_meeting_finalize",
        ] {
            let bad_ro = format!(
                "enabled = true\n[[agents]]\nagent_id = \"worker-ro\"\nruntime = \"claude\"\n\
                 permission_profile = \"read_review_reply\"\nallowed_tools = [\"Read\", \"{tool}\"]\n"
            );
            assert!(
                DispatchConfig::from_toml_str(&bad_ro).is_err(),
                "read_review_reply config must reject {tool}"
            );
        }

        let ok_ro = r#"
enabled = true
[[agents]]
agent_id = "worker-ro"
runtime = "claude"
permission_profile = "read_review_reply"
allowed_tools = ["Read", "mcp__bridge__bridge_goal_experiment_list"]
"#;
        assert!(DispatchConfig::from_toml_str(ok_ro).is_ok());

        let default_edit = r#"
enabled = true
[[agents]]
agent_id = "worker-edit"
runtime = "claude"
permission_profile = "worktree_edit"
"#;
        let parsed = DispatchConfig::from_toml_str(default_edit).expect("valid worktree_edit cfg");
        let agent = &parsed.agents[0];
        let edit_tools =
            agent.effective_allowed_tools_for_project(PermissionProfile::WorktreeEdit, &[], &[]);
        let downgraded_tools =
            agent.effective_allowed_tools_for_project(PermissionProfile::ReadReviewReply, &[], &[]);
        for tool in [
            "mcp__bridge__bridge_goal_experiment_list",
            "mcp__bridge__bridge_goal_experiment_upsert",
            "mcp__bridge__bridge_goal_step_submit",
            "mcp__bridge__bridge_goal_meeting_finalize",
        ] {
            assert!(
                edit_tools.iter().any(|t| t == tool),
                "missing {tool} in worktree_edit project tools"
            );
        }
        assert!(
            downgraded_tools
                .iter()
                .any(|t| t == "mcp__bridge__bridge_goal_experiment_list")
        );
        for tool in [
            "mcp__bridge__bridge_goal_experiment_upsert",
            "mcp__bridge__bridge_goal_step_submit",
            "mcp__bridge__bridge_goal_meeting_finalize",
        ] {
            assert!(
                !downgraded_tools.iter().any(|t| t == tool),
                "downgraded read_review_reply tools must exclude {tool}"
            );
        }
    }

    #[test]
    fn core_read_only_commands_match_across_claude_and_agy_profiles() {
        use crate::config::{
            CLAUDE_WORKTREE_EDIT_CORE_TOOLS, DEFAULT_CLAUDE_READ_REVIEW_TOOLS,
            DEFAULT_CLAUDE_WORKTREE_EDIT_TOOLS,
        };

        let cwd = std::path::PathBuf::from("/tmp/bridge-ro-parity-test");
        let ro_json = super::build_agy_read_only_settings_json(&cwd);
        let edit_json =
            super::build_agy_worktree_edit_settings_json_with_options(&cwd, None, false);

        for cmd in bridge_core::CORE_READ_ONLY_COMMANDS {
            let bash_rule = format!("Bash({cmd}:*)");
            assert!(
                DEFAULT_CLAUDE_READ_REVIEW_TOOLS.contains(&bash_rule.as_str()),
                "missing {bash_rule} in DEFAULT_CLAUDE_READ_REVIEW_TOOLS"
            );
            assert!(
                CLAUDE_WORKTREE_EDIT_CORE_TOOLS.contains(&bash_rule.as_str()),
                "missing {bash_rule} in CLAUDE_WORKTREE_EDIT_CORE_TOOLS"
            );
            assert!(
                DEFAULT_CLAUDE_WORKTREE_EDIT_TOOLS.contains(&bash_rule.as_str()),
                "missing {bash_rule} in DEFAULT_CLAUDE_WORKTREE_EDIT_TOOLS"
            );
            let agy_rule = format!("command({cmd})");
            let rtk_rule = format!("command(rtk {cmd})");
            assert!(
                ro_json.contains(&agy_rule) && ro_json.contains(&rtk_rule),
                "missing {agy_rule} or {rtk_rule} in agy read-only settings"
            );
            assert!(
                edit_json.contains(&agy_rule) && edit_json.contains(&rtk_rule),
                "missing {agy_rule} or {rtk_rule} in agy worktree_edit settings"
            );
        }

        // `find` is allowed in WorktreeEdit with destructive/exec flags hard-denied.
        assert!(CLAUDE_WORKTREE_EDIT_CORE_TOOLS.contains(&"Bash(find:*)"));
        assert!(super::CLAUDE_WORKTREE_EDIT_DISALLOWED_TOOLS.contains(&"Bash(find *-exec*)"));
        assert!(super::CLAUDE_WORKTREE_EDIT_DISALLOWED_TOOLS.contains(&"Bash(find *-delete*)"));
        assert!(super::CLAUDE_READ_ONLY_DISALLOWED_TOOLS.contains(&"Bash(sort *-o*)"));
        assert!(edit_json.contains("command(find -exec)"));
        assert!(edit_json.contains("command(find -delete)"));
        assert!(ro_json.contains("command(sort -o)"));
    }

    #[test]
    fn agy_settings_for_worktree_edit_grants_read_only_access_to_lease_shim_dir() {
        use bridge_core::PermissionProfile;
        use std::path::PathBuf;
        use uuid::Uuid;

        use crate::lease_shims::TurnLeaseEnv;

        use super::{DriverTurnRequest, TurnHooks, build_agy_settings_for_request};

        let tmp = std::env::temp_dir().join(format!("bridge-agy-lease-test-{}", Uuid::new_v4()));
        let real_dir = tmp.join("real-bin");
        let link_dir = tmp.join("link-bin");
        let shim_dir = tmp.join("lease-shims");
        std::fs::create_dir_all(&real_dir).ok();
        std::fs::create_dir_all(&link_dir).ok();
        std::fs::create_dir_all(&shim_dir).ok();
        let real_bridge = real_dir.join("bridge");
        let _ = std::fs::write(&real_bridge, "#!/bin/sh\n");
        let bridge_bin = link_dir.join("bridge");
        #[cfg(unix)]
        let _ = std::os::unix::fs::symlink(&real_bridge, &bridge_bin);
        #[cfg(not(unix))]
        let _ = std::fs::write(&bridge_bin, "");
        let lease_sock = tmp.join("lease.sock");

        let req = DriverTurnRequest {
            agent_id: "agent-1".to_string(),
            run_id: "drun-shim".to_string(),
            project_slug: "demo".to_string(),
            scope_key: "thread:shim".to_string(),
            reply_channel: "thread:shim".to_string(),
            cwd: PathBuf::from("/tmp/demo-wt"),
            permission_profile: PermissionProfile::WorktreeEdit,
            allow_approval_gated_merge: false,
            hub_url: "http://127.0.0.1:7777".to_string(),
            bridge_token: "tok".to_string(),
            session_id: String::new(),
            resume_existing: false,
            prompt: "build".to_string(),
            timeout_secs: 60,
            model: None,
            effort: None,
            allowed_tools: Vec::new(),
            toolchains: Vec::new(),
            extra_allowed_commands: Vec::new(),
            extra_args: Vec::new(),
            cargo_target_dir: None,
            nice_level: Some(10),
            lease_env: Some(TurnLeaseEnv {
                shim_dir: shim_dir.clone(),
                hub_url: "http://127.0.0.1:7777".to_string(),
                lease_token: "blt_abc".to_string(),
                project_slug: "demo".to_string(),
                agent_id: "agent-1".to_string(),
                bridge_bin: bridge_bin.clone(),
                lease_sock: Some(lease_sock.clone()),
            }),
            hooks: TurnHooks::default(),
        };
        let settings = build_agy_settings_for_request(&req);
        let parsed: serde_json::Value = serde_json::from_str(&settings).unwrap_or_default();
        let allow: Vec<&str> = parsed["permissions"]["allow"]
            .as_array()
            .map_or_default(|items| items.iter().filter_map(serde_json::Value::as_str).collect());
        let deny: Vec<&str> = parsed["permissions"]["deny"]
            .as_array()
            .map_or_default(|items| items.iter().filter_map(serde_json::Value::as_str).collect());

        assert!(allow.contains(&format!("read_file({})", shim_dir.display()).as_str()));
        assert!(!allow.contains(&format!("write_file({})", shim_dir.display()).as_str()));
        assert!(allow.contains(&format!("read_file({})", bridge_bin.display()).as_str()));
        assert!(!allow.contains(&format!("write_file({})", bridge_bin.display()).as_str()));
        if let Ok(canon_bridge) = std::fs::canonicalize(&bridge_bin) {
            assert!(allow.contains(&format!("read_file({})", canon_bridge.display()).as_str()));
            assert!(!allow.contains(&format!("write_file({})", canon_bridge.display()).as_str()));
        }
        assert!(allow.contains(&format!("read_file({})", lease_sock.display()).as_str()));
        assert!(allow.contains(&format!("write_file({})", lease_sock.display()).as_str()));
        assert!(deny.contains(&"read_url(*)"));

        let _ = std::fs::remove_dir_all(&tmp);
    }
}

#[cfg(all(test, unix))]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod claude_cost_tests {
    use std::os::unix::fs::PermissionsExt as _;

    use bridge_core::{PermissionProfile, RunUsage, SessionCost, UsdCost};

    use super::{AgentDriver as _, ClaudeDriver, DriverTurnRequest, MAX_CAPTURE_BYTES, TurnHooks};

    /// Runs one turn against a fake `claude` that prints `init`, `filler` bytes and a result.
    async fn turn(version: Option<&str>, resumed: bool, cost: &str, filler: usize) -> RunUsage {
        turn_in("s1", version, resumed, cost, filler).await
    }

    /// [`turn`] on session `sid`; the fake CLI always reports session `s1`.
    async fn turn_in(
        sid: &str,
        version: Option<&str>,
        resumed: bool,
        cost: &str,
        filler: usize,
    ) -> RunUsage {
        let dir = std::env::temp_dir().join(format!("bridge-cost-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let init = version.map_or_else(String::new, |v| {
            format!(r#"{{"type":"system","subtype":"init","claude_code_version":"{v}"}}"#)
        });
        let script = format!(
            "#!/bin/sh\ncat >/dev/null\necho '{init}'\nhead -c {filler} /dev/zero | tr '\\0' 'x'\necho\n\
             echo '{{\"type\":\"result\",\"session_id\":\"s1\",\"result\":\"ok\",\
             \"usage\":{{\"input_tokens\":7}},\"total_cost_usd\":{cost}}}'\n"
        );
        let binary = dir.join("claude");
        std::fs::write(&binary, script).unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
        let (lines, _seen) = tokio::sync::mpsc::unbounded_channel();
        let req = DriverTurnRequest {
            agent_id: "opus-mac".to_string(),
            run_id: "drun-test".to_string(),
            project_slug: "bridge".to_string(),
            scope_key: "thread:abc".to_string(),
            reply_channel: "thread:abc".to_string(),
            cwd: dir.clone(),
            permission_profile: PermissionProfile::ReadReviewReply,
            allow_approval_gated_merge: false,
            hub_url: "http://127.0.0.1:9".to_string(),
            bridge_token: "t".to_string(),
            session_id: sid.to_string(),
            resume_existing: resumed,
            prompt: "hi".to_string(),
            timeout_secs: 60,
            model: None,
            effort: None,
            allowed_tools: Vec::new(),
            toolchains: Vec::new(),
            extra_allowed_commands: Vec::new(),
            extra_args: Vec::new(),
            cargo_target_dir: None,
            nice_level: None,
            lease_env: None,
            hooks: TurnHooks {
                stdout_lines: Some(lines),
                ..TurnHooks::default()
            },
        };
        let out = ClaudeDriver::new(Some(binary)).run_turn(req).await.unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        out.usage.expect("usage")
    }

    #[tokio::test]
    async fn a_resumed_turn_reports_a_session_total_only_when_the_cli_keeps_one() {
        let usd = UsdCost::from_usd(0.25);
        let total = SessionCost {
            session_id: "s1".to_string(),
            total_usd: usd,
        };
        for (version, resumed, own, session) in [
            (Some("2.1.358"), true, None, Some(total.clone())),
            (Some("2.1.277"), true, None, Some(total.clone())),
            (Some("2.1.277"), false, Some(usd), Some(total)),
            (Some("2.1.276"), true, Some(usd), None),
            (None, false, Some(usd), None),
            (None, true, None, None),
        ] {
            let usage = turn(version, resumed, "0.25", 0).await;
            assert_eq!(usage.cost_usd, own, "{version:?} resumed={resumed}");
            assert_eq!(usage.cost_is_per_turn, own.is_some());
            assert_eq!(usage.session_cost, session, "{version:?} resumed={resumed}");
            assert_eq!(usage.input_tokens, Some(7));
        }
    }

    #[tokio::test]
    async fn a_forked_session_reports_no_cost() {
        let usage = turn_in("original", Some("2.1.358"), true, "0.25", 0).await;
        assert_eq!((usage.cost_usd, usage.session_cost), (None, None));
    }

    #[tokio::test]
    async fn a_zero_cost_is_not_reported() {
        let usage = turn(Some("2.1.358"), false, "0", 0).await;
        assert_eq!((usage.cost_usd, usage.session_cost), (None, None));
    }

    #[tokio::test]
    async fn a_turn_longer_than_the_capture_limit_still_reports_its_cost() {
        let usage = turn(Some("2.1.358"), false, "0.25", MAX_CAPTURE_BYTES).await;
        assert_eq!(usage.cost_usd, Some(UsdCost::from_usd(0.25)));
    }
}

#[cfg(all(test, unix))]
#[allow(clippy::unwrap_used)]
mod usage_limit_tests {
    use super::*;

    /// Printed by Claude Code 2.1.358 when a stand-in API refused it with the headers of a spent
    /// five-hour limit, less the fields that play no part.
    const EVENT: &str = r#"{"type":"rate_limit_event","rate_limit_info":{"status":"rejected","resetsAt":1798534662,"rateLimitType":"five_hour","overageStatus":"rejected","overageDisabledReason":"org_level_disabled","isUsingOverage":false,"unifiedWindows":{"five_hour":{"utilization":1,"resetsAt":1798534662,"status":"rejected"}}},"session_id":"s1"}"#;
    const RESULT: &str = r#"{"duration_api_ms":0,"session_id":"s1","is_error":true,"subtype":"success","api_error_status":429,"api_error":"usage_limit_reached","result":"You've hit your 5-hour limit · resets 8:57am (UTC)","type":"result"}"#;
    const RESETS_AT: i64 = 1_798_534_662;
    /// From the real service, for a turn it allowed.
    const ALLOWED: &str = r#"{"type":"rate_limit_event","rate_limit_info":{"status":"allowed","resetsAt":1799128800,"rateLimitType":"seven_day","overageStatus":"rejected","overageDisabledReason":"org_level_disabled","isUsingOverage":false,"unifiedWindows":{"seven_day":{"utilization":0.02,"resetsAt":1799128800,"status":"allowed"}}},"session_id":"s1"}"#;

    fn limit_in(stdout: &str, secs_before_reset: i64) -> Option<UsageLimit> {
        let now = Timestamp::from_second(RESETS_AT - secs_before_reset).unwrap();
        refused_by_limit(stdout, now)
    }

    #[test]
    fn a_refused_turn_names_its_limit_and_reset() {
        let limit = limit_in(&format!("{EVENT}\n{RESULT}\n"), 3600).unwrap();
        assert_eq!(limit.name, "five_hour");
        assert_eq!(limit.resets_at.as_second(), RESETS_AT);
    }

    #[test]
    fn only_a_refusal_with_a_reset_to_come_is_a_usage_limit() {
        let with = |from: &str, to: &str| format!("{}\n{RESULT}\n", EVENT.replace(from, to));
        let allowed = EVENT.replacen("rejected", "allowed", 1);
        for (why, stdout, secs) in [
            ("already reset", with("", ""), 0),
            ("too far off", with("", ""), 9 * 24 * 60 * 60),
            (
                "no reset",
                with(r#""resetsAt":1798534662,"rate"#, r#""rate"#),
                60,
            ),
            ("extra usage", with("Overage\":false", "Overage\":true"), 60),
            ("allowed since", format!("{EVENT}\n{allowed}\n{RESULT}"), 60),
            ("allowed", format!("{ALLOWED}\n{RESULT}"), 60),
            ("no event", RESULT.to_string(), 60),
            ("no result", EVENT.to_string(), 60),
            (
                "another failure",
                format!(
                    "{EVENT}\n{}",
                    RESULT.replace("\"is_error\":true", "\"is_error\":false")
                ),
                60,
            ),
        ] {
            assert_eq!(limit_in(&stdout, secs), None, "{why}");
        }
    }

    #[tokio::test]
    async fn a_turn_longer_than_the_capture_limit_still_names_its_limit() {
        let (lines, _seen) = tokio::sync::mpsc::unbounded_channel();
        let long = "x".repeat(MAX_CAPTURE_BYTES + 1);
        let out = format!("{long}\n{EVENT}\n{{\"type\":\"assistant\"}}\n{RESULT}\n");
        let captured = read_bounded_streaming(out.as_bytes(), lines).await;
        assert!(limit_in(&captured, 60).is_some());
    }

    #[test]
    fn format_denied_actions_summary_redacts_secrets_and_caps_total_length() {
        let secret_gh = format!("ghp_{}", "A".repeat(36));
        let secret_brg = format!("brg_{}", "B".repeat(32));
        let summary = format_denied_actions_summary(
            &[
                "RunWorkflow: command".to_string(),
                "Bash: command".to_string(),
            ],
            &[format!(
                "curl -H 'Authorization: Bearer {secret_gh}' -H 'X-Tok: {secret_brg}' https://example.com"
            )],
        );
        assert!(summary.contains("RunWorkflow: command"));
        assert!(!summary.contains("Bash: command"));
        assert!(!summary.contains(&secret_gh), "gh token leaked: {summary}");
        assert!(
            !summary.contains(&secret_brg),
            "brg token leaked: {summary}"
        );

        let many: Vec<String> = (0..12)
            .map(|i| format!("python3 script_{i}.py {}", "x".repeat(120)))
            .collect();
        let capped = format_denied_actions_summary(&["Bash: command".to_string()], &many);
        assert!(capped.chars().count() <= MAX_FAILURE_CHARS);
    }

    #[test]
    fn combine_run_usage_handles_per_turn_and_session_costs_accurately() {
        use bridge_core::{SessionCost, UsdCost};

        let per_turn_a = RunUsage {
            input_tokens: Some(100),
            output_tokens: Some(20),
            cache_read_tokens: None,
            cost_usd: Some(UsdCost(1_500)),
            cost_is_per_turn: true,
            session_cost: Some(SessionCost {
                session_id: "s1".to_string(),
                total_usd: UsdCost(5_000),
            }),
        };
        let per_turn_b = RunUsage {
            input_tokens: Some(200),
            output_tokens: Some(30),
            cache_read_tokens: Some(50),
            cost_usd: Some(UsdCost(2_500)),
            cost_is_per_turn: true,
            session_cost: Some(SessionCost {
                session_id: "s1".to_string(),
                total_usd: UsdCost(7_500),
            }),
        };

        // 1. Both per-turn verified -> sums costs and keeps latest post-recovery session_cost.
        let both = combine_run_usage(Some(per_turn_a.clone()), Some(per_turn_b.clone())).unwrap();
        assert_eq!(both.input_tokens, Some(300));
        assert_eq!(both.output_tokens, Some(50));
        assert_eq!(both.cache_read_tokens, Some(50));
        assert_eq!(both.cost_usd, Some(UsdCost(4_000)));
        assert!(both.cost_is_per_turn);
        assert_eq!(both.session_cost.unwrap().total_usd, UsdCost(7_500));

        // 2. Unverified next cost -> drops cost_usd, cost_is_per_turn=false, never falls back to stale session_cost.
        let unverified_b = RunUsage {
            cost_is_per_turn: false,
            session_cost: None,
            ..per_turn_b.clone()
        };
        let mixed = combine_run_usage(Some(per_turn_a.clone()), Some(unverified_b)).unwrap();
        assert_eq!(mixed.cost_usd, None);
        assert!(!mixed.cost_is_per_turn);
        assert!(mixed.session_cost.is_none());

        // 3. Recovery returned None -> keeps primary tokens, drops under-counted cost and stale session_cost.
        let prior_only = combine_run_usage(Some(per_turn_a), None).unwrap();
        assert_eq!(prior_only.input_tokens, Some(100));
        assert_eq!(prior_only.cost_usd, None);
        assert!(!prior_only.cost_is_per_turn);
        assert!(prior_only.session_cost.is_none());

        // 4. Primary returned None -> keeps recovery tokens and post-recovery session_cost, omits partial per-turn cost.
        let next_only = combine_run_usage(None, Some(per_turn_b)).unwrap();
        assert_eq!(next_only.input_tokens, Some(200));
        assert_eq!(next_only.cost_usd, None);
        assert!(!next_only.cost_is_per_turn);
        assert_eq!(next_only.session_cost.unwrap().total_usd, UsdCost(7_500));
    }
}
