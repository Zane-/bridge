//! Clap CLI definitions and subcommand dispatch for the `bridge` binary.

mod backup;
mod backup_io;
mod backup_verify;
mod commands;
mod doctor;
pub mod lease;
pub(crate) mod serve;
pub mod skill;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::Result;
use bridge_core::BuildPriority;
use bridge_core::config::{DEFAULT_DISCORD_BOT_TOKEN_ENV, FALLBACK_DISCORD_BOT_TOKEN_ENV};
use clap::{Args, Parser, Subcommand};

pub use self::serve::resolve_serve_config;

/// Default CLI bind host (loopback only).
pub const CLI_DEFAULT_HOST: &str = "127.0.0.1";
/// Default CLI HTTP/MCP listen port.
pub const CLI_DEFAULT_PORT: u16 = 7777;
/// Default CLI hub base URL.
pub const CLI_DEFAULT_HUB_URL: &str = "http://127.0.0.1:7777";
/// Fallback relative SQLite database path when `HOME` is unset.
pub const CLI_FALLBACK_DB_PATH: &str = "./bridge.db";
/// Environment variable for the bearer token used by `mcp-stdio`.
pub const ENV_BRIDGE_TOKEN: &str = "BRIDGE_TOKEN";
/// Environment variable for the default project slug.
pub const ENV_BRIDGE_PROJECT: &str = "BRIDGE_PROJECT";
/// Environment variable for the Bridge hub base URL.
pub const ENV_BRIDGE_HUB_URL: &str = "BRIDGE_HUB_URL";
/// Environment variable for the SQLite database path.
pub const ENV_BRIDGE_DB: &str = "BRIDGE_DB";
/// Environment variable overriding the Hub-wide total attachment storage quota in bytes.
pub const ENV_BRIDGE_MAX_ATTACHMENT_STORAGE_BYTES: &str = "BRIDGE_MAX_ATTACHMENT_STORAGE_BYTES";
/// Environment variable toggling MCP host memory-pressure throttling (`true`/`false`/`1`/`0`).
pub const ENV_BRIDGE_MEMORY_THROTTLE_ENABLED: &str = "BRIDGE_MEMORY_THROTTLE_ENABLED";
/// Environment variable overriding the MCP memory throttling high-watermark percentage (`1..=99`).
pub const ENV_BRIDGE_MEMORY_THROTTLE_HIGH_WATERMARK_PERCENT: &str =
    "BRIDGE_MEMORY_THROTTLE_HIGH_WATERMARK_PERCENT";
/// Environment variable overriding the MCP memory throttling minimum available RAM floor (MiB).
pub const ENV_BRIDGE_MEMORY_THROTTLE_MIN_AVAILABLE_MIB: &str =
    "BRIDGE_MEMORY_THROTTLE_MIN_AVAILABLE_MIB";
/// Default Discord bot token environment variable name.
pub const CLI_DEFAULT_DISCORD_TOKEN_ENV: &str = DEFAULT_DISCORD_BOT_TOKEN_ENV;
/// Fallback Discord bot token environment variable name.
pub const CLI_FALLBACK_DISCORD_TOKEN_ENV: &str = FALLBACK_DISCORD_BOT_TOKEN_ENV;
/// Default periodic background GitHub PR sync interval in seconds (`0` disables).
pub const CLI_DEFAULT_GITHUB_SYNC_SECS: u64 = 120;

/// Returns a trimmed non-empty environment variable value, if set.
pub(crate) fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// Returns the default user data DB path (`~/.local/share/bridge/bridge.db`, or `./bridge.db` if `HOME` is unset).
#[must_use]
pub fn default_data_db_path() -> PathBuf {
    if let Some(home) = non_empty_env("HOME") {
        PathBuf::from(home)
            .join(".local")
            .join("share")
            .join("bridge")
            .join("bridge.db")
    } else {
        PathBuf::from(CLI_FALLBACK_DB_PATH)
    }
}

/// Resolves the SQLite DB path: explicit `--db` > `BRIDGE_DB` > `~/.local/share/bridge/bridge.db`.
#[must_use]
pub fn resolve_db_path(explicit: Option<&Path>) -> PathBuf {
    if let Some(path) = explicit
        && !path.as_os_str().is_empty()
    {
        return path.to_path_buf();
    }
    if let Some(env_path) = non_empty_env(ENV_BRIDGE_DB) {
        return PathBuf::from(env_path);
    }
    default_data_db_path()
}

