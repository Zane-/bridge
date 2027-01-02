//! `bridge serve` runtime orchestration, Discord bridge spawning, and graceful shutdown.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use bridge_connectors::{DiscordBridge, GitHubBridge};
use bridge_core::{
    AgentDispatchSettings, BridgeConfig, BridgeStore, CachePersistenceStore, Clock,
    SessionLifecycleEvent, SessionLifecycleKind, SystemClock,
};
use bridge_dispatch::{DispatchConfig, DispatcherRunner, RunOptions};
use bridge_mcp::MemoryThrottler;
use bridge_store::SqliteStore;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::time::MissedTickBehavior;
use tracing::{debug, info, warn};

use crate::auth::{AuthConfig, validate_startup_security};
use crate::build_lease::BuildLeaseService;
#[cfg(unix)]
use crate::build_lease_sock::{
    LeaseSocketContext, default_lease_socket_path, spawn_lease_socket_server,
};
use crate::cache::{CacheLifecycleRegistry, run_cache_sweeper};
use crate::cli::{
    CLI_DEFAULT_DISCORD_TOKEN_ENV, CLI_DEFAULT_HOST, CLI_DEFAULT_PORT,
    CLI_FALLBACK_DISCORD_TOKEN_ENV, ENV_BRIDGE_DB, ENV_BRIDGE_MAX_ATTACHMENT_STORAGE_BYTES,
    ENV_BRIDGE_MEMORY_THROTTLE_ENABLED, ENV_BRIDGE_MEMORY_THROTTLE_HIGH_WATERMARK_PERCENT,
    ENV_BRIDGE_MEMORY_THROTTLE_MIN_AVAILABLE_MIB, ServeArgs, default_data_db_path,
    default_dispatch_config_path, non_empty_env, resolve_discord_bot_token, resolve_project_slug,
};
use crate::context::{ContextHookRegistry, register_builtin_context_hooks};
use crate::hooks::{
    BridgeRuntimeStatus, DiscordBridgeStatus, GitHubBridgeHooks, GitHubBridgeStatus,
    check_gh_available,
};
use crate::http::build_router;
use crate::memory::{
    ENV_MEMORY_EMBEDDING_API_KEY_ENV, ENV_MEMORY_EMBEDDING_BATCH_SIZE,
    ENV_MEMORY_EMBEDDING_DIMENSIONS, ENV_MEMORY_EMBEDDING_MODEL, ENV_MEMORY_EMBEDDING_PROVIDER,
    ENV_MEMORY_EMBEDDING_TIMEOUT_MS, ENV_MEMORY_EMBEDDING_URL, EmbeddingConfig, MemoryEngine,
    run_memory_embedder,
};
use crate::push::{PushService, run_push_worker};
use crate::self_update::{SystemRunner, UpdateConfig, Updater};
use crate::skill_engine::{PinnedGitSkillRegistryLoader, SkillEngine};
use crate::state::{AppState, DispatchBaseline, PrViewReconciler};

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
    if let Some(raw) = non_empty_env(ENV_BRIDGE_MEMORY_THROTTLE_ENABLED) {
        match raw.to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => cfg.memory_throttle.enabled = true,
            "0" | "false" | "no" | "off" => cfg.memory_throttle.enabled = false,
            _ => {}
        }
    }
    if let Some(raw) = non_empty_env(ENV_BRIDGE_MEMORY_THROTTLE_HIGH_WATERMARK_PERCENT)
        && let Ok(pct) = raw.parse::<u8>()
    {
        cfg.memory_throttle.high_watermark_percent = pct;
    }
    if let Some(raw) = non_empty_env(ENV_BRIDGE_MEMORY_THROTTLE_MIN_AVAILABLE_MIB)
        && let Ok(mib) = raw.parse::<u64>()
    {
        cfg.memory_throttle.min_available_mib = mib;
    }

    validate_startup_security(&cfg.host, cfg.allow_remote, cfg.dev_no_auth)?;
    cfg.validate()?;
    Ok(cfg)
}

#[derive(Debug, Default, serde::Deserialize)]
struct HubMemoryFileConfig {
    #[serde(default)]
    memory: Option<HubMemorySection>,
}

#[derive(Debug, Default, serde::Deserialize)]
struct HubMemorySection {
    #[serde(default)]
    embeddings: Option<EmbeddingConfig>,
}

/// Resolves the Hub's default [`EmbeddingConfig`] from optional `[memory.embeddings]` in
/// `config_path`, overlaid with `BRIDGE_MEMORY_EMBEDDING_*` environment variables.
pub(crate) fn resolve_embedding_config(config_path: Option<&Path>) -> EmbeddingConfig {
    resolve_embedding_config_with(config_path, non_empty_env)
}

fn resolve_embedding_config_with<F>(config_path: Option<&Path>, mut lookup: F) -> EmbeddingConfig
where
    F: FnMut(&str) -> Option<String>,
{
    let mut cfg = config_path
        .and_then(|path| {
            let raw = match std::fs::read_to_string(path) {
                Ok(raw) => raw,
                Err(err) => {
                    warn!(
                        path = %path.display(),
                        error = %err,
                        "failed to read config for [memory.embeddings]; using defaults"
                    );
                    return None;
                }
            };
            match toml::from_str::<HubMemoryFileConfig>(&raw) {
                Ok(parsed) => parsed.memory.and_then(|section| section.embeddings),
                Err(err) => {
                    warn!(
                        path = %path.display(),
                        error = %err,
                        "failed to parse [memory.embeddings] section; using defaults"
                    );
                    None
                }
            }
        })
        .unwrap_or_default();

    if let Some(provider) = lookup(ENV_MEMORY_EMBEDDING_PROVIDER) {
        cfg.provider = provider.to_ascii_lowercase();
    }
    if let Some(base_url) = lookup(ENV_MEMORY_EMBEDDING_URL) {
        cfg.base_url = base_url;
    }
    if let Some(model) = lookup(ENV_MEMORY_EMBEDDING_MODEL) {
        cfg.model = model;
    }
    if let Some(key_env) = lookup(ENV_MEMORY_EMBEDDING_API_KEY_ENV) {
        cfg.api_key_env = Some(key_env);
    }
    if let Some(dims) =
        lookup(ENV_MEMORY_EMBEDDING_DIMENSIONS).and_then(|v| v.parse::<usize>().ok())
    {
        cfg.dimensions = dims;
    }
    if let Some(ms) = lookup(ENV_MEMORY_EMBEDDING_TIMEOUT_MS).and_then(|v| v.parse::<u64>().ok()) {
        cfg.timeout_ms = ms;
    }
    if let Some(bs) = lookup(ENV_MEMORY_EMBEDDING_BATCH_SIZE).and_then(|v| v.parse::<usize>().ok())
    {
        cfg.batch_size = bs;
    }
    cfg
}

