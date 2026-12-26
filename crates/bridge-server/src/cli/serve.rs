//! `bridge serve` runtime orchestration, Discord bridge spawning, and graceful shutdown.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result};
use bridge_connectors::DiscordBridge;
use bridge_core::{BridgeConfig, BridgeStore};
use bridge_store::SqliteStore;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tracing::{info, warn};

use crate::auth::{AuthConfig, validate_startup_security};
use crate::cli::{
    CLI_DEFAULT_DISCORD_TOKEN_ENV, CLI_DEFAULT_HOST, CLI_DEFAULT_PORT,
    CLI_FALLBACK_DISCORD_TOKEN_ENV, ENV_BRIDGE_DB, ServeArgs, default_data_db_path, non_empty_env,
    resolve_discord_bot_token, resolve_project_slug,
};
use crate::hooks::{
    BridgeRuntimeStatus, DiscordBridgeStatus, GitHubBridgeHooks, GitHubBridgeStatus,
    check_gh_available,
};
use crate::http::build_router;
use crate::state::AppState;

/// Resolves effective [`BridgeConfig`] by loading `--config` (if given), merging CLI overrides,
/// and enforcing fail-closed startup security invariants.
///
/// # Errors
/// Returns an error if the config file cannot be read/parsed or if any security or bridge
/// invariant is violated.
pub fn resolve_serve_config(args: &ServeArgs) -> Result<BridgeConfig> {
    let mut cfg = if let Some(ref path) = args.config {
        BridgeConfig::load_file(path)
            .with_context(|| format!("failed to load config '{}'", path.display()))?
    } else {
        let mut defaults = BridgeConfig {
            host: CLI_DEFAULT_HOST.to_string(),
            port: CLI_DEFAULT_PORT,
            db_path: default_data_db_path(),
            ..BridgeConfig::default()
        };
        defaults.discord.bot_token_env = CLI_DEFAULT_DISCORD_TOKEN_ENV.to_string();
        defaults
    };

    if let Some(ref host) = args.host {
        cfg.host.clone_from(host);
    }
    if let Some(port) = args.port {
        cfg.port = port;
    }
    if let Some(ref db) = args.db {
        cfg.db_path.clone_from(db);
    } else if let Some(env_db) = non_empty_env(ENV_BRIDGE_DB) {
        cfg.db_path = PathBuf::from(env_db);
    }
    if args.allow_remote {
        cfg.allow_remote = true;
    }
    if args.dev_no_auth {
        cfg.dev_no_auth = true;
    }
    if let Some(ref channel) = args.discord_channel {
        cfg.discord.channel_id = Some(channel.clone());
        cfg.discord.enabled = true;
    }
    if let Some(ref env_name) = args.discord_token_env {
        cfg.discord.bot_token_env.clone_from(env_name);
    }
    if let Some(ref repo) = args.github_repo {
        cfg.github.default_repo = Some(repo.clone());
        cfg.github.enabled = true;
    }

    validate_startup_security(&cfg.host, cfg.allow_remote, cfg.dev_no_auth)?;
    cfg.validate()?;
    Ok(cfg)
}

