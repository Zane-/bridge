//! Shared Axum application state for `bridge-server`.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use bridge_core::{
    BridgeStore, BuildPriority, DEFAULT_FALLBACK_TOOLCHAINS, DispatchModelCatalogResponse,
    InMemoryCachePersistenceStore, LocalProjectDispatch, ProjectDispatchSettings, SystemClock,
    ToolchainPreset, VoiceConfig, detect_toolchains_in_dir, normalize_toolchains,
};
use bridge_dispatch::{DispatchConfig, DispatchReloader};
use bridge_mcp::{BridgeHooks, McpState, MemoryThrottler};
use tokio::sync::{Notify, watch};

use crate::auth::AuthConfig;
use crate::build_lease::BuildLeaseService;
use crate::cache::CacheLifecycleRegistry;
use crate::context::{
    AutoCaptureHook, CheckpointHook, ContextHookRegistry, MemoryRecallHook,
    register_builtin_context_hooks,
};
use crate::flows::{FlowEngine, ServerFlowRuntimeHooks};
use crate::hooks::BridgeRuntimeStatus;
use crate::item_diff::GithubDiffCache;
use crate::memory::{EmbeddingConfig, MemoryEngine};
use crate::push::PushService;
use crate::self_update::Updater;
use crate::skill_engine::{PinnedGitSkillRegistryLoader, SkillEngine, SkillTriggerHook};
use crate::task_sync::TaskSyncRunner;
use crate::voice::VoiceRuntime;

/// Shared state cloned across all REST, SSE, and auth middleware handlers.
#[derive(Clone)]
pub struct AppState {
    /// Persistent store and live `HubEvent` broadcast bus.
    pub store: Arc<dyn BridgeStore>,
    /// External bridge hooks (GitHub PR sync & cross-review commenting).
    pub hooks: Arc<dyn BridgeHooks>,
    /// Bearer authentication mode (fail-closed by default).
    pub auth: AuthConfig,
    /// Runtime health status for GitHub and Discord bridges.
    pub bridges: BridgeRuntimeStatus,
    /// Direct APNs push notification service.
    pub push: Arc<PushService>,
    /// Public or local base URL used when generating client configuration snippets.
    pub hub_public_url: String,
    /// Graceful server shutdown signal used to close open SSE streams immediately on exit.
    pub shutdown_rx: watch::Receiver<bool>,
    /// Per-project `dispatch.toml` baseline loaded by the embedded dispatcher (display only).
    pub dispatch_baseline: DispatchBaseline,
    /// Recently fetched GitHub PR diffs, used when there's no local checkout.
    pub github_diffs: Arc<GithubDiffCache>,
    /// Asks the work queue worker to run now instead of at its next tick.
    pub work_queue_wake: Arc<Notify>,
    /// Task file syncs under way.
    pub task_sync: Arc<TaskSyncRunner>,
    /// Hub-wide default daily report hour (in hub local time) for projects without `time_utc`.
    pub daily_report_hour: i8,
    /// Whether the hub's scheduled daily report worker is running (`false` with `--no-daily-report`).
    pub daily_report_enabled: bool,
    /// Voice call settings and secrets; `None` when calls are off.
    pub voice: Option<Arc<VoiceRuntime>>,
    /// The `[voice]` config as written, to explain why calls are off.
    pub voice_config: Arc<VoiceConfig>,
    /// Hub build-lease priority queue service coordinating concurrent builds across projects.
    pub build_leases: Arc<BuildLeaseService>,
    /// Host memory-pressure admission controller shared with the MCP server.
    pub memory_throttler: Arc<MemoryThrottler>,
    /// Project-isolated hybrid memory recall, vector cache, repo loader, and embedding engine.
    pub memory_engine: Arc<MemoryEngine>,
    /// Lifecycle registry coordinating persistent TTL caches across Hub startup, sweeps, and shutdown.
    pub cache_registry: Arc<CacheLifecycleRegistry>,
    /// Generic context lifecycle hook registry (`skills.trigger`, `memory.recall`,
    /// `memory.checkpoint`, `memory.auto_capture`).
    pub context_hooks: Arc<ContextHookRegistry>,
    /// Project-isolated skill trigger engine (dedicated skill vectors, query cache, and
    /// precision-first trigger matching), sharing the Hub's embedding registry.
    pub skill_engine: Arc<SkillEngine>,
    /// Modular Bridge Flows execution, dry-run, approval-resume, and replay engine.
    pub flow_engine: Arc<FlowEngine>,
    /// Updates the hub and the iOS app from Settings; disabled unless `serve` attaches one.
    pub updater: Arc<Updater>,
    /// Debounced background single-PR GitHub reconciler invoked on `GET /api/items/{id}`.
    pub pr_view_reconcile: Arc<PrViewReconciler>,
}