pub(super) async fn run_serve(args: ServeArgs) -> Result<()> {
    let cfg = resolve_serve_config(&args)?;
    let store = Arc::new(
        SqliteStore::open(&cfg.db_path)
            .with_context(|| format!("failed to open SQLite DB '{}'", cfg.db_path.display()))?,
    );
    if let Some(gib) = args.max_attachment_storage_gib {
        store.set_max_attachment_storage_bytes(gib.saturating_mul(1024 * 1024 * 1024));
    } else if let Some(raw_bytes) = non_empty_env(ENV_BRIDGE_MAX_ATTACHMENT_STORAGE_BYTES)
        && let Ok(parsed) = raw_bytes.trim().parse::<u64>()
    {
        store.set_max_attachment_storage_bytes(parsed);
    }
    // Before anything posts: projects naming no repo share the default one.
    store
        .set_default_repo(cfg.github.default_repo.clone())
        .await?;
    let cache_persistence: Arc<dyn CachePersistenceStore> =
        Arc::clone(&store) as Arc<dyn CachePersistenceStore>;
    let system_clock: Arc<dyn Clock> = Arc::new(SystemClock);
    let store_dyn: Arc<dyn BridgeStore> = store;

    if cfg.dev_no_auth {
        warn!(
            host = %cfg.host,
            port = cfg.port,
            agent_id = %bridge_core::DEV_NO_AUTH_AGENT_ID,
            "running in --dev-no-auth loopback mode; requests authenticate as dev-admin (admin)"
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
                 bridge token create --agent admin --role admin --name local-admin --db {}",
                cfg.db_path.display()
            );
        }
    }

    // Verification jobs live in this process; any run left queued/running was orphaned.
    match store_dyn
        .fail_stale_verification_runs("[bridge] hub restarted before this run finished")
        .await
    {
        Ok(0) => {}
        Ok(n) => warn!(runs = n, "marked orphaned verification runs as errored"),
        Err(err) => warn!(error = %err, "failed to clean up orphaned verification runs"),
    }

    let gh_available = check_gh_available().await.is_some();
    let github_status = GitHubBridgeStatus {
        enabled: cfg.github.enabled || cfg.github.default_repo.is_some() || gh_available,
        connected: gh_available,
        repo: cfg.github.default_repo.clone(),
        last_sync_at: None,
        error: None,
        main_checks: None,
    };

    let resolved_default_project = resolve_project_slug(args.default_project.as_deref());
    let (discord_status, discord_bridge) = setup_discord_bridge(
        &cfg,
        resolved_default_project.as_deref(),
        Arc::clone(&store_dyn),
    );

    let bridges = BridgeRuntimeStatus::new(github_status, discord_status);
    let dispatch_baseline = DispatchBaseline::default();
    let build_leases = Arc::new(BuildLeaseService::new());
    let data_dir = cfg
        .db_path
        .parent()
        .map_or_else(|| PathBuf::from("."), PathBuf::from);
    let embedding_cfg = resolve_embedding_config(args.config.as_deref());
    let baseline_for_memory = dispatch_baseline.clone();
    let memory_engine = Arc::new(
        MemoryEngine::new(Arc::clone(&store_dyn), embedding_cfg, data_dir.clone())
            .with_cache_persistence(Arc::clone(&system_clock), Arc::clone(&cache_persistence))
            .with_repo_root_resolver(move |slug| baseline_for_memory.repo_path_for(slug)),
    );
    let registry_loader = Arc::new(PinnedGitSkillRegistryLoader::new(
        data_dir.clone(),
        Arc::clone(&system_clock),
        Arc::clone(&cache_persistence),
    ));
    let skill_engine = {
        let resolver_engine = Arc::clone(&memory_engine);
        Arc::new(
            SkillEngine::new(Arc::clone(&store_dyn), memory_engine.embedding_registry())
                .with_cache_persistence(Arc::clone(&system_clock), Arc::clone(&cache_persistence))
                .with_pinned_registry_loader(Arc::clone(&registry_loader))
                .with_repo_root_resolver(move |slug| resolver_engine.repo_root_for(slug)),
        )
    };
    let cache_registry = Arc::new(CacheLifecycleRegistry::new());
    let _ = cache_registry.register(memory_engine.query_embedding_cache());
    let _ = cache_registry.register(skill_engine.query_embedding_cache());
    let _ = cache_registry.register(registry_loader.cache());
    let _ = cache_registry.warm_all().await;
    let context_hooks = Arc::new(ContextHookRegistry::new(
        Arc::clone(&store_dyn),
        Arc::clone(&system_clock),
    ));
    register_builtin_context_hooks(
        &context_hooks,
        Arc::clone(&memory_engine),
        Arc::clone(&skill_engine),
    );
    let github_bridge = Arc::new(GitHubBridge::with_system_gh(Arc::clone(&store_dyn)));
    let hooks = Arc::new(
        GitHubBridgeHooks::new(
            Arc::clone(&store_dyn),
            Arc::clone(&github_bridge),
            cfg.github.default_repo.clone(),
            bridges.clone(),
        )
        .with_dispatch_baseline(dispatch_baseline.clone())
        .with_build_leases(Arc::clone(&build_leases))
        .with_memory_engine(Arc::clone(&memory_engine))
        .with_skill_engine(Arc::clone(&skill_engine)),
    );

    let bind_addr = cfg.bind_addr();
    let hub_public_url = format!("http://{bind_addr}");
    let auth = if cfg.dev_no_auth {
        AuthConfig::dev_no_auth()
    } else {
        AuthConfig::fail_closed()
    };
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let push_service = Arc::new(PushService::from_env(&data_dir));
    let memory_throttler = Arc::new(MemoryThrottler::new(cfg.memory_throttle.clone()));
    if cfg.memory_throttle.enabled {
        info!(
            high_watermark_percent = cfg.memory_throttle.high_watermark_percent,
            min_available_mib = cfg.memory_throttle.min_available_mib,
            respect_os_pressure = cfg.memory_throttle.respect_os_pressure,
            base_retry_after_secs = cfg.memory_throttle.base_retry_after_secs,
            max_retry_after_secs = cfg.memory_throttle.max_retry_after_secs,
            "MCP host memory throttling enabled"
        );
    } else {
        info!("MCP host memory throttling disabled");
    }
    let state = AppState::new(
        Arc::clone(&store_dyn),
        hooks,
        auth,
        bridges.clone(),
        hub_public_url,
    )
    .with_push(Arc::clone(&push_service))
    .with_voice(crate::voice::load(&cfg.voice))
    .with_voice_config(cfg.voice.clone())
    .with_shutdown(shutdown_rx.clone())
    .with_dispatch_baseline(dispatch_baseline.clone())
    .with_daily_report_hour(args.daily_report_hour)
    .with_daily_report_enabled(!args.no_daily_report)
    .with_build_leases(Arc::clone(&build_leases))
    .with_memory_throttler(memory_throttler)
    .with_memory_engine(Arc::clone(&memory_engine))
    .with_skill_engine(Arc::clone(&skill_engine))
    .with_cache_registry(Arc::clone(&cache_registry))
    .with_context_hooks(Arc::clone(&context_hooks))
    .with_updater(Arc::new(
        Updater::new(UpdateConfig::detect(&data_dir), Arc::new(SystemRunner))
            .with_shutdown(shutdown_rx.clone()),
    ))
    .with_pr_view_reconciler(Arc::new(if gh_available && args.github_sync_secs > 0 {
        PrViewReconciler::enabled()
    } else {
        PrViewReconciler::disabled()
    }));
    let state_for_autopilots = state.clone();
    let state_for_flows = state.clone();
    let state_for_goal_checkins = state.clone();
    let state_for_goal_meetings = state.clone();
    let state_for_work_queue = state.clone();
    let state_for_task_sync = state.clone();
    let voice_on = state.voice.is_some();
    let router = build_router(state);

    let listener = TcpListener::bind(&bind_addr)
        .await
        .with_context(|| format!("failed to bind {bind_addr}"))?;
    let local_addr = listener.local_addr()?;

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

    if args.github_sync_secs > 0 {
        if gh_available {
            let interval = Duration::from_secs(args.github_sync_secs);
            info!(
                interval_secs = args.github_sync_secs,
                "Periodic background GitHub PR sync enabled"
            );
            let sync_store = Arc::clone(&store_dyn);
            let sync_bridge = Arc::clone(&github_bridge);
            let sync_status = bridges.clone();
            let sync_rx = shutdown_rx.clone();
            bridge_handles.push(tokio::spawn(async move {
                run_github_sync_loop(sync_store, sync_bridge, sync_status, interval, sync_rx).await;
            }));
        } else {
            info!(
                interval_secs = args.github_sync_secs,
                "Periodic background GitHub PR sync skipped (gh CLI not found on PATH)"
            );
        }
    } else {
        info!("Periodic background GitHub PR sync disabled (--github-sync-secs 0)");
    }

    if let Some(dispatch_handle) = maybe_spawn_embedded_dispatcher(
        &args,
        local_addr,
        Arc::clone(&store_dyn),
        &dispatch_baseline,
        shutdown_rx.clone(),
    ) {
        bridge_handles.push(dispatch_handle);
    }

    {
        let push_store = Arc::clone(&store_dyn);
        let push_svc = Arc::clone(&push_service);
        let push_rx = shutdown_rx.clone();
        bridge_handles.push(tokio::spawn(async move {
            run_push_worker(push_store, push_svc, push_rx).await;
        }));
    }

    {
        let ap_rx = shutdown_rx.clone();
        bridge_handles.push(tokio::spawn(async move {
            crate::autopilots::run_autopilot_worker(state_for_autopilots, ap_rx).await;
        }));
    }

    {
        let flows_rx = shutdown_rx.clone();
        bridge_handles.push(tokio::spawn(async move {
            crate::flows::run_flow_trigger_worker(state_for_flows, flows_rx).await;
        }));
    }

    if !args.no_daily_report {
        let report_store = Arc::clone(&store_dyn);
        let report_rx = shutdown_rx.clone();
        let hour = args.daily_report_hour;
        bridge_handles.push(tokio::spawn(async move {
            crate::daily_report::run_daily_report_worker(report_store, hour, report_rx).await;
        }));
    }

    {
        let health_store = Arc::clone(&store_dyn);
        let health_rx = shutdown_rx.clone();
        bridge_handles.push(tokio::spawn(async move {
            crate::health_watchdog::run_health_watchdog(health_store, health_rx).await;
        }));
    }

    {
        let stall_store = Arc::clone(&store_dyn);
        let stall_rx = shutdown_rx.clone();
        bridge_handles.push(tokio::spawn(async move {
            crate::stall_watchdog::run_stall_watchdog(stall_store, stall_rx).await;
        }));
    }

    {
        let queue_rx = shutdown_rx.clone();
        bridge_handles.push(tokio::spawn(async move {
            crate::work_queue::run_work_queue(state_for_work_queue, queue_rx).await;
        }));
    }

    {
        let sync_rx = shutdown_rx.clone();
        bridge_handles.push(tokio::spawn(async move {
            crate::task_sync::run_task_sync_worker(state_for_task_sync, sync_rx).await;
        }));
    }

    if voice_on {
        bridge_handles.push(tokio::spawn(crate::voice::floor_tick::run(
            Arc::clone(&store_dyn),
            shutdown_rx.clone(),
        )));
    }

    {
        let gc_rx = shutdown_rx.clone();
        bridge_handles.push(tokio::spawn(async move {
            crate::goal_checkins::run_goal_checkin_worker(state_for_goal_checkins, gc_rx).await;
        }));
    }

    {
        let gm_rx = shutdown_rx.clone();
        bridge_handles.push(tokio::spawn(async move {
            crate::goal_meetings::run_goal_meetings_worker(state_for_goal_meetings, gm_rx).await;
        }));
    }

    {
        let embedder_engine = Arc::clone(&memory_engine);
        let embedder_rx = shutdown_rx.clone();
        bridge_handles.push(tokio::spawn(async move {
            run_memory_embedder(embedder_engine, embedder_rx).await;
        }));
    }

    {
        let sweep_registry = Arc::clone(&cache_registry);
        let sweep_rx = shutdown_rx.clone();
        bridge_handles.push(tokio::spawn(async move {
            run_cache_sweeper(sweep_registry, sweep_rx, CACHE_SWEEP_INTERVAL).await;
        }));
    }

    bridge_handles.push(build_leases.spawn_reaper(shutdown_rx.clone()));

    #[cfg(unix)]
    {
        let sock_path = default_lease_socket_path(&cfg.db_path);
        let sock_ctx = LeaseSocketContext {
            build_leases: Arc::clone(&build_leases),
            store: Arc::clone(&store_dyn),
            dispatch_baseline: dispatch_baseline.clone(),
        };
        match spawn_lease_socket_server(sock_path.clone(), sock_ctx, shutdown_rx.clone()) {
            Ok(handle) => bridge_handles.push(handle),
            Err(err) => warn!(
                path = %sock_path.display(),
                error = %err,
                "failed to bind build-lease Unix socket; falling back to HTTP only"
            ),
        }
    }

    info!(
        addr = %local_addr,
        db = %cfg.db_path.display(),
        auth_required = !cfg.dev_no_auth,
        "Bridge hub listening"
    );

    let serve_result = serve_with_ordered_shutdown(
        listener,
        router,
        shutdown_tx,
        bridge_handles,
        BACKGROUND_DRAIN_GRACE,
        shutdown_signal(),
    )
    .await;
    let shutdown_event = SessionLifecycleEvent {
        kind: SessionLifecycleKind::Shutdown,
        project_slug: String::new(),
        session_id: None,
        agent_id: None,
        run_id: None,
        reason: Some("hub graceful shutdown".to_string()),
        trusted_origin: true,
    };
    if let Err(err) = context_hooks.dispatch_session_event(&shutdown_event).await {
        warn!(
            error = %err,
            "failed to dispatch shutdown session lifecycle event to context hooks"
        );
    }
    let _ = cache_registry.flush_all().await;
    serve_result?;
    info!("Bridge hub shut down cleanly");
    Ok(())
}