/// Resolves the hub URL: explicit flag > `BRIDGE_HUB_URL` > `http://127.0.0.1:7777`.
#[must_use]
pub fn resolve_hub_url(explicit: Option<&str>) -> String {
    explicit
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| non_empty_env(ENV_BRIDGE_HUB_URL))
        .unwrap_or_else(|| CLI_DEFAULT_HUB_URL.to_string())
}

/// Resolves a project slug: explicit flag > `BRIDGE_PROJECT`.
#[must_use]
pub fn resolve_project_slug(explicit: Option<&str>) -> Option<String> {
    explicit
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| non_empty_env(ENV_BRIDGE_PROJECT))
}

/// Resolves the Discord bot token from `primary_env`, falling back to `DISCORD_BOT_TOKEN`
/// when `primary_env` is the default `BRIDGE_DISCORD_BOT_TOKEN`.
///
/// Returns `(env_var_name_used, token_value)`. Never logs the token value.
#[must_use]
pub fn resolve_discord_bot_token(primary_env: &str) -> Option<(String, String)> {
    resolve_discord_bot_token_with(primary_env, non_empty_env)
}

pub(crate) fn resolve_discord_bot_token_with<F>(
    primary_env: &str,
    mut lookup: F,
) -> Option<(String, String)>
where
    F: FnMut(&str) -> Option<String>,
{
    let trimmed = primary_env.trim();
    if !trimmed.is_empty()
        && let Some(val) = lookup(trimmed)
    {
        return Some((trimmed.to_string(), val));
    }
    if (trimmed.is_empty() || trimmed == CLI_DEFAULT_DISCORD_TOKEN_ENV)
        && let Some(val) = lookup(CLI_FALLBACK_DISCORD_TOKEN_ENV)
    {
        return Some((CLI_FALLBACK_DISCORD_TOKEN_ENV.to_string(), val));
    }
    None
}

/// Multi-agent collaboration hub (MCP Streamable HTTP + Web UI + REST/SSE + GitHub & Discord bridges).
#[derive(Debug, Parser)]
#[command(name = "bridge", version, about)]
pub struct Cli {
    /// Subcommand to execute.
    #[command(subcommand)]
    pub command: Commands,
}

/// Supported `bridge` CLI subcommands.
#[derive(Debug, Subcommand)]
pub enum Commands {
    /// Run the Bridge HTTP/REST/SSE/Web UI/MCP server and background bridges.
    Serve(ServeArgs),
    /// Run the line-delimited JSON-RPC stdio-to-HTTP MCP bridge for local clients.
    McpStdio(McpStdioArgs),
    /// Manage scoped bearer authentication tokens.
    Token {
        /// Token subcommand.
        #[command(subcommand)]
        action: TokenCmd,
    },
    /// Manage tracked projects and shared agent context.
    Project {
        /// Project subcommand.
        #[command(subcommand)]
        action: ProjectCmd,
    },
    /// Synchronize open GitHub pull requests into a Bridge project.
    SyncGithub(SyncGitHubArgs),
    /// Print copy-pasteable MCP and remote tunnel configuration snippets.
    ConfigSnippet(ConfigSnippetArgs),
    /// Check that agents will run unattended: hub, dispatcher, config, folders, sign-ins and push.
    /// Exits non-zero, with a reason for each failure.
    Doctor(DoctorArgs),
    /// Run the Auto-Routing Session Dispatcher daemon (ships disabled until opted in).
    Dispatch(DispatchArgs),
    /// Create a WAL-safe backup of the hub database and referenced attachments.
    Backup(BackupArgs),
    /// Verify a backup directory and restore the hub database and attachments.
    Restore(RestoreArgs),
    /// Inspect or acquire Hub build leases for coordinating heavy compilation and test commands.
    Lease {
        /// Build-lease subcommand.
        #[command(subcommand)]
        action: LeaseCmd,
    },
    /// Inspect and evaluate Bridge skills (`SKILL.md` v2).
    Skill {
        /// Skill subcommand.
        #[command(subcommand)]
        action: SkillCmd,
    },
}

/// Subcommands for `bridge skill`.
#[derive(Debug, Subcommand)]
pub enum SkillCmd {
    /// Run deterministic and semantic skill trigger evaluations (`should_fire` / `must_not_fire`).
    Eval(SkillEvalArgs),
}