pub(super) async fn run_serve(args: ServeArgs) -> Result<()> {
    let cfg = resolve_serve_config(&args)?;
    let store = Arc::new(
        SqliteStore::open(&cfg.db_path)
            .with_context(|| format!("failed to open SQLite DB '{}'", cfg.db_path.display()))?,
    );
    let store_dyn: Arc<dyn BridgeStore> = store;

    if cfg.dev_no_auth {
        warn!(
            host = %cfg.host,
            port = cfg.port,
            "running in --dev-no-auth loopback mode; requests authenticate as zane (admin)"
        );
    } else {
        let active_tokens = store_dyn
            .list_tokens()
            .await?
            .into_iter()
            .filter(|t| t.revoked_at.is_none())
            .count();
        if active_tokens == 0 {
            warn!(
                db = %cfg.db_path.display(),
                "zero active bearer tokens exist in DB; all /api/* and /mcp requests will return 401 until you run: \
                 bridge token create --agent zane --role admin --name local-admin --db {}",
                cfg.db_path.display()
            );
        }
    }

    let gh_available = check_gh_available().await.is_some();
    let github_status = GitHubBridgeStatus {
        enabled: cfg.github.enabled || cfg.github.default_repo.is_some() || gh_available,
        connected: gh_available,
        repo: cfg.github.default_repo.clone(),
        last_sync_at: None,
        error: None,
    };

    let resolved_default_project = resolve_project_slug(args.default_project.as_deref());
    let (discord_status, discord_bridge) = setup_discord_bridge(
        &cfg,
        resolved_default_project.as_deref(),
        Arc::clone(&store_dyn),
    );

    let bridges = BridgeRuntimeStatus::new(github_status, discord_status);
    let hooks = Arc::new(GitHubBridgeHooks::with_system_gh(
        Arc::clone(&store_dyn),
        cfg.github.default_repo.clone(),
        bridges.clone(),
    ));

    let bind_addr = cfg.bind_addr();
    let hub_public_url = format!("http://{bind_addr}");
    let auth = if cfg.dev_no_auth {
        AuthConfig::dev_no_auth()
    } else {
        AuthConfig::fail_closed()
    };
    let state = AppState::new(store_dyn, hooks, auth, bridges, hub_public_url);
    let router = build_router(state);

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let mut bridge_handles = Vec::new();
    if let Some(bridge) = discord_bridge {
        let outbound_bridge = Arc::clone(&bridge);
        let outbound_rx = shutdown_rx.clone();
        bridge_handles.push(tokio::spawn(async move {
            if let Err(err) = outbound_bridge.run_outbound_until(outbound_rx).await {
                warn!(error = %err, "discord outbound bridge exited with error");
            }
        }));

        let inbound_rx = shutdown_rx.clone();
        bridge_handles.push(tokio::spawn(async move {
            if let Err(err) = bridge.run_inbound_until(inbound_rx).await {
                warn!(error = %err, "discord inbound bridge exited with error");
            }
        }));
    }

    let listener = TcpListener::bind(&bind_addr)
        .await
        .with_context(|| format!("failed to bind {bind_addr}"))?;
    let local_addr = listener.local_addr()?;
    info!(
        addr = %local_addr,
        db = %cfg.db_path.display(),
        auth_required = !cfg.dev_no_auth,
        "Bridge hub listening"
    );

    axum::serve(listener, router)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .context("HTTP server failed")?;

    let _ = shutdown_tx.send(true);
    for handle in bridge_handles {
        let _ = handle.await;
    }
    info!("Bridge hub shut down cleanly");
    Ok(())
}

fn setup_discord_bridge(
    cfg: &BridgeConfig,
    default_project: Option<&str>,
    store: Arc<dyn BridgeStore>,
) -> (DiscordBridgeStatus, Option<Arc<DiscordBridge>>) {
    let channel_id = cfg
        .discord
        .channel_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    let env_name = cfg.discord.bot_token_env.trim();
    let bot_token = resolve_discord_bot_token(env_name);

    let Some((resolved_env, token)) = bot_token else {
        if let Some(ch) = channel_id {
            let msg = if env_name == CLI_DEFAULT_DISCORD_TOKEN_ENV {
                format!(
                    "neither '{CLI_DEFAULT_DISCORD_TOKEN_ENV}' nor fallback '{CLI_FALLBACK_DISCORD_TOKEN_ENV}' is set"
                )
            } else {
                format!("environment variable '{env_name}' is not set")
            };
            warn!(channel_id = %ch, env = %env_name, "Discord connector configured but token env var is missing");
            return (
                DiscordBridgeStatus {
                    enabled: true,
                    connected: false,
                    channel_id: Some(ch),
                    last_sync_at: None,
                    error: Some(msg),
                },
                None,
            );
        }
        return (DiscordBridgeStatus::default(), None);
    };

    let mut bridge = DiscordBridge::new(
        store,
        channel_id.clone().unwrap_or_default(),
        token,
        None,
        cfg.discord.poll_interval_secs.max(1),
    );
    if let Some(project) = default_project.map(str::trim).filter(|s| !s.is_empty()) {
        bridge = bridge.with_default_project(project);
    }

    info!(
        default_channel_id = channel_id.as_deref().unwrap_or("<per-project-only>"),
        token_env = %resolved_env,
        "Discord bidirectional connector enabled"
    );
    (
        DiscordBridgeStatus {
            enabled: true,
            connected: true,
            channel_id,
            last_sync_at: None,
            error: None,
        },
        Some(Arc::new(bridge)),
    )
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sigterm) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            let _ = sigterm.recv().await;
        } else {
            std::future::pending::<()>().await;
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => {},
        () = terminate => {},
    }
}