/// Periodic interval for sweeping expired RAM entries from registered persistent TTL caches.
const CACHE_SWEEP_INTERVAL: Duration = Duration::from_secs(60);

/// How long the HTTP server stays listening after a stop signal so the embedded dispatcher can
/// finish draining turns, report preserved CLI session IDs, and rewind its dispatch cursor before
/// the listener closes. Fits inside launchd's default 20-second `ExitTimeOut`.
const BACKGROUND_DRAIN_GRACE: Duration = Duration::from_secs(18);

async fn serve_with_ordered_shutdown<F>(
    listener: TcpListener,
    router: axum::Router,
    shutdown_tx: watch::Sender<bool>,
    bridge_handles: Vec<tokio::task::JoinHandle<()>>,
    drain_grace: Duration,
    stop_signal: F,
) -> Result<()>
where
    F: Future<Output = ()> + Send + 'static,
{
    // Cancel open SSE streams and signal background workers (including the embedded dispatcher)
    // first while keeping the HTTP listener alive so the embedded dispatcher can report finished
    // or cut-off turns, preserved session IDs, and its rewound dispatch cursor over loopback.
    let (http_shutdown_tx, mut http_shutdown_rx) = watch::channel(false);
    let shutdown_tx_for_drain = shutdown_tx.clone();
    let drain_handle = tokio::spawn(async move {
        stop_signal.await;
        let _ = shutdown_tx_for_drain.send(true);
        if tokio::time::timeout(drain_grace, async {
            for handle in bridge_handles {
                let _ = handle.await;
            }
        })
        .await
        .is_err()
        {
            warn!("background workers did not finish draining before HTTP shutdown");
        }
        let _ = http_shutdown_tx.send(true);
    });

    let serve_result = axum::serve(listener, router)
        .with_graceful_shutdown(async move {
            let _ = http_shutdown_rx.wait_for(|stop| *stop).await;
        })
        .await
        .context("HTTP server failed");

    let _ = shutdown_tx.send(true);
    if serve_result.is_ok() {
        let _ = drain_handle.await;
    } else {
        drain_handle.abort();
    }
    serve_result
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

async fn run_github_sync_loop(
    store: Arc<dyn BridgeStore>,
    bridge: Arc<GitHubBridge>,
    status: BridgeRuntimeStatus,
    interval: Duration,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let mut ticker = tokio::time::interval(interval.max(Duration::from_secs(1)));
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);

    loop {
        if *shutdown_rx.borrow() {
            break;
        }
        tokio::select! {
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    break;
                }
            }
            _ = ticker.tick() => {
                if *shutdown_rx.borrow() {
                    break;
                }
                let _ = run_github_sync_once(store.as_ref(), bridge.as_ref(), &status, &shutdown_rx).await;
            }
        }
    }
}