/// Arguments for `bridge skill eval`.
#[derive(Debug, Args)]
pub struct SkillEvalArgs {
    /// Local `SKILL.md` file or directory containing `SKILL.md` files to evaluate offline.
    #[arg(long)]
    pub path: Option<PathBuf>,
    /// Project slug in the Bridge SQLite database to evaluate (env `BRIDGE_PROJECT`).
    #[arg(long)]
    pub project: Option<String>,
    /// SQLite database path when evaluating a project (env `BRIDGE_DB`, default `~/.local/share/bridge/bridge.db`).
    #[arg(long)]
    pub db: Option<PathBuf>,
    /// Filter to a single skill by ID or case-insensitive name.
    #[arg(long)]
    pub skill: Option<String>,
    /// Include skills with zero eval cases in the report.
    #[arg(long)]
    pub include_untested: bool,
    /// Print the raw JSON [`bridge_core::ProjectSkillEvalReport`].
    #[arg(long)]
    pub json: bool,
}

/// Subcommands for `bridge lease`.
#[derive(Debug, Subcommand)]
pub enum LeaseCmd {
    /// Display live Hub build-lease pool status, CPU load, active leases, and queued waiters.
    Status(LeaseStatusArgs),
    /// Acquire a Hub build lease, execute a command with CPU/job bounds, and release on exit.
    Run(LeaseRunArgs),
}

/// Arguments for `bridge lease status`.
#[derive(Debug, Args)]
pub struct LeaseStatusArgs {
    /// Hub base URL (env `BRIDGE_LEASE_URL`, fallback `BRIDGE_HUB_URL`, default `http://127.0.0.1:7777`).
    #[arg(long, alias = "url")]
    pub hub: Option<String>,
    /// Local Hub Unix-domain socket path (env `BRIDGE_LEASE_SOCK`).
    #[arg(long)]
    pub sock: Option<PathBuf>,
    /// Bearer token (env `BRIDGE_LEASE_TOKEN`, fallback `BRIDGE_TOKEN`).
    #[arg(long)]
    pub token: Option<String>,
    /// Print the raw JSON [`bridge_core::BuildLeaseSnapshot`].
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `bridge lease run`.
#[derive(Debug, Args)]
pub struct LeaseRunArgs {
    /// Owning project slug (env `BRIDGE_LEASE_PROJECT`, default `external`).
    #[arg(long)]
    pub project: Option<String>,
    /// Holder / agent identifier (env `BRIDGE_LEASE_AGENT`, default `cli`).
    #[arg(long)]
    pub holder: Option<String>,
    /// Short command or build label (defaults to `<cmd>` basename + subcommand).
    #[arg(long)]
    pub label: Option<String>,
    /// Desired build pool units (defaults to 4, clamped by Hub pool capacity).
    #[arg(long)]
    pub units: Option<usize>,
    /// Explicit build priority (`high`, `normal`, or `low`; omitted inherits project setting).
    #[arg(long)]
    pub priority: Option<BuildPriority>,
    /// Hub base URL (env `BRIDGE_LEASE_URL`, fallback `BRIDGE_HUB_URL`, default `http://127.0.0.1:7777`).
    #[arg(long, alias = "url")]
    pub hub: Option<String>,
    /// Local Hub Unix-domain socket path (env `BRIDGE_LEASE_SOCK`).
    #[arg(long)]
    pub sock: Option<PathBuf>,
    /// Bearer token (env `BRIDGE_LEASE_TOKEN`, fallback `BRIDGE_TOKEN`).
    #[arg(long)]
    pub token: Option<String>,
    /// Skip wrapping the child process with `/usr/bin/nice` (also set by `BRIDGE_LEASE_SKIP_NICE=1`).
    #[arg(long)]
    pub no_renice: bool,
    /// Command and arguments to execute under the acquired build lease.
    #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
    pub command: Vec<String>,
}

/// Arguments for `bridge serve`.
#[derive(Debug, Args)]
#[allow(clippy::struct_excessive_bools)] // independent command-line switches
pub struct ServeArgs {
    /// Optional TOML configuration file path (CLI flags override file values).
    #[arg(long)]
    pub config: Option<PathBuf>,
    /// Interface address to bind (default `127.0.0.1`).
    #[arg(long)]
    pub host: Option<String>,
    /// TCP port to listen on (default `7777`).
    #[arg(long)]
    pub port: Option<u16>,
    /// SQLite database path (env `BRIDGE_DB`, default `~/.local/share/bridge/bridge.db`).
    #[arg(long)]
    pub db: Option<PathBuf>,
    /// Required to bind a non-loopback address (forbidden with `--dev-no-auth`).
    #[arg(long)]
    pub allow_remote: bool,
    /// Disable bearer auth on loopback ONLY (injects `dev-admin`/`admin`; forbidden remotely).
    #[arg(long)]
    pub dev_no_auth: bool,
    /// Optional Discord channel ID for bidirectional mirroring.
    #[arg(long)]
    pub discord_channel: Option<String>,
    /// Environment variable holding the Discord bot token (default `BRIDGE_DISCORD_BOT_TOKEN`, fallback `DISCORD_BOT_TOKEN`).
    #[arg(long)]
    pub discord_token_env: Option<String>,
    /// Optional default GitHub `owner/repo` fallback when a project has no `repo`.
    #[arg(long)]
    pub github_repo: Option<String>,
    /// Periodic background GitHub PR sync interval in seconds (default `120`; `0` disables).
    #[arg(long, default_value_t = CLI_DEFAULT_GITHUB_SYNC_SECS)]
    pub github_sync_secs: u64,
    /// Optional default project slug for inbound Discord messages (env `BRIDGE_PROJECT`).
    #[arg(long)]
    pub default_project: Option<String>,
    /// Optional path to `dispatch.toml` for the embedded auto-routing session dispatcher
    /// (defaults to `~/.local/share/bridge/dispatch.toml` when present and `enabled = true`).
    #[arg(long)]
    pub dispatch_config: Option<PathBuf>,
    /// Disable the embedded auto-routing session dispatcher even when `dispatch.toml` is enabled.
    #[arg(long)]
    pub no_dispatch: bool,
    /// Hour of the day, in the hub's local time, when each project's daily report is due.
    #[arg(long, default_value_t = crate::daily_report::DEFAULT_DAILY_REPORT_HOUR,
          value_parser = clap::value_parser!(i8).range(0..=23))]
    pub daily_report_hour: i8,
    /// Do not publish daily reports.
    #[arg(long)]
    pub no_daily_report: bool,
    /// Total attachment storage quota across all projects in GiB (default `50`; env `BRIDGE_MAX_ATTACHMENT_STORAGE_BYTES` overrides in bytes).
    #[arg(long)]
    pub max_attachment_storage_gib: Option<u64>,
}