const PR_VIEW_RECONCILE_COOLDOWN: Duration = Duration::from_secs(15);
const PR_VIEW_RECONCILE_MAX_ENTRIES: usize = 512;

#[derive(Debug, Default)]
struct PrViewReconcileEntry {
    in_flight: bool,
    last_started: Option<Instant>,
}

/// Debounces on-view background GitHub PR reconciliation triggered by `GET /api/items/{id}`.
#[derive(Debug)]
pub struct PrViewReconciler {
    enabled: bool,
    cooldown: Duration,
    entries: Mutex<BTreeMap<(String, u64), PrViewReconcileEntry>>,
}

impl PrViewReconciler {
    /// Returns a disabled reconciler (no background `gh` calls on item reads).
    #[must_use]
    pub const fn disabled() -> Self {
        Self {
            enabled: false,
            cooldown: PR_VIEW_RECONCILE_COOLDOWN,
            entries: Mutex::new(BTreeMap::new()),
        }
    }

    /// Returns an enabled reconciler using the default 15-second per-PR cooldown.
    #[must_use]
    pub const fn enabled() -> Self {
        Self {
            enabled: true,
            cooldown: PR_VIEW_RECONCILE_COOLDOWN,
            entries: Mutex::new(BTreeMap::new()),
        }
    }

    /// Returns an enabled reconciler with a custom cooldown (useful for tests).
    #[must_use]
    pub const fn with_cooldown(cooldown: Duration) -> Self {
        Self {
            enabled: true,
            cooldown,
            entries: Mutex::new(BTreeMap::new()),
        }
    }

    fn try_begin(&self, project_slug: &str, pr_number: u64) -> Option<(String, u64)> {
        if !self.enabled || pr_number == 0 {
            return None;
        }
        let key = (project_slug.trim().to_ascii_lowercase(), pr_number);
        if key.0.is_empty() {
            return None;
        }
        let now = Instant::now();
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.len() >= PR_VIEW_RECONCILE_MAX_ENTRIES {
            let cooldown = self.cooldown;
            guard.retain(|_, e| {
                e.in_flight
                    || e.last_started
                        .is_some_and(|t| now.duration_since(t) < cooldown)
            });
            if guard.len() >= PR_VIEW_RECONCILE_MAX_ENTRIES && !guard.contains_key(&key) {
                return None;
            }
        }
        let entry = guard.entry(key.clone()).or_default();
        if entry.in_flight {
            return None;
        }
        if entry
            .last_started
            .is_some_and(|t| now.duration_since(t) < self.cooldown)
        {
            return None;
        }
        entry.in_flight = true;
        entry.last_started = Some(now);
        Some(key)
    }

    fn finish(&self, key: &(String, u64)) {
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(entry) = guard.get_mut(key) {
            entry.in_flight = false;
            entry.last_started = Some(Instant::now());
        }
    }
}

#[derive(Debug, Default)]
struct DispatchBaselineInner {
    projects: BTreeMap<String, LocalProjectDispatch>,
    repo_paths: BTreeMap<String, PathBuf>,
    model_catalog: Option<DispatchModelCatalogResponse>,
    config_path: Option<PathBuf>,
    reloader: Option<DispatchReloader>,
}

/// Shared, read-mostly map of project slug → local `dispatch.toml` values, repo paths,
/// config file location, and live hot-reload handle.
#[derive(Debug, Clone, Default)]
pub struct DispatchBaseline(Arc<RwLock<DispatchBaselineInner>>);

impl DispatchBaseline {
    /// Replaces the whole baseline (called once the embedded dispatcher's config is loaded).
    pub fn set(&self, projects: BTreeMap<String, LocalProjectDispatch>) {
        if let Ok(mut guard) = self.0.write() {
            guard.projects = projects;
        }
    }

