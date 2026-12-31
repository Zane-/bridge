//! Configuration schema and validation for Bridge.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{BridgeError, BridgeResult};

/// Default bind host (loopback only).
pub const DEFAULT_HOST: &str = "127.0.0.1";

/// Default HTTP/MCP listen port.
pub const DEFAULT_PORT: u16 = 8420;

/// Default `SQLite` database file path.
pub const DEFAULT_DB_PATH: &str = "bridge.db";

/// Default environment variable holding the Discord bot token.
pub const DEFAULT_DISCORD_BOT_TOKEN_ENV: &str = "BRIDGE_DISCORD_BOT_TOKEN";

/// Fallback environment variable holding the Discord bot token when [`DEFAULT_DISCORD_BOT_TOKEN_ENV`] is unset.
pub const FALLBACK_DISCORD_BOT_TOKEN_ENV: &str = "DISCORD_BOT_TOKEN";

/// Default polling interval in seconds for the Discord bridge.
pub const DEFAULT_DISCORD_POLL_SECS: u64 = 15;

/// Default polling interval in seconds for the GitHub bridge.
pub const DEFAULT_GITHUB_POLL_SECS: u64 = 30;

/// Default host memory utilization high watermark (%) that triggers MCP throttling.
pub const DEFAULT_MEMORY_THROTTLE_HIGH_WATERMARK_PERCENT: u8 = 88;

/// Default minimum available host memory floor (MiB) before MCP throttling engages.
pub const DEFAULT_MEMORY_THROTTLE_MIN_AVAILABLE_MIB: u64 = 4_096;

/// Default base `retry_after_secs` returned to throttled MCP callers.
pub const DEFAULT_MEMORY_THROTTLE_BASE_RETRY_SECS: u64 = 5;

/// Default maximum `retry_after_secs` returned under sustained or critical memory pressure.
pub const DEFAULT_MEMORY_THROTTLE_MAX_RETRY_SECS: u64 = 60;

/// Default cache window (ms) for host memory sampling.
pub const DEFAULT_MEMORY_THROTTLE_SAMPLE_CACHE_MS: u64 = 2_000;

/// Top-level runtime configuration for `bridge-server`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BridgeConfig {
    /// Interface address to bind (defaults to `"127.0.0.1"`).
    pub host: String,
    /// TCP port to listen on (defaults to `8420`).
    pub port: u16,
    /// Path to the `SQLite` database file (defaults to `"bridge.db"`).
    pub db_path: PathBuf,
    /// Must be `true` to bind a non-loopback host address.
    pub allow_remote: bool,
    /// Development-only flag that disables bearer token enforcement on loopback.
    pub dev_no_auth: bool,
    /// Discord bridge settings.
    pub discord: DiscordConfig,
    /// GitHub bridge settings.
    pub github: GitHubConfig,
    /// Voice call settings.
    pub voice: VoiceConfig,
    /// Host memory-pressure admission control settings for the MCP server.
    pub memory_throttle: MemoryThrottleConfig,
}

impl Default for BridgeConfig {
    fn default() -> Self {
        Self {
            host: DEFAULT_HOST.to_string(),
            port: DEFAULT_PORT,
            db_path: PathBuf::from(DEFAULT_DB_PATH),
            allow_remote: false,
            dev_no_auth: false,
            discord: DiscordConfig::default(),
            github: GitHubConfig::default(),
            voice: VoiceConfig::default(),
            memory_throttle: MemoryThrottleConfig::default(),
        }
    }
}

impl BridgeConfig {
    /// Parses a [`BridgeConfig`] from a TOML string.
    ///
    /// # Errors
    /// Returns [`BridgeError::InvalidInput`] if the TOML is malformed.
    pub fn from_toml_str(input: &str) -> BridgeResult<Self> {
        toml::from_str(input)
            .map_err(|err| BridgeError::InvalidInput(format!("invalid bridge config TOML: {err}")))
    }