impl Default for ServeArgs {
    fn default() -> Self {
        Self {
            config: None,
            host: None,
            port: None,
            db: None,
            allow_remote: false,
            dev_no_auth: false,
            discord_channel: None,
            discord_token_env: None,
            github_repo: None,
            github_sync_secs: CLI_DEFAULT_GITHUB_SYNC_SECS,
            default_project: None,
            dispatch_config: None,
            no_dispatch: false,
            daily_report_hour: crate::daily_report::DEFAULT_DAILY_REPORT_HOUR,
            no_daily_report: false,
            max_attachment_storage_gib: None,
        }
    }
}

/// Arguments for `bridge mcp-stdio`.
#[derive(Debug, Args)]
pub struct McpStdioArgs {
    /// Base URL of the Bridge hub (env `BRIDGE_HUB_URL`, default `http://127.0.0.1:7777`).
    #[arg(long, alias = "url")]
    pub hub: Option<String>,
    /// Environment variable containing the bearer token.
    #[arg(long, default_value = ENV_BRIDGE_TOKEN)]
    pub token_env: String,
}

/// Subcommands for `bridge token`.
#[derive(Debug, Subcommand)]
pub enum TokenCmd {
    /// Create and print a new bearer token (plaintext is shown once).
    Create {
        /// Agent or operator handle authenticated by this token.
        #[arg(long, alias = "agent-id")]
        agent: String,
        /// Authorization role (`admin`, `agent`, or `readonly`).
        #[arg(long)]
        role: String,
        /// Human-readable label for this token.
        #[arg(long)]
        name: Option<String>,
        /// Model bound to this token (e.g. `claude-opus-5-5`). When set, the hub records it for
        /// the agent's reviews, items, and presence instead of trusting self-reported models.
        #[arg(long)]
        model: Option<String>,
        /// SQLite database path (env `BRIDGE_DB`, default `~/.local/share/bridge/bridge.db`).
        #[arg(long)]
        db: Option<PathBuf>,
    },
    /// List issued token metadata (never displays secrets).
    List {
        /// SQLite database path (env `BRIDGE_DB`, default `~/.local/share/bridge/bridge.db`).
        #[arg(long)]
        db: Option<PathBuf>,
    },
    /// Revoke an active bearer token by its record ID.
    Revoke {
        /// Token record ID to revoke.
        id: String,
        /// SQLite database path (env `BRIDGE_DB`, default `~/.local/share/bridge/bridge.db`).
        #[arg(long)]
        db: Option<PathBuf>,
    },
}