#[cfg(test)]
mod tests {
    use super::resolve_serve_config;
    use crate::cli::{
        CLI_DEFAULT_DISCORD_TOKEN_ENV, CLI_FALLBACK_DISCORD_TOKEN_ENV, ServeArgs,
        resolve_discord_bot_token_with,
    };

    #[test]
    fn serve_defaults_use_loopback_7777_and_fail_closed() {
        let cfg = resolve_serve_config(&ServeArgs::default()).unwrap();
        assert_eq!(cfg.host, "127.0.0.1");
        assert_eq!(cfg.port, 7777);
        assert_eq!(cfg.discord.bot_token_env, CLI_DEFAULT_DISCORD_TOKEN_ENV);
        assert!(!cfg.allow_remote);
        assert!(!cfg.dev_no_auth);
    }

    #[test]
    fn discord_bot_token_prefers_bridge_env_and_falls_back_to_discord_bot_token() {
        let both =
            resolve_discord_bot_token_with(CLI_DEFAULT_DISCORD_TOKEN_ENV, |name| match name {
                "BRIDGE_DISCORD_BOT_TOKEN" => Some("primary-val".to_string()),
                "DISCORD_BOT_TOKEN" => Some("fallback-val".to_string()),
                _ => None,
            });
        assert_eq!(
            both,
            Some((
                CLI_DEFAULT_DISCORD_TOKEN_ENV.to_string(),
                "primary-val".to_string()
            ))
        );

        let fallback =
            resolve_discord_bot_token_with(CLI_DEFAULT_DISCORD_TOKEN_ENV, |name| match name {
                "DISCORD_BOT_TOKEN" => Some("fallback-val".to_string()),
                _ => None,
            });
        assert_eq!(
            fallback,
            Some((
                CLI_FALLBACK_DISCORD_TOKEN_ENV.to_string(),
                "fallback-val".to_string()
            ))
        );

        // Explicit custom env does NOT silently fall back to DISCORD_BOT_TOKEN.
        let custom_missing =
            resolve_discord_bot_token_with("CUSTOM_DISCORD_ENV", |name| match name {
                "DISCORD_BOT_TOKEN" => Some("fallback-val".to_string()),
                _ => None,
            });
        assert_eq!(custom_missing, None);
    }

    #[test]
    fn serve_config_rejects_dev_no_auth_on_remote_host_or_allow_remote() {
        let remote_with_dev = ServeArgs {
            allow_remote: true,
            dev_no_auth: true,
            ..ServeArgs::default()
        };
        assert!(resolve_serve_config(&remote_with_dev).is_err());

        let non_loopback_with_dev = ServeArgs {
            host: Some("0.0.0.0".to_string()),
            dev_no_auth: true,
            ..ServeArgs::default()
        };
        assert!(resolve_serve_config(&non_loopback_with_dev).is_err());

        let non_loopback_without_flag = ServeArgs {
            host: Some("0.0.0.0".to_string()),
            ..ServeArgs::default()
        };
        assert!(resolve_serve_config(&non_loopback_without_flag).is_err());
    }
}
