//! Configuration schema and validation for Collab.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{CollabError, CollabResult};

/// Default bind host (loopback only).
pub const DEFAULT_HOST: &str = "127.0.0.1";

/// Default HTTP/MCP listen port.
pub const DEFAULT_PORT: u16 = 8420;

/// Default `SQLite` database file path.
pub const DEFAULT_DB_PATH: &str = "collab.db";

/// Default environment variable holding the Discord bot token.
pub const DEFAULT_DISCORD_BOT_TOKEN_ENV: &str = "COLLAB_DISCORD_BOT_TOKEN";

/// Default polling interval in seconds for the Discord bridge.
pub const DEFAULT_DISCORD_POLL_SECS: u64 = 15;

/// Default polling interval in seconds for the GitHub bridge.
pub const DEFAULT_GITHUB_POLL_SECS: u64 = 30;

/// Top-level runtime configuration for `collab-server`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CollabConfig {
    /// Interface address to bind (defaults to `"127.0.0.1"`).
    pub host: String,
    /// TCP port to listen on (defaults to `8420`).
    pub port: u16,
    /// Path to the `SQLite` database file (defaults to `"collab.db"`).
    pub db_path: PathBuf,
    /// Must be `true` to bind a non-loopback host address.
    pub allow_remote: bool,
    /// Development-only flag that disables bearer token enforcement on loopback.
    pub dev_no_auth: bool,
    /// Discord bridge settings.
    pub discord: DiscordConfig,
    /// GitHub bridge settings.
    pub github: GitHubConfig,
}

impl Default for CollabConfig {
    fn default() -> Self {
        Self {
            host: DEFAULT_HOST.to_string(),
            port: DEFAULT_PORT,
            db_path: PathBuf::from(DEFAULT_DB_PATH),
            allow_remote: false,
            dev_no_auth: false,
            discord: DiscordConfig::default(),
            github: GitHubConfig::default(),
        }
    }
}

impl CollabConfig {
    /// Parses a [`CollabConfig`] from a TOML string.
    ///
    /// # Errors
    /// Returns [`CollabError::InvalidInput`] if the TOML is malformed.
    pub fn from_toml_str(input: &str) -> CollabResult<Self> {
        toml::from_str(input)
            .map_err(|err| CollabError::InvalidInput(format!("invalid collab config TOML: {err}")))
    }

    /// Loads and parses a [`CollabConfig`] from disk.
    ///
    /// # Errors
    /// Returns [`CollabError::InvalidInput`] if the file cannot be read or parsed.
    pub fn load_file(path: &Path) -> CollabResult<Self> {
        let raw = std::fs::read_to_string(path).map_err(|err| {
            CollabError::InvalidInput(format!("failed to read config '{}': {err}", path.display()))
        })?;
        Self::from_toml_str(&raw)
    }

    /// Formats `host:port` suitable for TCP binding (bracketing IPv6 literals).
    #[must_use]
    pub fn bind_addr(&self) -> String {
        if self.host.contains(':') && !self.host.starts_with('[') {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }

    /// Validates configuration invariants and safety guardrails.
    ///
    /// # Errors
    /// Returns [`CollabError::InvalidInput`] if safety constraints or enabled bridge
    /// settings are invalid.
    pub fn validate(&self) -> CollabResult<()> {
        let host = self.host.trim();
        if host.is_empty() {
            return Err(CollabError::InvalidInput(
                "host must not be empty".to_string(),
            ));
        }

        if !self.allow_remote && !is_loopback_host(host) {
            return Err(CollabError::InvalidInput(format!(
                "refusing to bind non-loopback host '{host}' without allow_remote = true"
            )));
        }

        if self.dev_no_auth && self.allow_remote {
            return Err(CollabError::InvalidInput(
                "dev_no_auth cannot be enabled together with allow_remote".to_string(),
            ));
        }

        if self.discord.enabled {
            let has_channel = self
                .discord
                .channel_id
                .as_deref()
                .is_some_and(|id| !id.trim().is_empty());
            if !has_channel {
                return Err(CollabError::InvalidInput(
                    "discord.channel_id must be set when discord.enabled = true".to_string(),
                ));
            }
            if self.discord.bot_token_env.trim().is_empty() {
                return Err(CollabError::InvalidInput(
                    "discord.bot_token_env must not be empty when discord.enabled = true"
                        .to_string(),
                ));
            }
            if self.discord.poll_interval_secs == 0 {
                return Err(CollabError::InvalidInput(
                    "discord.poll_interval_secs must be >= 1".to_string(),
                ));
            }
        }

        if self.github.enabled && self.github.poll_interval_secs == 0 {
            return Err(CollabError::InvalidInput(
                "github.poll_interval_secs must be >= 1".to_string(),
            ));
        }

        Ok(())
    }
}

/// Configuration for the Discord channel bridge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DiscordConfig {
    /// Target Discord channel ID to mirror.
    pub channel_id: Option<String>,
    /// Environment variable name holding the Discord bot token.
    pub bot_token_env: String,
    /// Polling cadence in seconds.
    pub poll_interval_secs: u64,
    /// Whether the Discord bridge is active.
    pub enabled: bool,
}

impl Default for DiscordConfig {
    fn default() -> Self {
        Self {
            channel_id: None,
            bot_token_env: DEFAULT_DISCORD_BOT_TOKEN_ENV.to_string(),
            poll_interval_secs: DEFAULT_DISCORD_POLL_SECS,
            enabled: false,
        }
    }
}

/// Configuration for the GitHub PR/review bridge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GitHubConfig {
    /// Optional default `owner/repo` when a project does not specify one.
    pub default_repo: Option<String>,
    /// Polling cadence in seconds.
    pub poll_interval_secs: u64,
    /// Whether the GitHub bridge is active.
    pub enabled: bool,
}

impl Default for GitHubConfig {
    fn default() -> Self {
        Self {
            default_repo: None,
            poll_interval_secs: DEFAULT_GITHUB_POLL_SECS,
            enabled: false,
        }
    }
}

fn is_loopback_host(host: &str) -> bool {
    let trimmed = host.trim_matches(['[', ']']);
    if trimmed.eq_ignore_ascii_case("localhost") {
        return true;
    }
    trimmed
        .parse::<std::net::IpAddr>()
        .is_ok_and(|ip| ip.is_loopback())
}