/// Arguments for `bridge project upsert`.
#[derive(Debug, Args)]
pub struct ProjectUpsertArgs {
    /// Unique URL-safe project slug.
    #[arg(long)]
    pub slug: String,
    /// Human-readable project name.
    #[arg(long)]
    pub name: String,
    /// Optional high-level project goal or mission statement.
    #[arg(long)]
    pub goal: Option<String>,
    /// Optional GitHub `owner/repo` slug.
    #[arg(long)]
    pub repo: Option<String>,
    /// Default git branch (defaults to `main` for new projects; omitted updates keep the stored branch).
    #[arg(long)]
    pub default_branch: Option<String>,
    /// Relevant local codepaths or repository URLs (repeatable).
    #[arg(long = "codepath")]
    pub codepaths: Vec<String>,
    /// Concise conventions, build commands, and rules for agents.
    #[arg(long)]
    pub conventions: Option<String>,
    /// Optional per-project Discord channel snowflake ID for connector routing.
    #[arg(long = "discord-channel")]
    pub discord_channel_id: Option<String>,
    /// Optional per-project Discord webhook URL for persona mirroring (token masked in output).
    #[arg(long = "discord-webhook-url")]
    pub discord_webhook_url: Option<String>,
    /// SQLite database path (env `BRIDGE_DB`, default `~/.local/share/bridge/bridge.db`).
    #[arg(long)]
    pub db: Option<PathBuf>,
}

/// Subcommands for `bridge project`.
#[derive(Debug, Subcommand)]
pub enum ProjectCmd {
    /// Create or update a project and its shared agent context.
    Upsert(Box<ProjectUpsertArgs>),
    /// List tracked projects.
    List {
        /// SQLite database path (env `BRIDGE_DB`, default `~/.local/share/bridge/bridge.db`).
        #[arg(long)]
        db: Option<PathBuf>,
    },
}

/// Arguments for `bridge sync-github`.
#[derive(Debug, Args)]
pub struct SyncGitHubArgs {
    /// Target Bridge project slug (env `BRIDGE_PROJECT`).
    #[arg(long)]
    pub project: Option<String>,
    /// Optional GitHub `owner/repo` override (defaults to project's `repo`).
    #[arg(long)]
    pub repo: Option<String>,
    /// Optional specific PR numbers to synchronize instead of all open PRs.
    #[arg(long = "pr")]
    pub pr_numbers: Vec<u64>,
    /// SQLite database path (env `BRIDGE_DB`, default `~/.local/share/bridge/bridge.db`).
    #[arg(long)]
    pub db: Option<PathBuf>,
}

/// Arguments for `bridge config-snippet`.
#[derive(Debug, Args)]
pub struct ConfigSnippetArgs {
    /// Bridge hub base URL (env `BRIDGE_HUB_URL`, default `http://127.0.0.1:7777`).
    #[arg(long)]
    pub hub_url: Option<String>,
    /// Project slug shown in client environment examples (env `BRIDGE_PROJECT`, default `my-app`).
    #[arg(long)]
    pub project: Option<String>,
    /// Substitute an explicit token placeholder string (defaults to `<YOUR_BRIDGE_TOKEN>` when passed bare).
    #[arg(long, num_args = 0..=1, default_missing_value = "<YOUR_BRIDGE_TOKEN>")]
    pub token_placeholder: Option<String>,
}

/// Arguments for `bridge doctor`.
#[derive(Debug, Args)]
pub struct DoctorArgs {
    /// SQLite database path (env `BRIDGE_DB`, default `~/.local/share/bridge/bridge.db`).
    #[arg(long)]
    pub db: Option<PathBuf>,
    /// Dispatcher config to check (default `~/.local/share/bridge/dispatch.toml`).
    #[arg(long)]
    pub dispatch_config: Option<PathBuf>,
    /// Hub base URL (default: the config's `hub_url`, then env `BRIDGE_HUB_URL`).
    #[arg(long)]
    pub hub: Option<String>,
    /// You run `bridge dispatch` yourself, so the hub's built-in dispatcher may be off.
    #[arg(long)]
    pub external_dispatcher: bool,
    /// Discord bot token environment variable name to check for presence (falls back to `DISCORD_BOT_TOKEN`).
    #[arg(long, default_value = CLI_DEFAULT_DISCORD_TOKEN_ENV)]
    pub discord_token_env: String,
}