    /// Replaces the project slug → local repo root map loaded from `dispatch.toml`.
    pub fn set_repo_paths(&self, repo_paths: BTreeMap<String, PathBuf>) {
        if let Ok(mut guard) = self.0.write() {
            guard.repo_paths = repo_paths;
        }
    }

    /// Replaces the validated per-harness model catalog served by `GET /api/dispatch/models`.
    pub fn set_model_catalog(&self, catalog: DispatchModelCatalogResponse) {
        if let Ok(mut guard) = self.0.write() {
            guard.model_catalog = Some(catalog);
        }
    }

    /// Records the active `dispatch.toml` path managed by the admin config editor.
    pub fn set_config_path(&self, path: PathBuf) {
        if let Ok(mut guard) = self.0.write() {
            guard.config_path = Some(path);
        }
    }

    /// Returns the configured `dispatch.toml` file path, if attached.
    #[must_use]
    pub fn config_path(&self) -> Option<PathBuf> {
        self.0.read().ok().and_then(|g| g.config_path.clone())
    }

    /// Attaches the embedded dispatcher's live hot-reload handle.
    pub fn set_reloader(&self, reloader: DispatchReloader) {
        if let Ok(mut guard) = self.0.write() {
            guard.reloader = Some(reloader);
        }
    }

    /// Returns the embedded dispatcher's live hot-reload handle, if active.
    #[must_use]
    pub fn reloader(&self) -> Option<DispatchReloader> {
        self.0.read().ok().and_then(|g| g.reloader.clone())
    }

    /// Refreshes project baselines, local repo paths, and model catalogs from a parsed `dispatch.toml`.
    pub fn apply_dispatch_config(&self, dispatch_cfg: &DispatchConfig) {
        let projects: BTreeMap<String, LocalProjectDispatch> = dispatch_cfg
            .projects
            .iter()
            .map(|(slug, p)| {
                (
                    slug.trim().to_ascii_lowercase(),
                    LocalProjectDispatch {
                        enabled: p.enabled,
                        allow_agent_worktree_edit: p.allow_agent_worktree_edit,
                        lead_agent: p
                            .lead_agent
                            .as_deref()
                            .map(str::trim)
                            .filter(|l| !l.is_empty())
                            .map(str::to_ascii_lowercase),
                        toolchains: p.toolchains.clone().map(normalize_toolchains),
                        detected_toolchains: detect_toolchains_in_dir(&p.cwd),
                        build_priority: p.build_priority,
                    },
                )
            })
            .collect();
        self.set(projects);
        self.set_repo_paths(
            dispatch_cfg
                .projects
                .iter()
                .map(|(slug, p)| (slug.trim().to_ascii_lowercase(), p.cwd.clone()))
                .collect(),
        );
        self.set_model_catalog(bridge_dispatch::curated_model_catalog_for_config(
            dispatch_cfg,
        ));
        if tokio::runtime::Handle::try_current().is_ok() {
            let baseline_refresh = self.clone();
            let cfg_for_discovery = dispatch_cfg.clone();
            tokio::task::spawn_blocking(move || {
                let discovered = bridge_dispatch::discover_model_catalog(&cfg_for_discovery);
                baseline_refresh.set_model_catalog(discovered);
            });
        }
    }

    /// Returns the validated per-harness model catalog (falling back to curated catalogs when
    /// no embedded dispatcher is loaded).
    #[must_use]
    pub fn model_catalog(&self) -> DispatchModelCatalogResponse {
        self.0
            .read()
            .ok()
            .and_then(|g| g.model_catalog.clone())
            .unwrap_or_else(DispatchModelCatalogResponse::curated_default)
    }

    /// Returns the configured local repo root for `project_slug`, if present in `dispatch.toml`.
    #[must_use]
    pub fn repo_path_for(&self, project_slug: &str) -> Option<PathBuf> {
        let key = project_slug.trim().to_ascii_lowercase();
        self.0
            .read()
            .ok()
            .and_then(|g| g.repo_paths.get(&key).cloned())
    }

