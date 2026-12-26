//! Clap CLI definitions and subcommand dispatch for the `collab` binary.

mod commands;
mod serve;

use std::path::PathBuf;

use anyhow::Result;
use clap::{Args, Parser, Subcommand};

pub use self::serve::resolve_serve_config;

/// Default CLI bind host (loopback only).
pub const CLI_DEFAULT_HOST: &str = "127.0.0.1";
/// Default CLI HTTP/MCP listen port.
pub const CLI_DEFAULT_PORT: u16 = 7777;
/// Default CLI SQLite database path.
pub const CLI_DEFAULT_DB_PATH: &str = "./collab.db";
/// Default Discord bot token environment variable name.
pub const CLI_DEFAULT_DISCORD_TOKEN_ENV: &str = "DISCORD_BOT_TOKEN";

/// Multi-agent collaboration hub (MCP Streamable HTTP + Web UI + REST/SSE + GitHub & Discord bridges).
#[derive(Debug, Parser)]
#[command(name = "collab", version, about)]
pub struct Cli {
    /// Subcommand to execute.
    #[command(subcommand)]
    pub command: Commands,
}

/// Supported `collab` CLI subcommands.
#[derive(Debug, Subcommand)]
pub enum Commands {
    /// Run the Collab HTTP/REST/SSE/Web UI/MCP server and background bridges.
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
    /// Synchronize open GitHub pull requests into a Collab project.
    SyncGithub(SyncGitHubArgs),
    /// Print copy-pasteable MCP and remote tunnel configuration snippets.
    ConfigSnippet(ConfigSnippetArgs),
    /// Run diagnostics against SQLite storage, tokens, projects, `gh`, and bridge env vars.
    Doctor(DoctorArgs),
}

/// Arguments for `collab serve`.
#[derive(Debug, Default, Args)]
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
    /// SQLite database path (default `./collab.db`).
    #[arg(long)]
    pub db: Option<PathBuf>,
    /// Required to bind a non-loopback address (forbidden with `--dev-no-auth`).
    #[arg(long)]
    pub allow_remote: bool,
    /// Disable bearer auth on loopback ONLY (injects `zane`/`admin`; forbidden remotely).
    #[arg(long)]
    pub dev_no_auth: bool,
    /// Optional Discord channel ID for bidirectional mirroring.
    #[arg(long)]
    pub discord_channel: Option<String>,
    /// Environment variable holding the Discord bot token (default `DISCORD_BOT_TOKEN`).
    #[arg(long)]
    pub discord_token_env: Option<String>,
    /// Optional default GitHub `owner/repo` fallback when a project has no `repo`.
    #[arg(long)]
    pub github_repo: Option<String>,
    /// Optional default project slug for inbound Discord messages.
    #[arg(long)]
    pub default_project: Option<String>,
}

/// Arguments for `collab mcp-stdio`.
#[derive(Debug, Args)]
pub struct McpStdioArgs {
    /// Base URL of the Collab hub (e.g. `http://127.0.0.1:7777` or `https://hub.example.com`).
    #[arg(long, alias = "url")]
    pub hub: String,
    /// Environment variable containing the bearer token.
    #[arg(long, default_value = "COLLAB_TOKEN")]
    pub token_env: String,
}

/// Subcommands for `collab token`.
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
        /// SQLite database path.
        #[arg(long, default_value = CLI_DEFAULT_DB_PATH)]
        db: PathBuf,
    },
    /// List issued token metadata (never displays secrets).
    List {
        /// SQLite database path.
        #[arg(long, default_value = CLI_DEFAULT_DB_PATH)]
        db: PathBuf,
    },
    /// Revoke an active bearer token by its record ID.
    Revoke {
        /// Token record ID to revoke.
        id: String,
        /// SQLite database path.
        #[arg(long, default_value = CLI_DEFAULT_DB_PATH)]
        db: PathBuf,
    },
}

/// Subcommands for `collab project`.
#[derive(Debug, Subcommand)]
pub enum ProjectCmd {
    /// Create or update a project and its shared agent context.
    Upsert {
        /// Unique URL-safe project slug.
        #[arg(long)]
        slug: String,
        /// Human-readable project name.
        #[arg(long)]
        name: String,
        /// Optional high-level project goal or mission statement.
        #[arg(long)]
        goal: Option<String>,
        /// Optional GitHub `owner/repo` slug.
        #[arg(long)]
        repo: Option<String>,
        /// Default git branch (default `main`).
        #[arg(long, default_value = "main")]
        default_branch: String,
        /// Relevant local codepaths or repository URLs (repeatable).
        #[arg(long = "codepath")]
        codepaths: Vec<String>,
        /// Concise conventions, build commands, and rules for agents.
        #[arg(long)]
        conventions: Option<String>,
        /// Optional per-project Discord channel snowflake ID for bridge routing.
        #[arg(long = "discord-channel")]
        discord_channel_id: Option<String>,
        /// SQLite database path.
        #[arg(long, default_value = CLI_DEFAULT_DB_PATH)]
        db: PathBuf,
    },
    /// List tracked projects.
    List {
        /// SQLite database path.
        #[arg(long, default_value = CLI_DEFAULT_DB_PATH)]
        db: PathBuf,
    },
}

/// Arguments for `collab sync-github`.
#[derive(Debug, Args)]
pub struct SyncGitHubArgs {
    /// Target Collab project slug.
    #[arg(long)]
    pub project: String,
    /// Optional GitHub `owner/repo` override (defaults to project's `repo`).
    #[arg(long)]
    pub repo: Option<String>,
    /// Optional specific PR numbers to synchronize instead of all open PRs.
    #[arg(long = "pr")]
    pub pr_numbers: Vec<u64>,
    /// SQLite database path.
    #[arg(long, default_value = CLI_DEFAULT_DB_PATH)]
    pub db: PathBuf,
}

/// Arguments for `collab config-snippet`.
#[derive(Debug, Args)]
pub struct ConfigSnippetArgs {
    /// Collab hub base URL.
    #[arg(long, default_value = "http://127.0.0.1:7777")]
    pub hub_url: String,
    /// Project slug shown in client environment examples.
    #[arg(long, default_value = "penny")]
    pub project: String,
    /// Substitute an explicit token placeholder string (defaults to `<YOUR_COLLAB_TOKEN>` when passed bare).
    #[arg(long, num_args = 0..=1, default_missing_value = "<YOUR_COLLAB_TOKEN>")]
    pub token_placeholder: Option<String>,
}

/// Arguments for `collab doctor`.
#[derive(Debug, Args)]
pub struct DoctorArgs {
    /// SQLite database path.
    #[arg(long, default_value = CLI_DEFAULT_DB_PATH)]
    pub db: PathBuf,
    /// Discord bot token environment variable name to check for presence.
    #[arg(long, default_value = CLI_DEFAULT_DISCORD_TOKEN_ENV)]
    pub discord_token_env: String,
}

/// Dispatches a parsed [`Cli`] command.
///
/// # Errors
/// Returns an error if configuration validation, storage, networking, or a bridge fails.
pub async fn run(cli: Cli) -> Result<()> {
    match cli.command {
        Commands::Serve(args) => serve::run_serve(args).await,
        Commands::McpStdio(args) => commands::run_mcp_stdio(args).await,
        Commands::Token { action } => commands::run_token(action).await,
        Commands::Project { action } => commands::run_project(action).await,
        Commands::SyncGithub(args) => commands::run_sync_github(args).await,
        Commands::ConfigSnippet(args) => {
            commands::run_config_snippet(&args);
            Ok(())
        }
        Commands::Doctor(args) => commands::run_doctor(args).await,
    }
}