/// Arguments for `bridge dispatch`.
#[derive(Debug, Args)]
pub struct DispatchArgs {
    /// Path to `dispatch.toml` (defaults to `~/.local/share/bridge/dispatch.toml`).
    #[arg(long)]
    pub config: Option<PathBuf>,
    /// Print or write a safe starter `dispatch.toml` (`enabled = false`) and exit.
    #[arg(long)]
    pub init_config: bool,
    /// Evaluate routing, provenance, waiters, and caps without claiming routes or spawning CLIs.
    #[arg(long)]
    pub dry_run: bool,
    /// Process one catch-up sweep and exit instead of running continuously.
    #[arg(long)]
    pub once: bool,
    /// Optional starting sequence cursor override (default: current latest seq on Hub).
    #[arg(long)]
    pub since_seq: Option<i64>,
}

/// Arguments for `bridge backup`.
#[derive(Debug, Args)]
pub struct BackupArgs {
    /// Destination directory for the backup bundle (must not already exist).
    pub output: PathBuf,
    /// SQLite database path (env `BRIDGE_DB`, default `~/.local/share/bridge/bridge.db`).
    #[arg(long)]
    pub db: Option<PathBuf>,
}

/// Arguments for `bridge restore`.
#[derive(Debug, Args)]
pub struct RestoreArgs {
    /// Backup directory created by `bridge backup`.
    pub backup: PathBuf,
    /// SQLite database path to restore into (env `BRIDGE_DB`, default `~/.local/share/bridge/bridge.db`).
    #[arg(long)]
    pub db: Option<PathBuf>,
    /// Replace an existing database and attachments (previous data is moved to a rollback folder).
    #[arg(long)]
    pub force: bool,
    /// Verify the backup manifest, checksums, integrity, and attachments without modifying data.
    #[arg(long)]
    pub verify_only: bool,
}

/// Returns the default dispatcher config path (`~/.local/share/bridge/dispatch.toml`).
#[must_use]
pub fn default_dispatch_config_path() -> PathBuf {
    if let Some(home) = non_empty_env("HOME") {
        PathBuf::from(home)
            .join(".local")
            .join("share")
            .join("bridge")
            .join("dispatch.toml")
    } else {
        PathBuf::from("./dispatch.toml")
    }
}

/// Dispatches a parsed [`Cli`] command.
///
/// # Errors
/// Returns an error if configuration validation, storage, networking, or a bridge fails.
pub async fn run(cli: Cli) -> Result<ExitCode> {
    match cli.command {
        Commands::Serve(args) => {
            serve::run_serve(args).await?;
            Ok(ExitCode::SUCCESS)
        }
        Commands::McpStdio(args) => {
            commands::run_mcp_stdio(args).await?;
            Ok(ExitCode::SUCCESS)
        }
        Commands::Token { action } => {
            commands::run_token(action).await?;
            Ok(ExitCode::SUCCESS)
        }
        Commands::Project { action } => {
            commands::run_project(action).await?;
            Ok(ExitCode::SUCCESS)
        }
        Commands::SyncGithub(args) => {
            commands::run_sync_github(args).await?;
            Ok(ExitCode::SUCCESS)
        }
        Commands::ConfigSnippet(args) => {
            commands::run_config_snippet(&args);
            Ok(ExitCode::SUCCESS)
        }
        Commands::Doctor(args) => {
            doctor::run_doctor(args).await?;
            Ok(ExitCode::SUCCESS)
        }
        Commands::Dispatch(args) => {
            commands::run_dispatch(args).await?;
            Ok(ExitCode::SUCCESS)
        }
        Commands::Backup(args) => {
            backup::run_backup(&args)?;
            Ok(ExitCode::SUCCESS)
        }
        Commands::Restore(args) => {
            backup::run_restore(&args)?;
            Ok(ExitCode::SUCCESS)
        }
        Commands::Lease { action } => lease::run_lease(action).await,
        Commands::Skill { action } => skill::run_skill(action).await,
    }
}