    /// Returns the `dispatch.toml` `build_priority` baseline for `project_slug`, if configured.
    #[must_use]
    pub fn build_priority_for(&self, project_slug: &str) -> Option<BuildPriority> {
        let key = project_slug.trim().to_ascii_lowercase();
        self.0
            .read()
            .ok()
            .and_then(|g| g.projects.get(&key).and_then(|local| local.build_priority))
    }

    /// Returns the effective toolchains currently active for `project_slug` given an optional
    /// stored settings row (live override → `dispatch.toml` → repo auto-detect → fallback).
    #[must_use]
    pub fn effective_toolchains_for(
        &self,
        project_slug: &str,
        settings: Option<&ProjectDispatchSettings>,
    ) -> Vec<ToolchainPreset> {
        self.configured_or_detected_toolchains_for(project_slug, settings)
            .unwrap_or_else(|| DEFAULT_FALLBACK_TOOLCHAINS.to_vec())
    }

    /// Returns explicitly configured or repo-detected toolchains for `project_slug` without
    /// falling back to [`DEFAULT_FALLBACK_TOOLCHAINS`].
    #[must_use]
    pub fn configured_or_detected_toolchains_for(
        &self,
        project_slug: &str,
        settings: Option<&ProjectDispatchSettings>,
    ) -> Option<Vec<ToolchainPreset>> {
        if let Some(live) = settings.and_then(|s| s.toolchains.as_ref()) {
            return Some(normalize_toolchains(live.iter().copied()));
        }
        let key = project_slug.trim().to_ascii_lowercase();
        let baseline = self
            .0
            .read()
            .ok()
            .and_then(|g| g.projects.get(&key).cloned());
        if let Some(local) = baseline {
            if let Some(configured) = local.toolchains {
                return Some(normalize_toolchains(configured));
            }
            if !local.detected_toolchains.is_empty() {
                return Some(normalize_toolchains(local.detected_toolchains));
            }
        }
        None
    }

    fn snapshot(&self) -> BTreeMap<String, LocalProjectDispatch> {
        self.0.read().map_or_default(|g| g.projects.clone())
    }

    /// Attaches `local` to every stored row and adds an override-free row for every baseline
    /// project without one, so clients always see what is actually in effect.
    #[must_use]
    pub fn annotate(&self, rows: Vec<ProjectDispatchSettings>) -> Vec<ProjectDispatchSettings> {
        let mut baseline = self.snapshot();
        let mut out: Vec<ProjectDispatchSettings> = rows
            .into_iter()
            .map(|mut row| {
                row.local = baseline.remove(&row.project_slug);
                row
            })
            .collect();
        out.extend(
            baseline
                .into_iter()
                .map(|(slug, local)| ProjectDispatchSettings {
                    project_slug: slug,
                    local: Some(local),
                    ..Default::default()
                }),
        );
        out.sort_by(|a, b| a.project_slug.cmp(&b.project_slug));
        out
    }

    /// Attaches `local` to a single row.
    #[must_use]
    pub fn annotate_one(&self, mut row: ProjectDispatchSettings) -> ProjectDispatchSettings {
        row.local = self.snapshot().remove(&row.project_slug);
        row
    }
}

impl AppState {
    /// Creates a new [`AppState`] ready to mount with [`crate::build_router`].
    #[must_use]
    pub fn new(
        store: Arc<dyn BridgeStore>,
        hooks: Arc<dyn BridgeHooks>,
        auth: AuthConfig,
        bridges: BridgeRuntimeStatus,
        hub_public_url: impl Into<String>,
    ) -> Self {
        let (_tx, shutdown_rx) = watch::channel(false);
        let dispatch_baseline = DispatchBaseline::default();
        let baseline_for_memory = dispatch_baseline.clone();
        let memory_engine = Arc::new(
            MemoryEngine::new(
                Arc::clone(&store),
                EmbeddingConfig::lexical_only(),
                std::env::temp_dir().join("bridge-memory-default"),
            )
            .with_repo_root_resolver(move |slug| baseline_for_memory.repo_path_for(slug)),
        );
        let skill_engine = Arc::new(build_skill_engine(&store, &memory_engine, None));
        let cache_registry = Arc::new(CacheLifecycleRegistry::new());
        let _ = cache_registry.register(skill_engine.query_embedding_cache());
        if let Some(ext_cache) = skill_engine.external_registry_cache() {
            let _ = cache_registry.register(ext_cache);
        }
        let context_hooks = ContextHookRegistry::new(Arc::clone(&store), Arc::new(SystemClock));
        register_builtin_context_hooks(
            &context_hooks,
            Arc::clone(&memory_engine),
            Arc::clone(&skill_engine),
        );
        let context_hooks = Arc::new(context_hooks);
        Self {
            store,
            hooks,
            auth,
            bridges,
            push: Arc::new(PushService::disabled()),
            hub_public_url: hub_public_url.into(),
            shutdown_rx,
            dispatch_baseline,
            github_diffs: Arc::default(),
            work_queue_wake: Arc::default(),
            task_sync: Arc::default(),
            daily_report_hour: crate::daily_report::DEFAULT_DAILY_REPORT_HOUR,
            daily_report_enabled: true,
            voice: None,
            voice_config: Arc::default(),
            build_leases: Arc::new(BuildLeaseService::new()),
            memory_throttler: Arc::new(MemoryThrottler::disabled()),
            memory_engine,
            cache_registry,
            context_hooks,
            skill_engine,
            flow_engine: Arc::new(FlowEngine::new()),
            updater: Arc::new(Updater::disabled()),
            pr_view_reconcile: Arc::new(PrViewReconciler::disabled()),
        }
    }

