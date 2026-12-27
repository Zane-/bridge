//! Shared Axum application state for `bridge-server`.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use bridge_core::{
    BridgeStore, DispatchModelCatalogResponse, LocalProjectDispatch, ProjectDispatchSettings,
};
use bridge_mcp::{BridgeHooks, McpState};
use tokio::sync::watch;

use crate::auth::AuthConfig;
use crate::hooks::BridgeRuntimeStatus;
use crate::push::PushService;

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
}

#[derive(Debug, Default)]
struct DispatchBaselineInner {
    projects: BTreeMap<String, LocalProjectDispatch>,
    repo_paths: BTreeMap<String, PathBuf>,
    model_catalog: Option<DispatchModelCatalogResponse>,
}

/// Shared, read-mostly map of project slug → local `dispatch.toml` values and repo paths.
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
        Self {
            store,
            hooks,
            auth,
            bridges,
            push: Arc::new(PushService::disabled()),
            hub_public_url: hub_public_url.into(),
            shutdown_rx,
            dispatch_baseline: DispatchBaseline::default(),
        }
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

    /// Builds the [`McpState`] sharing this server's `store` and `hooks`.
    #[must_use]
    pub fn mcp_state(&self) -> Arc<McpState> {
        Arc::new(McpState::with_hooks(
            Arc::clone(&self.store),
            Arc::clone(&self.hooks),
        ))
    }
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