    /// Loads and parses a [`BridgeConfig`] from disk.
    ///
    /// # Errors
    /// Returns [`BridgeError::InvalidInput`] if the file cannot be read or parsed.
    pub fn load_file(path: &Path) -> BridgeResult<Self> {
        let raw = std::fs::read_to_string(path).map_err(|err| {
            BridgeError::InvalidInput(format!("failed to read config '{}': {err}", path.display()))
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
    /// Returns [`BridgeError::InvalidInput`] if safety constraints or enabled bridge
    /// settings are invalid.
    pub fn validate(&self) -> BridgeResult<()> {
        let host = self.host.trim();
        if host.is_empty() {
            return Err(BridgeError::InvalidInput(
                "host must not be empty".to_string(),
            ));
        }

        if !self.allow_remote && !is_loopback_host(host) {
            return Err(BridgeError::InvalidInput(format!(
                "refusing to bind non-loopback host '{host}' without allow_remote = true"
            )));
        }

        if self.dev_no_auth && self.allow_remote {
            return Err(BridgeError::InvalidInput(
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
                return Err(BridgeError::InvalidInput(
                    "discord.channel_id must be set when discord.enabled = true".to_string(),
                ));
            }
            if self.discord.bot_token_env.trim().is_empty() {
                return Err(BridgeError::InvalidInput(
                    "discord.bot_token_env must not be empty when discord.enabled = true"
                        .to_string(),
                ));
            }
            if self.discord.poll_interval_secs == 0 {
                return Err(BridgeError::InvalidInput(
                    "discord.poll_interval_secs must be >= 1".to_string(),
                ));
            }
        }

        if self.github.enabled && self.github.poll_interval_secs == 0 {
            return Err(BridgeError::InvalidInput(
                "github.poll_interval_secs must be >= 1".to_string(),
            ));
        }

        if self.voice.enabled {
            let url = self.voice.livekit_url.as_deref().unwrap_or_default().trim();
            if !(url.starts_with("ws://") || url.starts_with("wss://")) {
                return Err(BridgeError::InvalidInput(
                    "voice.livekit_url must be a ws:// or wss:// URL when voice.enabled = true"
                        .to_string(),
                ));
            }
        }

        self.memory_throttle.validate()?;

        Ok(())
    }
}

/// Configuration for host memory-pressure throttling on the MCP server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MemoryThrottleConfig {
    /// Whether host memory-pressure admission control is active on MCP `tools/call` requests.
    pub enabled: bool,
    /// Reject non-exempt MCP tool calls when host memory utilization reaches or exceeds this
    /// percentage (`1..=99`, default: `88`).
    pub high_watermark_percent: u8,
    /// Also reject when host available RAM falls below this floor in MiB (`0` disables the floor,
    /// default: `4096`).
    pub min_available_mib: u64,
    /// Also reject when the OS reports elevated VM pressure (macOS `kern.memorystatus_vm_pressure_level`
    /// >= Warn; default: `true`).
    pub respect_os_pressure: bool,
    /// Base `retry_after_secs` hint returned to throttled callers (default: `5`, must be `>= 1`).
    pub base_retry_after_secs: u64,
    /// Upper bound for server-suggested `retry_after_secs` under sustained or critical pressure
    /// (default: `60`, must be `>= base_retry_after_secs`).
    pub max_retry_after_secs: u64,
    /// Duration in milliseconds to cache host memory readings between samples (default: `2000`).
    pub sample_cache_ms: u64,
}

impl Default for MemoryThrottleConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            high_watermark_percent: DEFAULT_MEMORY_THROTTLE_HIGH_WATERMARK_PERCENT,
            min_available_mib: DEFAULT_MEMORY_THROTTLE_MIN_AVAILABLE_MIB,
            respect_os_pressure: true,
            base_retry_after_secs: DEFAULT_MEMORY_THROTTLE_BASE_RETRY_SECS,
            max_retry_after_secs: DEFAULT_MEMORY_THROTTLE_MAX_RETRY_SECS,
            sample_cache_ms: DEFAULT_MEMORY_THROTTLE_SAMPLE_CACHE_MS,
        }
    }
}