    /// Attaches a [`PrViewReconciler`] controlling background single-PR sync on item views.
    #[must_use]
    pub fn with_pr_view_reconciler(mut self, reconciler: Arc<PrViewReconciler>) -> Self {
        self.pr_view_reconcile = reconciler;
        self
    }

    /// Spawns a non-blocking, debounced single-PR GitHub sync when `item` still appears to have
    /// an open PR, so PRs merged or closed outside Bridge converge immediately when viewed.
    pub fn maybe_reconcile_pr_in_background(&self, item: &bridge_core::WorkItem) {
        if *self.shutdown_rx.borrow() {
            return;
        }
        let Some(pr_number) = item.pr_number.filter(|&n| n > 0) else {
            return;
        };
        if matches!(
            item.status,
            bridge_core::ItemStatus::Merged | bridge_core::ItemStatus::Closed
        ) || item.pr_state.is_some_and(bridge_core::PrState::is_terminal)
        {
            return;
        }
        let Some(key) = self
            .pr_view_reconcile
            .try_begin(&item.project_slug, pr_number)
        else {
            return;
        };
        let hooks = Arc::clone(&self.hooks);
        let reconciler = Arc::clone(&self.pr_view_reconcile);
        let project_slug = item.project_slug.clone();
        tokio::spawn(async move {
            struct FinishGuard {
                reconciler: Arc<PrViewReconciler>,
                key: (String, u64),
            }
            impl Drop for FinishGuard {
                fn drop(&mut self) {
                    self.reconciler.finish(&self.key);
                }
            }
            let _guard = FinishGuard { reconciler, key };
            if let Err(err) = hooks
                .sync_github(&project_slug, Some(vec![pr_number]))
                .await
            {
                tracing::debug!(
                    project = %project_slug,
                    pr_number,
                    error = %err,
                    "background on-view PR reconciliation skipped or failed"
                );
            }
        });
    }

    /// Attaches the [`Updater`] behind `/api/update`.
    #[must_use]
    pub fn with_updater(mut self, updater: Arc<Updater>) -> Self {
        self.updater = updater;
        self
    }

    /// Sets the hub-wide default daily report hour (in hub local time) shown by report settings.
    #[must_use]
    pub const fn with_daily_report_hour(mut self, hour: i8) -> Self {
        self.daily_report_hour = hour;
        self
    }

    /// Records whether the hub's scheduled daily report worker is enabled.
    #[must_use]
    pub const fn with_daily_report_enabled(mut self, enabled: bool) -> Self {
        self.daily_report_enabled = enabled;
        self
    }

    /// Attaches a shared or test-configured [`BuildLeaseService`].
    #[must_use]
    pub fn with_build_leases(mut self, build_leases: Arc<BuildLeaseService>) -> Self {
        self.build_leases = build_leases;
        self
    }

    /// Attaches a host memory-pressure [`MemoryThrottler`] enforced on MCP `tools/call` requests.
    #[must_use]
    pub fn with_memory_throttler(mut self, throttler: Arc<MemoryThrottler>) -> Self {
        self.memory_throttler = throttler;
        self
    }