async fn run_github_sync_once(
    store: &dyn BridgeStore,
    bridge: &GitHubBridge,
    status: &BridgeRuntimeStatus,
    shutdown_rx: &watch::Receiver<bool>,
) -> usize {
    let projects = match store.list_projects().await {
        Ok(list) => list,
        Err(err) => {
            warn!(error = %err, "periodic GitHub sync failed to list projects");
            return 0;
        }
    };

    let mut synced_projects = 0usize;
    for project in projects {
        if *shutdown_rx.borrow() {
            break;
        }
        let Some(repo) = project
            .repo
            .as_deref()
            .map(str::trim)
            .filter(|r| !r.is_empty())
        else {
            continue;
        };

        match bridge.sync_open_prs(&project.slug, repo, None).await {
            Ok(report) => {
                synced_projects += 1;
                status.record_github_sync_ok(repo);
                let _ = crate::hooks::sync_default_branch_checks(
                    store,
                    bridge,
                    status,
                    &project.slug,
                    repo,
                    &project.default_branch,
                )
                .await;
                let changes = report.created
                    + report.updated
                    + report.reviews_imported
                    + report.merged
                    + report.closed;
                if changes > 0 {
                    info!(
                        project = %project.slug,
                        repo,
                        fetched = report.fetched,
                        created = report.created,
                        updated = report.updated,
                        reviews_imported = report.reviews_imported,
                        merged = report.merged,
                        closed = report.closed,
                        "periodic GitHub sync updated Bridge items"
                    );
                } else {
                    debug!(
                        project = %project.slug,
                        repo,
                        fetched = report.fetched,
                        "periodic GitHub sync complete with no changes"
                    );
                }
                reconcile_project_merge_approvals(store, bridge, &project.slug, repo).await;
            }
            Err(err) => {
                status.record_github_sync_err_for_repo(repo, &err.to_string());
                warn!(
                    project = %project.slug,
                    repo,
                    error = %err,
                    "periodic GitHub sync failed for project"
                );
            }
        }
    }

    if let Ok(reconciled) = store.reconcile_stale_merge_approvals(None).await
        && !reconciled.is_empty()
    {
        info!(
            cancelled = reconciled.len(),
            "reconciled stale pending merge approval cards"
        );
    }

    synced_projects
}

/// Reconciles pending `merge_pr` approval cards and qualifying PR-close/merge decision cards for
/// `project_slug`: first against Bridge's synced work items, then live-checking up to 10 remaining
/// PR numbers against GitHub so cards for externally merged/closed PRs never linger in Needs You.
async fn reconcile_project_merge_approvals(
    store: &dyn BridgeStore,
    bridge: &GitHubBridge,
    project_slug: &str,
    repo: &str,
) {
    match store
        .reconcile_stale_merge_approvals(Some(project_slug))
        .await
    {
        Ok(cancelled) if !cancelled.is_empty() => {
            info!(
                project = project_slug,
                cancelled = cancelled.len(),
                "auto-closed stale pending PR lifecycle cards after GitHub sync"
            );
        }
        Ok(_) => {}
        Err(err) => {
            warn!(
                project = project_slug,
                error = %err,
                "failed to reconcile stale PR lifecycle cards from store"
            );
        }
    }

    let Ok(pending) = store
        .list_approvals(bridge_core::ApprovalFilter {
            project_slug: Some(project_slug.to_string()),
            state: Some(bridge_core::ApprovalState::Pending),
            limit: Some(200),
            ..Default::default()
        })
        .await
    else {
        return;
    };

    let mut probed_prs: std::collections::BTreeMap<u64, Option<&'static str>> =
        std::collections::BTreeMap::new();
    for card in pending {
        let Some(pr_number) = bridge_core::reconcilable_pr_number(&card) else {
            continue;
        };
        let terminal = if let Some(cached) = probed_prs.get(&pr_number) {
            *cached
        } else {
            if probed_prs.len() >= 10 {
                continue;
            }
            let state = match bridge.pr_state(repo, pr_number).await {
                Ok(pr) if pr.merged => Some("merged"),
                Ok(pr) if !pr.open => Some("closed"),
                _ => None,
            };
            probed_prs.insert(pr_number, state);
            state
        };
        if let Some(status_word) = terminal {
            let note = format!("Auto-closed: PR #{pr_number} is already {status_word} on GitHub.");
            if let Ok(Some(_)) = store.auto_cancel_approval(&card.id, &note).await {
                info!(
                    project = project_slug,
                    approval_id = %card.id,
                    kind = %card.kind,
                    pr = pr_number,
                    status = status_word,
                    "auto-closed stale PR lifecycle card via live GitHub state"
                );
            }
        }
    }
}