impl MemoryThrottleConfig {
    /// Validates memory throttling bounds when enabled.
    ///
    /// # Errors
    /// Returns [`BridgeError::InvalidInput`] if watermark or retry-after bounds are out of range.
    pub fn validate(&self) -> BridgeResult<()> {
        if !self.enabled {
            return Ok(());
        }
        if !(1..=99).contains(&self.high_watermark_percent) {
            return Err(BridgeError::InvalidInput(
                "memory_throttle.high_watermark_percent must be between 1 and 99".to_string(),
            ));
        }
        if self.base_retry_after_secs == 0 {
            return Err(BridgeError::InvalidInput(
                "memory_throttle.base_retry_after_secs must be >= 1".to_string(),
            ));
        }
        if self.max_retry_after_secs < self.base_retry_after_secs {
            return Err(BridgeError::InvalidInput(
                "memory_throttle.max_retry_after_secs must be >= base_retry_after_secs".to_string(),
            ));
        }
        Ok(())
    }
}

/// Configuration for voice calls. Calls are off unless enabled and every secret is set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct VoiceConfig {
    /// Whether voice calls are turned on.
    pub enabled: bool,
    /// `LiveKit` server URL that clients and the voice worker connect to (`ws://` or `wss://`).
    pub livekit_url: Option<String>,
    /// `LiveKit` server URL for the hub's own API calls; derived from `livekit_url` when unset.
    pub livekit_api_url: Option<String>,
    /// Environment variable holding the `LiveKit` API key.
    pub api_key_env: String,
    /// Environment variable holding the `LiveKit` API secret.
    pub api_secret_env: String,
    /// Environment variable holding the secret the voice worker signs in with.
    pub worker_token_env: String,
}

impl Default for VoiceConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            livekit_url: None,
            livekit_api_url: None,
            api_key_env: "BRIDGE_LIVEKIT_API_KEY".to_string(),
            api_secret_env: "BRIDGE_LIVEKIT_API_SECRET".to_string(),
            worker_token_env: "BRIDGE_VOICE_WORKER_TOKEN".to_string(),
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_throttle_config_defaults_and_toml_parsing() {
        let cfg = BridgeConfig::from_toml_str("").unwrap();
        assert!(cfg.memory_throttle.enabled);
        assert_eq!(
            cfg.memory_throttle.high_watermark_percent,
            DEFAULT_MEMORY_THROTTLE_HIGH_WATERMARK_PERCENT
        );
        assert_eq!(
            cfg.memory_throttle.min_available_mib,
            DEFAULT_MEMORY_THROTTLE_MIN_AVAILABLE_MIB
        );
        assert!(cfg.validate().is_ok());

        let custom = BridgeConfig::from_toml_str(
            r"
            [memory_throttle]
            enabled = true
            high_watermark_percent = 80
            min_available_mib = 2048
            respect_os_pressure = false
            base_retry_after_secs = 3
            max_retry_after_secs = 30
            sample_cache_ms = 1000
            ",
        )
        .unwrap();
        assert_eq!(custom.memory_throttle.high_watermark_percent, 80);
        assert_eq!(custom.memory_throttle.min_available_mib, 2048);
        assert!(!custom.memory_throttle.respect_os_pressure);
        assert!(custom.validate().is_ok());
    }

    #[test]
    fn memory_throttle_config_validation_rejects_bad_bounds() {
        let mut cfg = BridgeConfig::default();
        cfg.memory_throttle.high_watermark_percent = 0;
        assert!(cfg.validate().is_err());

        cfg.memory_throttle.high_watermark_percent = 100;
        assert!(cfg.validate().is_err());

        cfg.memory_throttle.high_watermark_percent = 85;
        cfg.memory_throttle.base_retry_after_secs = 0;
        assert!(cfg.validate().is_err());

        cfg.memory_throttle.base_retry_after_secs = 20;
        cfg.memory_throttle.max_retry_after_secs = 10;
        assert!(cfg.validate().is_err());

        // Disabled config bypasses active-bound errors.
        cfg.memory_throttle.enabled = false;
        assert!(cfg.validate().is_ok());
    }
}