    /// Attaches a configured [`MemoryEngine`] (e.g. production `EmbeddingConfig::from_env()` or a
    /// test double provider), rebinds the built-in memory context hooks to it, and rebuilds the
    /// [`SkillEngine`] on its shared embedding registry and repo-root resolver.
    #[must_use]
    pub fn with_memory_engine(mut self, memory_engine: Arc<MemoryEngine>) -> Self {
        self.memory_engine = Arc::clone(&memory_engine);
        let existing_loader = self.skill_engine.pinned_registry_loader();
        let existing_source = self.skill_engine.registry_source();
        let mut skill_engine = build_skill_engine(&self.store, &memory_engine, existing_loader);
        if skill_engine.registry_source().is_none()
            && let Some(source) = existing_source
        {
            skill_engine = skill_engine.with_registry_source(source);
        }
        self = self.with_skill_engine(Arc::new(skill_engine));
        let rebound = self
            .context_hooks
            .clone_with_replaced(Arc::new(MemoryRecallHook::new(Arc::clone(&memory_engine))))
            .and_then(|reg| {
                reg.clone_with_replaced(Arc::new(CheckpointHook::new(Arc::clone(&memory_engine))))
            })
            .and_then(|reg| reg.clone_with_replaced(Arc::new(AutoCaptureHook::new(memory_engine))));
        if let Ok(reg) = rebound {
            self.context_hooks = Arc::new(reg);
        }
        self
    }

    /// Attaches a configured [`SkillEngine`]: registers its `skills.query_embeddings` cache in
    /// [`Self::cache_registry`] and rebinds the `skills.trigger` context hook to it.
    #[must_use]
    pub fn with_skill_engine(mut self, skill_engine: Arc<SkillEngine>) -> Self {
        let _ = self
            .cache_registry
            .register_or_replace(skill_engine.query_embedding_cache());
        if let Some(ext_cache) = skill_engine.external_registry_cache() {
            let _ = self.cache_registry.register_or_replace(ext_cache);
        }
        if let Ok(reg) = self
            .context_hooks
            .clone_with_replaced(Arc::new(SkillTriggerHook::new(Arc::clone(&skill_engine))))
        {
            self.context_hooks = Arc::new(reg);
        }
        self.skill_engine = skill_engine;
        self
    }

    /// Attaches a shared or test-configured [`ContextHookRegistry`].
    #[must_use]
    pub fn with_context_hooks(mut self, context_hooks: Arc<ContextHookRegistry>) -> Self {
        self.context_hooks = context_hooks;
        self
    }

    /// Attaches a shared [`CacheLifecycleRegistry`] exposing live TTL cache observability and
    /// lifecycle coordination.
    #[must_use]
    pub fn with_cache_registry(mut self, cache_registry: Arc<CacheLifecycleRegistry>) -> Self {
        self.cache_registry = cache_registry;
        self
    }

    /// Resolves a project's effective [`BuildPriority`]: live `dispatch_project_settings`
    /// override -> `dispatch.toml` baseline -> [`BuildPriority::Normal`].
    pub async fn effective_project_build_priority(&self, project_slug: &str) -> BuildPriority {
        resolve_effective_build_priority(self.store.as_ref(), &self.dispatch_baseline, project_slug)
            .await
    }

    /// Turns voice calls on.
    #[must_use]
    pub fn with_voice(mut self, voice: Option<Arc<VoiceRuntime>>) -> Self {
        self.voice = voice;
        self
    }

    /// Keeps the `[voice]` config so the owner can be told what is missing.
    #[must_use]
    pub fn with_voice_config(mut self, config: VoiceConfig) -> Self {
        self.voice_config = Arc::new(config);
        self
    }

    /// Shares a [`DispatchBaseline`] that the embedded dispatcher fills once its config loads.
    #[must_use]
    pub fn with_dispatch_baseline(mut self, baseline: DispatchBaseline) -> Self {
        self.dispatch_baseline = baseline;
        self
    }

    /// Attaches a configured [`PushService`] for direct APNs delivery.
    #[must_use]
    pub fn with_push(mut self, push: Arc<PushService>) -> Self {
        self.push = push;
        self
    }