fn dispatch_hub_matches_port(hub_url: &str, bound_port: u16) -> bool {
    let trimmed = hub_url.trim().trim_end_matches('/');
    let Some(rest) = trimmed
        .strip_prefix("http://")
        .or_else(|| trimmed.strip_prefix("https://"))
    else {
        return false;
    };
    let authority = rest.split('/').next().unwrap_or("");
    let port = authority
        .rsplit_once(':')
        .and_then(|(_, p)| p.parse::<u16>().ok())
        .unwrap_or(if trimmed.starts_with("https://") {
            443
        } else {
            80
        });
    port == bound_port
}

/// Seeds missing per-agent settings and keeps read-only `permission_profile` aligned with `dispatch.toml`.
pub(crate) async fn seed_dispatch_agent_settings(
    store: &Arc<dyn BridgeStore>,
    seed_agents: &[bridge_dispatch::AgentDispatchConfig],
) {
    let Ok(existing) = store.list_agent_dispatch_settings().await else {
        return;
    };
    for agent in seed_agents {
        let existing_row = existing
            .iter()
            .find(|s| s.agent_id.eq_ignore_ascii_case(&agent.agent_id));
        if existing_row.is_none() {
            let _ = store
                .upsert_agent_dispatch_settings(
                    AgentDispatchSettings {
                        agent_id: agent.agent_id.clone(),
                        enabled: Some(agent.enabled),
                        permission_profile: Some(agent.permission_profile),
                        max_concurrent: Some(agent.max_concurrent),
                        daily_turn_cap: Some(agent.daily_turn_cap),
                        turn_timeout_secs: Some(agent.turn_timeout_secs),
                        max_agent_bounces: Some(agent.max_agent_bounces),
                        rotate_after_turns: Some(agent.rotate_after_turns),
                        allowed_projects: Some(agent.allowed_projects.clone()),
                        updated_at: None,
                        updated_by: None,
                    },
                    "dispatch.toml",
                )
                .await;
        } else if existing_row.and_then(|r| r.permission_profile) != Some(agent.permission_profile)
        {
            // Keep read-only local `permission_profile` display synchronized with `dispatch.toml`.
            let _ = store
                .upsert_agent_dispatch_settings(
                    AgentDispatchSettings {
                        agent_id: agent.agent_id.clone(),
                        permission_profile: Some(agent.permission_profile),
                        ..Default::default()
                    },
                    "dispatch.toml",
                )
                .await;
        }
    }
}

fn maybe_spawn_embedded_dispatcher(
    args: &ServeArgs,
    local_addr: SocketAddr,
    store: Arc<dyn BridgeStore>,
    baseline: &DispatchBaseline,
    mut shutdown_rx: watch::Receiver<bool>,
) -> Option<tokio::task::JoinHandle<()>> {
    let explicit = args.dispatch_config.is_some();
    let config_path = args
        .dispatch_config
        .clone()
        .unwrap_or_else(default_dispatch_config_path);
    baseline.set_config_path(config_path.clone());

    if args.no_dispatch {
        info!("Embedded auto-routing session dispatcher disabled (--no-dispatch)");
        return None;
    }

    if !config_path.exists() {
        if explicit {
            warn!(
                path = %config_path.display(),
                "explicit --dispatch-config does not exist; skipping embedded dispatcher"
            );
        } else {
            debug!(
                path = %config_path.display(),
                "no dispatch.toml found; embedded auto-routing dispatcher inactive"
            );
        }
        return None;
    }

    let dispatch_cfg = match DispatchConfig::load(&config_path) {
        Ok(cfg) => cfg,
        Err(err) => {
            warn!(
                path = %config_path.display(),
                error = %err,
                "failed to load dispatch.toml; skipping embedded dispatcher"
            );
            return None;
        }
    };
    baseline.apply_dispatch_config(&dispatch_cfg);
    if !dispatch_cfg.enabled {
        info!(
            path = %config_path.display(),
            "Embedded auto-routing session dispatcher skipped (enabled = false in dispatch.toml)"
        );
        return None;
    }
    if !explicit && !dispatch_hub_matches_port(&dispatch_cfg.hub_url, local_addr.port()) {
        debug!(
            hub_url = %dispatch_cfg.hub_url,
            bound_port = local_addr.port(),
            "skipping implicit dispatch.toml whose hub_url targets a different port"
        );
        return None;
    }

    let seed_agents = dispatch_cfg.agents.clone();
    let runner = match DispatcherRunner::from_config(dispatch_cfg, false, &BTreeMap::new()) {
        Ok(r) => r,
        Err(err) => {
            warn!(
                path = %config_path.display(),
                error = %err,
                "failed to initialize embedded auto-routing dispatcher"
            );
            return None;
        }
    };
    baseline.set_reloader(runner.reloader());

    info!(
        path = %config_path.display(),
        "Embedded auto-routing session dispatcher enabled"
    );
    Some(tokio::spawn(async move {
        // Seed initial per-agent settings from `dispatch.toml` into SQLite only when an agent
        // has no saved override yet, so the Bridge app immediately shows real active values.
        seed_dispatch_agent_settings(&store, &seed_agents).await;

        // Brief yield so `axum::serve` begins accepting connections on `local_addr` before
        // the dispatcher performs its initial startup recovery + cursor fetch.
        tokio::select! {
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    return;
                }
            }
            () = tokio::time::sleep(Duration::from_millis(150)) => {}
        }
        let stop = shutdown_rx.clone();
        run_until_stopped(
            || runner.run_until_shutdown(RunOptions::default(), stop.clone()),
            shutdown_rx,
            DISPATCHER_RESTART_DELAY,
        )
        .await;
    }))
}

/// The wait before the embedded dispatcher starts again after a failed start. It doubles up to
/// [`LONGEST_DISPATCHER_RESTART_DELAY`].
const DISPATCHER_RESTART_DELAY: Duration = Duration::from_secs(2);
const LONGEST_DISPATCHER_RESTART_DELAY: Duration = Duration::from_mins(1);

