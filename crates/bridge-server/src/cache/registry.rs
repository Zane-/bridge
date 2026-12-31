//! Lifecycle coordinator for all registered persistent TTL caches (`CacheLifecycleRegistry`)
//! and periodic background RAM expiration sweeper (`run_cache_sweeper`).

use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use bridge_core::{CacheFlushReport, CacheReloadReport, CacheStats};
use tokio::sync::watch;
use tokio::time::MissedTickBehavior;
use tracing::{debug, info, warn};

use crate::cache::ttl_cache::ManagedTtlCache;

const MIN_SWEEP_INTERVAL: Duration = Duration::from_millis(10);

/// Central registry coordinating startup warm-up, periodic RAM sweeping, project invalidation,
/// runtime telemetry, and graceful shutdown persistence across all registered TTL caches.
#[derive(Default)]
pub struct CacheLifecycleRegistry {
    caches: RwLock<Vec<Arc<dyn ManagedTtlCache>>>,
}

impl std::fmt::Debug for CacheLifecycleRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let namespaces: Vec<String> = self
            .snapshot_caches()
            .into_iter()
            .map(|c| c.namespace().to_string())
            .collect();
        f.debug_struct("CacheLifecycleRegistry")
            .field("namespaces", &namespaces)
            .finish()
    }
}

impl CacheLifecycleRegistry {
    /// Creates an empty [`CacheLifecycleRegistry`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers `cache` under its namespace.
    ///
    /// Duplicate namespaces are rejected cleanly (returning `false` with a warning) so two caches
    /// can never silently overwrite each other's persisted rows on shutdown flush.
    pub fn register(&self, cache: Arc<dyn ManagedTtlCache>) -> bool {
        let ns = cache.namespace();
        let mut guard = self.caches.write().unwrap_or_else(PoisonError::into_inner);
        if guard.iter().any(|existing| existing.namespace() == ns) {
            warn!(
                namespace = %ns,
                "ignoring duplicate persistent TTL cache registration"
            );
            return false;
        }
        guard.push(cache);
        true
    }

    /// Registers `cache`, replacing any cache already registered under the same namespace (used
    /// when an engine is rebuilt with a new cache instance). Returns `true` if one was replaced.
    pub fn register_or_replace(&self, cache: Arc<dyn ManagedTtlCache>) -> bool {
        let ns = cache.namespace().to_string();
        let mut guard = self.caches.write().unwrap_or_else(PoisonError::into_inner);
        if let Some(slot) = guard.iter_mut().find(|existing| existing.namespace() == ns) {
            *slot = cache;
            return true;
        }
        guard.push(cache);
        false
    }

    /// Returns the number of registered caches.
    #[must_use]
    pub fn len(&self) -> usize {
        let guard = self.caches.read().unwrap_or_else(PoisonError::into_inner);
        guard.len()
    }

    /// Returns `true` when no caches are registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn snapshot_caches(&self) -> Vec<Arc<dyn ManagedTtlCache>> {
        let guard = self.caches.read().unwrap_or_else(PoisonError::into_inner);
        guard.clone()
    }

    /// Warms every registered cache from its backing store during Hub startup.
    ///
    /// Runs fail-open per cache: if one cache encounters a storage error, the failure is logged
    /// and remaining caches still warm normally without blocking Hub boot.
    pub async fn warm_all(&self) -> Vec<CacheReloadReport> {
        let caches = self.snapshot_caches();
        let mut reports = Vec::with_capacity(caches.len());
        for cache in caches {
            match cache.warm_from_store().await {
                Ok(report) => {
                    info!(
                        namespace = %report.namespace,
                        reloaded = report.reloaded,
                        pruned_expired = report.pruned_expired,
                        discarded_schema_mismatch = report.discarded_schema_mismatch,
                        discarded_corrupt = report.discarded_corrupt,
                        duration_ms = report.duration_ms,
                        "warmed persistent TTL cache from store"
                    );
                    reports.push(report);
                }
                Err(err) => {
                    warn!(
                        namespace = %cache.namespace(),
                        error = %err,
                        "failed to warm persistent TTL cache from store; continuing with cold cache"
                    );
                }
            }
        }
        reports
    }

    /// Flushes every registered cache atomically to its backing store during graceful shutdown.
    ///
    /// Failures are isolated and logged per cache so remaining namespaces still flush cleanly.
    pub async fn flush_all(&self) -> Vec<CacheFlushReport> {
        let caches = self.snapshot_caches();
        let mut reports = Vec::with_capacity(caches.len());
        for cache in caches {
            match cache.flush_to_store().await {
                Ok(report) => {
                    info!(
                        namespace = %report.namespace,
                        saved = report.saved,
                        pruned_expired = report.pruned_expired,
                        duration_ms = report.duration_ms,
                        "flushed persistent TTL cache to store"
                    );
                    reports.push(report);
                }
                Err(err) => {
                    warn!(
                        namespace = %cache.namespace(),
                        error = %err,
                        "failed to flush persistent TTL cache to store"
                    );
                }
            }
        }
        reports
    }

    /// Sweeps expired RAM entries across every registered cache, returning the total evicted count.
    pub fn sweep_all(&self) -> usize {
        self.snapshot_caches()
            .into_iter()
            .map(|cache| cache.sweep_expired())
            .sum()
    }

    /// Invalidates `project_slug` across every registered cache's RAM partitions.
    pub fn invalidate_project_all(&self, project_slug: &str) {
        for cache in self.snapshot_caches() {
            cache.invalidate_project(project_slug);
        }
    }

    /// Collects point-in-time [`CacheStats`] for every registered cache in deterministic
    /// namespace order.
    #[must_use]
    pub fn all_stats(&self) -> Vec<CacheStats> {
        let mut stats: Vec<CacheStats> = self
            .snapshot_caches()
            .into_iter()
            .map(|cache| cache.stats())
            .collect();
        stats.sort_by(|a, b| a.namespace.cmp(&b.namespace));
        stats
    }
}

/// Periodic background worker sweeping expired RAM entries across all registered caches until
/// `shutdown_rx` signals exit.
pub async fn run_cache_sweeper(
    registry: Arc<CacheLifecycleRegistry>,
    mut shutdown_rx: watch::Receiver<bool>,
    sweep_interval: Duration,
) {
    let interval = sweep_interval.max(MIN_SWEEP_INTERVAL);
    let mut ticker = tokio::time::interval_at(tokio::time::Instant::now() + interval, interval);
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
                let evicted = registry.sweep_all();
                if evicted > 0 {
                    debug!(evicted, "swept expired TTL cache entries from RAM");
                }
            }
        }
    }
}