    /// Attaches a live shutdown signal receiver so open SSE streams terminate on server exit.
    #[must_use]
    pub fn with_shutdown(mut self, shutdown_rx: watch::Receiver<bool>) -> Self {
        self.shutdown_rx = shutdown_rx;
        self
    }

    /// Builds the [`McpState`] sharing this server's `store`, `hooks`, `memory_throttler`, and
    /// `flow_engine` runtime hooks.
    #[must_use]
    pub fn mcp_state(&self) -> Arc<McpState> {
        Arc::new(
            McpState::with_hooks(Arc::clone(&self.store), Arc::clone(&self.hooks))
                .with_throttler(Arc::clone(&self.memory_throttler))
                .with_flow_hooks(Arc::new(ServerFlowRuntimeHooks::new(self.clone()))),
        )
    }
}

/// Builds a [`SkillEngine`] sharing `memory_engine`'s embedding registry and repo-root resolver.
fn build_skill_engine(
    store: &Arc<dyn BridgeStore>,
    memory_engine: &Arc<MemoryEngine>,
    existing_loader: Option<Arc<PinnedGitSkillRegistryLoader>>,
) -> SkillEngine {
    let resolver_engine = Arc::clone(memory_engine);
    let loader = existing_loader.unwrap_or_else(|| {
        Arc::new(PinnedGitSkillRegistryLoader::new(
            std::env::temp_dir().join("bridge-skill-registries-default"),
            Arc::new(SystemClock),
            Arc::new(InMemoryCachePersistenceStore::new()),
        ))
    });
    SkillEngine::new(Arc::clone(store), memory_engine.embedding_registry())
        .with_pinned_registry_loader(loader)
        .with_repo_root_resolver(move |slug| resolver_engine.repo_root_for(slug))
}

/// Resolves a project's effective [`BuildPriority`]: live `dispatch_project_settings` override,
/// falling back to the `dispatch.toml` baseline, defaulting to [`BuildPriority::Normal`].
pub(crate) async fn resolve_effective_build_priority(
    store: &dyn BridgeStore,
    baseline: &DispatchBaseline,
    project_slug: &str,
) -> BuildPriority {
    let key = project_slug.trim().to_ascii_lowercase();
    if !key.is_empty()
        && let Ok(rows) = store.list_project_dispatch_settings().await
        && let Some(priority) = rows
            .into_iter()
            .find(|row| row.project_slug.eq_ignore_ascii_case(&key))
            .and_then(|row| row.build_priority)
    {
        return priority;
    }
    baseline
        .build_priority_for(&key)
        .unwrap_or(BuildPriority::Normal)
}

impl std::fmt::Debug for AppState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppState")
            .field("auth", &self.auth)
            .field("hub_public_url", &self.hub_public_url)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn baseline_annotates_rows_and_adds_override_free_toml_projects() {
        let baseline = DispatchBaseline::default();
        let local = |edit: bool| LocalProjectDispatch {
            enabled: true,
            allow_agent_worktree_edit: edit,
            lead_agent: None,
            toolchains: None,
            detected_toolchains: Vec::new(),
            build_priority: None,
        };
        baseline.set(BTreeMap::from([
            ("bridge".to_string(), local(true)),
            ("penny".to_string(), local(false)),
        ]));
        let stored = vec![
            ProjectDispatchSettings {
                project_slug: "bridge".to_string(),
                enabled: Some(false),
                ..Default::default()
            },
            ProjectDispatchSettings {
                project_slug: "notoml".to_string(),
                ..Default::default()
            },
        ];
        let rows = baseline.annotate(stored);
        let slugs: Vec<_> = rows.iter().map(|r| r.project_slug.as_str()).collect();
        assert_eq!(slugs, ["bridge", "notoml", "penny"]);
        assert_eq!(rows[0].enabled, Some(false));
        assert_eq!(rows[0].local, Some(local(true)));
        assert_eq!(rows[1].local, None);
        assert_eq!(rows[2].enabled, None, "toml-only rows carry no override");
        assert_eq!(rows[2].local, Some(local(false)));

        let one = baseline.annotate_one(ProjectDispatchSettings {
            project_slug: "penny".to_string(),
            ..Default::default()
        });
        assert_eq!(one.local, Some(local(false)));
    }
}