/// Runs the dispatcher, again after each error, until it ends cleanly or the hub shuts down. It
/// only fails while starting, for example when the hub is too busy to answer it.
async fn run_until_stopped<T, F: Future<Output = anyhow::Result<T>>>(
    run: impl Fn() -> F,
    mut shutdown_rx: watch::Receiver<bool>,
    mut delay: Duration,
) {
    while let Err(err) = run().await {
        warn!(
            error = %err,
            retry_secs = delay.as_secs(),
            "embedded auto-routing dispatcher failed to start; trying again"
        );
        tokio::select! {
            _ = shutdown_rx.wait_for(|stop| *stop) => return,
            () = tokio::time::sleep(delay) => {}
        }
        delay = (delay * 2).min(LONGEST_DISPATCHER_RESTART_DELAY);
    }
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
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use async_trait::async_trait;
    use bridge_connectors::{CommandOutput, CommandRunner, GitHubBridge};
    use bridge_core::{BridgeError, BridgeResult, BridgeStore, UpsertProject};
    use bridge_store::SqliteStore;
    use clap::Parser;
    use tokio::sync::watch;

    use super::{resolve_serve_config, run_github_sync_loop, run_until_stopped};
    use crate::cli::{
        CLI_DEFAULT_DISCORD_TOKEN_ENV, CLI_DEFAULT_GITHUB_SYNC_SECS,
        CLI_FALLBACK_DISCORD_TOKEN_ENV, Cli, Commands, ServeArgs, resolve_discord_bot_token_with,
    };
    use crate::hooks::{BridgeRuntimeStatus, DiscordBridgeStatus, GitHubBridgeStatus};

    struct QueuedGhRunner {
        responses: Mutex<VecDeque<CommandOutput>>,
        calls: Mutex<Vec<Vec<String>>>,
    }

    impl QueuedGhRunner {
        fn new(responses: Vec<CommandOutput>) -> Arc<Self> {
            Arc::new(Self {
                responses: Mutex::new(responses.into()),
                calls: Mutex::new(Vec::new()),
            })
        }

        fn calls(&self) -> Vec<Vec<String>> {
            self.calls
                .lock()
                .map_or_else(|_| Vec::new(), |guard| guard.clone())
        }
    }

    #[async_trait]
    impl CommandRunner for QueuedGhRunner {
        async fn run(
            &self,
            _program: &str,
            args: &[String],
            _stdin: Option<&str>,
        ) -> BridgeResult<CommandOutput> {
            if let Ok(mut guard) = self.calls.lock() {
                guard.push(args.to_vec());
            }
            self.responses
                .lock()
                .map_err(|_| BridgeError::Connector("mutex poisoned".to_string()))?
                .pop_front()
                .ok_or_else(|| BridgeError::Connector("no queued gh output".to_string()))
        }
    }

    #[tokio::test]
    async fn a_dispatcher_that_fails_to_start_is_started_again_until_the_hub_stops() {
        let starts = std::cell::Cell::new(0);
        let start = |fails: u32| {
            starts.set(starts.get() + 1);
            let failed = starts.get() <= fails;
            async move {
                anyhow::ensure!(!failed, "the hub did not answer");
                Ok(())
            }
        };
        let (stop, stop_rx) = watch::channel(false);
        run_until_stopped(|| start(2), stop_rx.clone(), Duration::from_millis(1)).await;
        assert_eq!(starts.get(), 3);

        starts.set(0);
        let waiting = run_until_stopped(|| start(u32::MAX), stop_rx, Duration::from_secs(600));
        let stopping = async {
            tokio::time::sleep(Duration::from_millis(20)).await;
            stop.send_replace(true);
        };
        let ended = async { tokio::join!(waiting, stopping) };
        tokio::time::timeout(Duration::from_secs(10), ended)
            .await
            .expect("a stop ends the wait");
        assert_eq!(starts.get(), 1);
    }

    #[test]
    fn serve_defaults_use_loopback_7777_and_fail_closed() {
        let args = ServeArgs::default();
        assert_eq!(args.github_sync_secs, CLI_DEFAULT_GITHUB_SYNC_SECS);
        let cfg = resolve_serve_config(&args).unwrap();
        assert_eq!(cfg.host, "127.0.0.1");
        assert_eq!(cfg.port, 7777);
        assert_eq!(cfg.discord.bot_token_env, CLI_DEFAULT_DISCORD_TOKEN_ENV);
        assert!(!cfg.allow_remote);
        assert!(!cfg.dev_no_auth);
    }

    fn parse_serve(args: &[&str]) -> ServeArgs {
        let cli = Cli::try_parse_from(args).unwrap();
        let serve_args = match cli.command {
            Commands::Serve(a) => Some(a),
            _ => None,
        };
        serve_args.unwrap()
    }

    #[test]
    fn cli_parses_github_sync_secs_default_custom_and_zero() {
        let default_args = parse_serve(&["bridge", "serve"]);
        assert_eq!(default_args.github_sync_secs, 120);

        let custom_args = parse_serve(&["bridge", "serve", "--github-sync-secs", "45"]);
        assert_eq!(custom_args.github_sync_secs, 45);

        let disabled_args = parse_serve(&[
            "bridge",
            "serve",
            "--github-repo",
            "acme/orbit",
            "--github-sync-secs",
            "0",
        ]);
        assert_eq!(disabled_args.github_sync_secs, 0);
        assert!(resolve_serve_config(&disabled_args).is_ok());
    }

    async fn seed_project(store: &dyn BridgeStore, slug: &str, name: &str, repo: Option<&str>) {
        store
            .upsert_project(UpsertProject {
                slug: slug.to_string(),
                name: name.to_string(),
                repo: repo.map(str::to_string),
                default_branch: Some("main".to_string()),
                goal: None,
                codepaths: None,
                conventions: None,
                discord_channel_id: None,
                discord_webhook_url: None,
            })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn periodic_github_sync_iterates_repo_projects_survives_errors_and_shuts_down() {
        let store: Arc<dyn BridgeStore> = Arc::new(SqliteStore::open_in_memory().unwrap());
        seed_project(store.as_ref(), "alpha-err", "Alpha", Some("org/broken")).await;
        seed_project(store.as_ref(), "no-repo", "Local Only", Some("   ")).await;
        seed_project(store.as_ref(), "orbit", "Orbit", Some("acme/orbit")).await;

        let orbit_pr = serde_json::json!([{
            "number": 1524,
            "title": "Fix webhook retry backoff",
            "url": "https://github.com/acme/orbit/pull/1524",
            "headRefName": "claude/retry-backoff",
            "headRefOid": "abcdef1234567890",
            "isDraft": false,
            "body": "Author: Claude Opus",
            "statusCheckRollup": [],
            "comments": [],
            "reviews": []
        }])
        .to_string();

        let main_sha = "1111222233334444555566667777888899990000";
        let ok = |stdout: String| CommandOutput {
            status_code: 0,
            stdout,
            stderr: String::new(),
        };
        let main_commit = serde_json::json!({
            "sha": main_sha,
            "commit": { "message": "Ship default branch fix (#1520)" }
        })
        .to_string();
        let main_check_runs = serde_json::json!({
            "check_runs": [{ "name": "ci", "status": "completed", "conclusion": "success" }]
        })
        .to_string();

        let runner = QueuedGhRunner::new(vec![
            CommandOutput {
                status_code: 1,
                stdout: String::new(),
                stderr: "HTTP 500 temporary".to_string(),
            },
            ok(orbit_pr),
            ok(main_commit),
            ok(main_check_runs),
            ok(serde_json::json!({ "statuses": [] }).to_string()),
        ]);
        let bridge = Arc::new(GitHubBridge::new(
            Arc::clone(&store),
            Arc::clone(&runner) as Arc<dyn CommandRunner>,
        ));
        let status = BridgeRuntimeStatus::new(
            GitHubBridgeStatus {
                enabled: true,
                connected: true,
                repo: None,
                last_sync_at: None,
                error: None,
                main_checks: None,
            },
            DiscordBridgeStatus::default(),
        );

        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let handle = tokio::spawn(run_github_sync_loop(
            Arc::clone(&store),
            bridge,
            status.clone(),
            Duration::from_secs(3600),
            shutdown_rx,
        ));

        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while status.snapshot().github.main_checks.is_none()
            && tokio::time::Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        let _ = shutdown_tx.send(true);
        tokio::time::timeout(Duration::from_secs(2), handle)
            .await
            .unwrap()
            .unwrap();

        assert_eq!(runner.calls().len(), 5);
        let synced_item = store.find_item_by_pr("orbit", 1524).await.unwrap().unwrap();
        assert_eq!(synced_item.pr_number, Some(1524));
        let snap = status.snapshot();
        assert_eq!(snap.github.repo.as_deref(), Some("acme/orbit"));
        assert!(snap.github.last_sync_at.is_some());
        assert_eq!(snap.github.error, None);
        let main_checks = snap.github.main_checks.expect("main_checks populated");
        assert_eq!(main_checks.branch, "main");
        assert_eq!(main_checks.sha, main_sha);
        assert_eq!(main_checks.status, "green");
    }

    #[tokio::test]
    async fn periodic_github_sync_exits_promptly_when_shutdown_sender_is_dropped() {
        let store: Arc<dyn BridgeStore> = Arc::new(SqliteStore::open_in_memory().unwrap());
        let runner = QueuedGhRunner::new(Vec::new());
        let bridge = Arc::new(GitHubBridge::new(
            Arc::clone(&store),
            runner as Arc<dyn CommandRunner>,
        ));
        let status = BridgeRuntimeStatus::default();

        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        // Also verifies `Duration::ZERO` is clamped safely rather than panicking `tokio::time::interval`.
        let handle = tokio::spawn(run_github_sync_loop(
            store,
            bridge,
            status,
            Duration::ZERO,
            shutdown_rx,
        ));

        tokio::time::sleep(Duration::from_millis(20)).await;
        drop(shutdown_tx);

        tokio::time::timeout(Duration::from_secs(2), handle)
            .await
            .expect("sync loop must exit promptly when shutdown_tx is dropped")
            .unwrap();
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

    #[test]
    fn dispatch_hub_port_matching_and_no_dispatch_cli_flags() {
        assert!(super::dispatch_hub_matches_port(
            "http://127.0.0.1:7777",
            7777
        ));
        assert!(super::dispatch_hub_matches_port(
            "http://127.0.0.1:7777/",
            7777
        ));
        assert!(!super::dispatch_hub_matches_port(
            "http://127.0.0.1:7777",
            9999
        ));
        assert!(super::dispatch_hub_matches_port("http://bridge.local", 80));
        assert!(super::dispatch_hub_matches_port(
            "https://bridge.local",
            443
        ));

        let parsed = Cli::try_parse_from([
            "bridge",
            "serve",
            "--no-dispatch",
            "--dispatch-config",
            "/tmp/custom-dispatch.toml",
        ])
        .expect("parse serve dispatch flags");
        assert!(matches!(
            parsed.command,
            Commands::Serve(ref args)
                if args.no_dispatch
                    && args.dispatch_config.as_deref()
                        == Some(std::path::Path::new("/tmp/custom-dispatch.toml"))
        ));
    }

    #[tokio::test]
    async fn http_stays_reachable_while_embedded_workers_drain_on_shutdown() {
        use axum::routing::get;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = axum::Router::new().route("/ping", get(|| async { "pong" }));

        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
        let (trigger_tx, trigger_rx) = tokio::sync::oneshot::channel::<()>();
        let (saw_200_tx, saw_200_rx) = tokio::sync::oneshot::channel::<bool>();

        // Simulates the embedded dispatcher reporting cut-off runs and rewound cursors to the
        // local HTTP server AFTER SIGTERM has arrived.
        let worker = tokio::spawn(async move {
            let _ = shutdown_rx.wait_for(|stop| *stop).await;
            tokio::time::sleep(Duration::from_millis(50)).await;
            let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
            stream
                .write_all(b"GET /ping HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
                .await
                .unwrap();
            let mut response = String::new();
            stream.read_to_string(&mut response).await.unwrap();
            let _ =
                saw_200_tx.send(response.starts_with("HTTP/1.1 200") && response.ends_with("pong"));
        });

        let server = tokio::spawn(super::serve_with_ordered_shutdown(
            listener,
            router,
            shutdown_tx,
            vec![worker],
            Duration::from_secs(5),
            async move {
                let _ = trigger_rx.await;
            },
        ));

        let _ = trigger_tx.send(());
        let saw_200 = tokio::time::timeout(Duration::from_secs(3), saw_200_rx)
            .await
            .unwrap()
            .unwrap();
        assert!(
            saw_200,
            "HTTP server must stay reachable while background workers finish draining"
        );
        tokio::time::timeout(Duration::from_secs(3), server)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }

    #[test]
    fn resolve_embedding_config_loads_toml_section_and_applies_env_overrides() {
        let dir =
            std::env::temp_dir().join(format!("bridge-embed-cfg-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let cfg_path = dir.join("hub.toml");
        std::fs::write(
            &cfg_path,
            r#"
host = "127.0.0.1"
port = 7777

[memory.embeddings]
provider = "openai_compat"
base_url = "http://127.0.0.1:8080"
model = "bge-large"
dimensions = 1024
timeout_ms = 5000
api_key_env = "LOCAL_EMBED_KEY"
batch_size = 8
"#,
        )
        .unwrap();

        let from_file = super::resolve_embedding_config_with(Some(&cfg_path), |_| None);
        assert_eq!(from_file.provider, "openai_compat");
        assert_eq!(from_file.base_url, "http://127.0.0.1:8080");
        assert_eq!(from_file.model, "bge-large");
        assert_eq!(from_file.dimensions, 1024);
        assert_eq!(from_file.timeout_ms, 5000);
        assert_eq!(from_file.api_key_env.as_deref(), Some("LOCAL_EMBED_KEY"));
        assert_eq!(from_file.batch_size, 8);

        let overlaid = super::resolve_embedding_config_with(Some(&cfg_path), |key| match key {
            "BRIDGE_MEMORY_EMBEDDING_PROVIDER" => Some("ollama".to_string()),
            "BRIDGE_MEMORY_EMBEDDING_MODEL" => Some("nomic-embed-text".to_string()),
            "BRIDGE_MEMORY_EMBEDDING_BATCH_SIZE" => Some("24".to_string()),
            _ => None,
        });
        assert_eq!(overlaid.provider, "ollama");
        assert_eq!(overlaid.base_url, "http://127.0.0.1:8080");
        assert_eq!(overlaid.model, "nomic-embed-text");
        assert_eq!(overlaid.batch_size, 24);
        let _ = std::fs::remove_dir_all(&dir);
    }

    struct FakeGhPrStateRunner;

    #[async_trait::async_trait]
    impl bridge_connectors::github::CommandRunner for FakeGhPrStateRunner {
        async fn run(
            &self,
            _program: &str,
            args: &[String],
            _stdin: Option<&str>,
        ) -> bridge_core::BridgeResult<bridge_connectors::github::CommandOutput> {
            let pr_num = args.get(2).map_or("", String::as_str);
            let stdout = match pr_num {
                "108" => {
                    r#"{"number":108,"state":"CLOSED","mergedAt":null,"headRefOid":"aaa111","isDraft":false,"headRefName":"feat/old","body":"","statusCheckRollup":[]}"#
                }
                "221" => {
                    r#"{"number":221,"state":"MERGED","mergedAt":"2026-01-01T00:00:00Z","headRefOid":"bbb222","isDraft":false,"headRefName":"feat/dup","body":"","statusCheckRollup":[]}"#
                }
                "222" => {
                    r#"{"number":222,"state":"OPEN","mergedAt":null,"headRefOid":"ccc333","isDraft":false,"headRefName":"feat/live","body":"","statusCheckRollup":[]}"#
                }
                _ => {
                    return Ok(bridge_connectors::github::CommandOutput {
                        status_code: 1,
                        stdout: String::new(),
                        stderr: "not found".to_string(),
                    });
                }
            };
            Ok(bridge_connectors::github::CommandOutput {
                status_code: 0,
                stdout: stdout.to_string(),
                stderr: String::new(),
            })
        }
    }

    fn test_pr_lifecycle_card(
        kind: bridge_core::ApprovalKind,
        action_kind: &str,
        title: &str,
        target: &str,
    ) -> bridge_core::CreateApproval {
        bridge_core::CreateApproval {
            project_slug: "demo".to_string(),
            channel: "reviews".to_string(),
            requester_id: "worker-bot".to_string(),
            requester_role: Some(bridge_core::AgentRole::Agent),
            kind,
            action_kind: action_kind.to_string(),
            title: title.to_string(),
            target: target.to_string(),
            multi_select: false,
            min_selections: None,
            max_selections: None,
            allow_other: false,
            details: String::new(),
            options: if kind == bridge_core::ApprovalKind::Decision {
                vec![
                    bridge_core::ApprovalOptionInput::Label("Close on GitHub".to_string()),
                    bridge_core::ApprovalOptionInput::Label("Keep open".to_string()),
                ]
            } else {
                Vec::new()
            },
            ttl_secs: None,
            post_message: false,
            source: bridge_core::MessageSource::Mcp,
            session_run_id: None,
        }
    }

    #[tokio::test]
    async fn reconcile_project_merge_approvals_live_closes_pr_decisions_and_keeps_unrelated_ones() {
        use std::sync::Arc;

        use bridge_core::{ApprovalKind, ApprovalState, BridgeStore, UpsertProject};
        use bridge_store::SqliteStore;

        let store = Arc::new(SqliteStore::open_in_memory().unwrap());
        store
            .upsert_project(UpsertProject {
                slug: "demo".to_string(),
                name: "Demo".to_string(),
                repo: Some("org/repo".to_string()),
                default_branch: Some("main".to_string()),
                goal: None,
                codepaths: None,
                conventions: None,
                discord_channel_id: None,
                discord_webhook_url: None,
            })
            .await
            .unwrap();

        // None of these PRs exist in `work_items`, so reconciliation MUST happen via live GitHub probe.
        let closed_decision = store
            .create_approval(test_pr_lifecycle_card(
                ApprovalKind::Decision,
                "decision",
                "Please close PR #108 on GitHub (replaced by merged #111)",
                "org/repo PR #108",
            ))
            .await
            .unwrap();
        let merged_decision = store
            .create_approval(test_pr_lifecycle_card(
                ApprovalKind::Decision,
                "decision",
                "Close superseded PR #221 on GitHub (landed via PR #227)",
                "org/repo#221",
            ))
            .await
            .unwrap();
        let open_decision = store
            .create_approval(test_pr_lifecycle_card(
                ApprovalKind::Decision,
                "decision",
                "Close superseded PR #222 on GitHub",
                "org/repo#222",
            ))
            .await
            .unwrap();
        let unrelated_decision = store
            .create_approval(test_pr_lifecycle_card(
                ApprovalKind::Decision,
                "decision",
                "Architecture decision for PR #108: keep old format?",
                "org/repo PR #108",
            ))
            .await
            .unwrap();
        let merged_approval = store
            .create_approval(test_pr_lifecycle_card(
                ApprovalKind::Approval,
                "merge_pr",
                "Merge PR #221",
                "org/repo#221",
            ))
            .await
            .unwrap();

        let bridge = GitHubBridge::new(
            Arc::clone(&store) as Arc<dyn BridgeStore>,
            Arc::new(FakeGhPrStateRunner),
        );
        super::reconcile_project_merge_approvals(store.as_ref(), &bridge, "demo", "org/repo").await;

        let check = |id: String| {
            let store = Arc::clone(&store);
            async move { store.get_approval(&id).await.unwrap().unwrap() }
        };
        let after_closed = check(closed_decision.id).await;
        assert_eq!(after_closed.state, ApprovalState::Cancelled);
        assert_eq!(
            after_closed.decision_note.as_deref(),
            Some("Auto-closed: PR #108 is already closed on GitHub.")
        );

        let after_merged = check(merged_decision.id).await;
        assert_eq!(after_merged.state, ApprovalState::Cancelled);
        assert_eq!(
            after_merged.decision_note.as_deref(),
            Some("Auto-closed: PR #221 is already merged on GitHub.")
        );

        let after_merge_approval = check(merged_approval.id).await;
        assert_eq!(after_merge_approval.state, ApprovalState::Cancelled);
        assert_eq!(
            after_merge_approval.decision_note.as_deref(),
            Some("Auto-closed: PR #221 is already merged on GitHub.")
        );

        assert_eq!(check(open_decision.id).await.state, ApprovalState::Pending);
        assert_eq!(
            check(unrelated_decision.id).await.state,
            ApprovalState::Pending
        );
    }
}
