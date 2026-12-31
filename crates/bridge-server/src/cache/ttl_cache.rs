//! Generic project-partitioned persistent TTL RAM cache (`PersistentTtlCache<V>`) and
//! object-safe lifecycle trait (`ManagedTtlCache`).
//!
//! All time reads flow through [`bridge_core::Clock`] and all disk operations flow through
//! [`bridge_core::CachePersistenceStore`], keeping hot-path reads lock-minimal and every
//! expiration, eviction, flush, and startup reload deterministically testable without sleeps.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, PoisonError, RwLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use bridge_core::{
    BridgeResult, CacheFlushReport, CachePersistenceStore, CacheReloadReport, CacheStats, Clock,
    MAX_CACHE_ENTRY_BYTES, MAX_CACHE_KEY_CHARS, PersistedCacheEntry, validate_cache_entry,
    validate_cache_project_slug,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use tracing::warn;

/// Configuration for a single [`PersistentTtlCache`] namespace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TtlCacheConfig {
    /// Logical cache namespace (e.g. `"memory.query_embeddings"`).
    pub namespace: String,
    /// Payload schema version; persisted rows with a different version are discarded on reload.
    pub schema_version: u32,
    /// Default time-to-live applied when callers do not supply a `ttl_override`.
    pub default_ttl: Duration,
    /// Maximum live entries allowed in any single `project_slug` partition.
    pub max_entries_per_project: usize,
    /// Maximum total live entries across all projects in this namespace.
    pub max_total_entries: usize,
    /// Maximum serialized payload size in bytes per entry (capped to [`MAX_CACHE_ENTRY_BYTES`]).
    pub max_entry_bytes: usize,
}

impl TtlCacheConfig {
    /// Returns the effective per-entry byte limit clamped to [`MAX_CACHE_ENTRY_BYTES`].
    #[must_use]
    pub fn effective_max_entry_bytes(&self) -> usize {
        self.max_entry_bytes.min(MAX_CACHE_ENTRY_BYTES)
    }
}

/// Monotonic invalidation token captured before an async load (`begin_load`) and verified on
/// commit (`commit_loaded`) so concurrent project or global invalidations never allow stale
/// in-flight computations to overwrite fresh cache state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheEpochToken {
    project_slug: String,
    global_epoch: u64,
    project_epoch: u64,
}

impl CacheEpochToken {
    /// Returns the project partition slug this token was minted for.
    #[must_use]
    pub fn project_slug(&self) -> &str {
        &self.project_slug
    }

    /// Returns the global invalidation epoch captured when the load began.
    #[must_use]
    pub const fn global_epoch(&self) -> u64 {
        self.global_epoch
    }

    /// Returns the project-local invalidation epoch captured when the load began.
    #[must_use]
    pub const fn project_epoch(&self) -> u64 {
        self.project_epoch
    }
}

/// Object-safe lifecycle contract allowing heterogeneous [`PersistentTtlCache<V>`] instances to be
/// managed uniformly by [`crate::cache::CacheLifecycleRegistry`].
#[async_trait]
pub trait ManagedTtlCache: Send + Sync {
    /// Logical namespace managed by this cache.
    fn namespace(&self) -> &str;

    /// Prunes expired/stale-schema rows and warms RAM from the backing persistence store.
    ///
    /// # Errors
    /// Returns any storage or validation error reported by [`CachePersistenceStore`].
    async fn warm_from_store(&self) -> BridgeResult<CacheReloadReport>;

    /// Sweeps expired RAM entries and flushes all remaining live entries atomically to persistence.
    ///
    /// # Errors
    /// Returns any storage or validation error reported by [`CachePersistenceStore`].
    async fn flush_to_store(&self) -> BridgeResult<CacheFlushReport>;

    /// Removes all expired entries currently held in RAM and prunes empty project partitions.
    fn sweep_expired(&self) -> usize;

    /// Clears all RAM entries for `project_slug` and advances its invalidation epoch.
    fn invalidate_project(&self, project_slug: &str);

    /// Returns a point-in-time observability snapshot for this cache.
    fn stats(&self) -> CacheStats;
}

#[derive(Debug, Clone)]
struct CacheEntry<V> {
    entry_id: u64,
    value: V,
    estimated_bytes: usize,
    created_at_ms: i64,
    expires_at_ms: i64,
    last_accessed_at_ms: i64,
    access_seq: u64,
}

struct ProjectPartition<V> {
    entries: HashMap<String, CacheEntry<V>>,
    /// Ordered by `(last_accessed_at_ms, access_seq)` ascending so `first_key_value()` is always
    /// the deterministic LRU victim even when the injected clock has not advanced.
    lru_order: BTreeMap<(i64, u64), String>,
    /// Ordered by `(expires_at_ms, entry_id)` ascending for O(log N) expiry eviction.
    expiry_order: BTreeMap<(i64, u64), String>,
}

impl<V> Default for ProjectPartition<V> {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
            lru_order: BTreeMap::new(),
            expiry_order: BTreeMap::new(),
        }
    }
}

struct CacheState<V> {
    partitions: HashMap<String, ProjectPartition<V>>,
    global_lru: BTreeMap<(i64, u64), (String, String)>,
    global_expiry: BTreeMap<(i64, u64), (String, String)>,
    next_entry_id: u64,
    next_access_seq: u64,
    total_entries: usize,
    total_estimated_bytes: usize,
    global_epoch: u64,
    project_epochs: HashMap<String, u64>,
    hits: u64,
    misses: u64,
    evictions: u64,
    expired_evictions: u64,
    reloaded_on_startup: usize,
    pruned_on_startup: usize,
    flushed_on_shutdown: usize,
    last_reload_ms: Option<u64>,
    last_flush_ms: Option<u64>,
}

impl<V> Default for CacheState<V> {
    fn default() -> Self {
        Self {
            partitions: HashMap::new(),
            global_lru: BTreeMap::new(),
            global_expiry: BTreeMap::new(),
            next_entry_id: 0,
            next_access_seq: 0,
            total_entries: 0,
            total_estimated_bytes: 0,
            global_epoch: 0,
            project_epochs: HashMap::new(),
            hits: 0,
            misses: 0,
            evictions: 0,
            expired_evictions: 0,
            reloaded_on_startup: 0,
            pruned_on_startup: 0,
            flushed_on_shutdown: 0,
            last_reload_ms: None,
            last_flush_ms: None,
        }
    }
}

const fn is_expired(expires_at_ms: i64, now_ms: i64) -> bool {
    expires_at_ms <= now_ms
}

fn is_valid_cache_key(key: &str) -> bool {
    !key.trim().is_empty()
        && !key.chars().any(char::is_control)
        && key.chars().count() <= MAX_CACHE_KEY_CHARS
}

struct PreparedEntry<V> {
    key: String,
    value: V,
    estimated_bytes: usize,
    created_at_ms: i64,
    expires_at_ms: i64,
    last_accessed_at_ms: i64,
}

impl<V> CacheState<V> {
    const fn next_entry_id(&mut self) -> u64 {
        self.next_entry_id = self.next_entry_id.wrapping_add(1);
        self.next_entry_id
    }

    const fn next_access_seq(&mut self) -> u64 {
        self.next_access_seq = self.next_access_seq.wrapping_add(1);
        self.next_access_seq
    }

    fn project_epoch(&self, project_slug: &str) -> u64 {
        self.project_epochs.get(project_slug).copied().unwrap_or(0)
    }

    fn remove_entry(&mut self, project_slug: &str, key: &str) -> Option<CacheEntry<V>> {
        let (removed, partition_empty) = {
            let partition = self.partitions.get_mut(project_slug)?;
            let entry = partition.entries.remove(key)?;
            partition
                .lru_order
                .remove(&(entry.last_accessed_at_ms, entry.access_seq));
            partition
                .expiry_order
                .remove(&(entry.expires_at_ms, entry.entry_id));
            let empty = partition.entries.is_empty();
            (entry, empty)
        };
        if partition_empty {
            self.partitions.remove(project_slug);
        }
        self.global_lru
            .remove(&(removed.last_accessed_at_ms, removed.access_seq));
        self.global_expiry
            .remove(&(removed.expires_at_ms, removed.entry_id));
        self.total_entries = self.total_entries.saturating_sub(1);
        self.total_estimated_bytes = self
            .total_estimated_bytes
            .saturating_sub(removed.estimated_bytes);
        Some(removed)
    }

    fn sweep_expired(&mut self, now_ms: i64) -> usize {
        let mut swept = 0_usize;
        while let Some((&(expires_at_ms, _), _)) = self.global_expiry.first_key_value() {
            if !is_expired(expires_at_ms, now_ms) {
                break;
            }
            let Some((_, (project_slug, key))) = self.global_expiry.pop_first() else {
                break;
            };
            if self.remove_entry(&project_slug, &key).is_some() {
                self.expired_evictions = self.expired_evictions.saturating_add(1);
                swept += 1;
            }
        }
        swept
    }

    fn evict_one_from_project(&mut self, project_slug: &str, now_ms: i64) -> bool {
        let victim = {
            let Some(partition) = self.partitions.get(project_slug) else {
                return false;
            };
            if let Some((&(exp_ms, _), key)) = partition.expiry_order.first_key_value()
                && is_expired(exp_ms, now_ms)
            {
                Some((key.clone(), true))
            } else {
                partition
                    .lru_order
                    .first_key_value()
                    .map(|(_, key)| (key.clone(), false))
            }
        };
        let Some((victim_key, was_expired_hint)) = victim else {
            return false;
        };
        if let Some(removed) = self.remove_entry(project_slug, &victim_key) {
            if was_expired_hint || is_expired(removed.expires_at_ms, now_ms) {
                self.expired_evictions = self.expired_evictions.saturating_add(1);
            } else {
                self.evictions = self.evictions.saturating_add(1);
            }
            return true;
        }
        false
    }

    fn evict_one_global(&mut self, now_ms: i64) -> bool {
        let victim = if let Some((&(exp_ms, _), (slug, key))) = self.global_expiry.first_key_value()
            && is_expired(exp_ms, now_ms)
        {
            Some((slug.clone(), key.clone(), true))
        } else {
            self.global_lru
                .first_key_value()
                .map(|(_, (slug, key))| (slug.clone(), key.clone(), false))
        };
        let Some((slug, key, was_expired_hint)) = victim else {
            return false;
        };
        if let Some(removed) = self.remove_entry(&slug, &key) {
            if was_expired_hint || is_expired(removed.expires_at_ms, now_ms) {
                self.expired_evictions = self.expired_evictions.saturating_add(1);
            } else {
                self.evictions = self.evictions.saturating_add(1);
            }
            return true;
        }
        false
    }

    fn insert_raw_entry(&mut self, project_slug: &str, item: PreparedEntry<V>) {
        let entry_id = self.next_entry_id();
        let access_seq = self.next_access_seq();
        let PreparedEntry {
            key,
            value,
            estimated_bytes,
            created_at_ms,
            expires_at_ms,
            last_accessed_at_ms,
        } = item;
        let entry = CacheEntry {
            entry_id,
            value,
            estimated_bytes,
            created_at_ms,
            expires_at_ms,
            last_accessed_at_ms,
            access_seq,
        };
        let partition = self.partitions.entry(project_slug.to_string()).or_default();
        partition
            .lru_order
            .insert((last_accessed_at_ms, access_seq), key.clone());
        partition
            .expiry_order
            .insert((expires_at_ms, entry_id), key.clone());
        partition.entries.insert(key.clone(), entry);
        self.global_lru.insert(
            (last_accessed_at_ms, access_seq),
            (project_slug.to_string(), key.clone()),
        );
        self.global_expiry
            .insert((expires_at_ms, entry_id), (project_slug.to_string(), key));
        self.total_entries = self.total_entries.saturating_add(1);
        self.total_estimated_bytes = self.total_estimated_bytes.saturating_add(estimated_bytes);
    }

    fn insert_with_caps(
        &mut self,
        config: &TtlCacheConfig,
        project_slug: &str,
        item: PreparedEntry<V>,
        now_ms: i64,
    ) -> bool {
        if config.max_entries_per_project == 0 || config.max_total_entries == 0 {
            return false;
        }
        if let Some(old) = self.remove_entry(project_slug, &item.key)
            && is_expired(old.expires_at_ms, now_ms)
        {
            self.expired_evictions = self.expired_evictions.saturating_add(1);
        }
        while self
            .partitions
            .get(project_slug)
            .is_some_and(|p| p.entries.len() >= config.max_entries_per_project)
        {
            if !self.evict_one_from_project(project_slug, now_ms) {
                break;
            }
        }
        while self.total_entries >= config.max_total_entries {
            if !self.evict_one_global(now_ms) {
                break;
            }
        }
        self.insert_raw_entry(project_slug, item);
        true
    }
}

/// Generic, strictly project-partitioned persistent TTL RAM cache.
///
/// Entries live in RAM with deterministic `(last_accessed_at_ms, access_seq)` LRU eviction and
/// per-entry `expires_at_ms` expiration, flushed atomically to [`CachePersistenceStore`] on
/// graceful shutdown and reloaded on Hub startup.
pub struct PersistentTtlCache<V> {
    config: TtlCacheConfig,
    clock: Arc<dyn Clock>,
    persistence: Arc<dyn CachePersistenceStore>,
    state: RwLock<CacheState<V>>,
}

impl<V> std::fmt::Debug for PersistentTtlCache<V> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PersistentTtlCache")
            .field("namespace", &self.config.namespace)
            .field("schema_version", &self.config.schema_version)
            .field("default_ttl", &self.config.default_ttl)
            .field(
                "max_entries_per_project",
                &self.config.max_entries_per_project,
            )
            .field("max_total_entries", &self.config.max_total_entries)
            .field("max_entry_bytes", &self.config.max_entry_bytes)
            .finish_non_exhaustive()
    }
}

impl<V> PersistentTtlCache<V>
where
    V: Serialize + DeserializeOwned + Clone + Send + Sync + 'static,
{
    /// Creates a new [`PersistentTtlCache`] with dependency-injected [`Clock`] and
    /// [`CachePersistenceStore`]. `config.max_entry_bytes` is clamped to [`MAX_CACHE_ENTRY_BYTES`].
    #[must_use]
    pub fn new(
        mut config: TtlCacheConfig,
        clock: Arc<dyn Clock>,
        persistence: Arc<dyn CachePersistenceStore>,
    ) -> Self {
        config.max_entry_bytes = config.effective_max_entry_bytes();
        Self {
            config,
            clock,
            persistence,
            state: RwLock::new(CacheState::default()),
        }
    }

    /// Returns this cache's normalized configuration.
    #[must_use]
    pub const fn config(&self) -> &TtlCacheConfig {
        &self.config
    }

    /// Returns this cache's logical namespace.
    #[must_use]
    pub fn namespace(&self) -> &str {
        &self.config.namespace
    }

    /// Returns the number of entries currently stored in RAM across all projects.
    #[must_use]
    pub fn len(&self) -> usize {
        let guard = self.state.read().unwrap_or_else(PoisonError::into_inner);
        guard.total_entries
    }

    /// Returns `true` when no entries are currently stored in RAM.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Captures the current global and project invalidation epochs before starting an async
    /// computation whose result will be stored via [`Self::commit_loaded`].
    #[must_use]
    pub fn begin_load(&self, project_slug: &str) -> CacheEpochToken {
        let guard = self.state.read().unwrap_or_else(PoisonError::into_inner);
        CacheEpochToken {
            project_slug: project_slug.to_string(),
            global_epoch: guard.global_epoch,
            project_epoch: guard.project_epoch(project_slug),
        }
    }

    /// Looks up `(project_slug, key)` in RAM, lazily evicting it if expired and updating its LRU
    /// recency metadata (`last_accessed_at_ms` + monotonic `access_seq`) on hit.
    pub fn get(&self, project_slug: &str, key: &str) -> Option<V> {
        let now_ms = self.clock.now_epoch_ms();
        let mut guard = self.state.write().unwrap_or_else(PoisonError::into_inner);

        let expired = {
            let Some(partition) = guard.partitions.get(project_slug) else {
                guard.misses = guard.misses.saturating_add(1);
                return None;
            };
            let Some(entry) = partition.entries.get(key) else {
                guard.misses = guard.misses.saturating_add(1);
                return None;
            };
            is_expired(entry.expires_at_ms, now_ms)
        };

        if expired {
            let _ = guard.remove_entry(project_slug, key);
            guard.expired_evictions = guard.expired_evictions.saturating_add(1);
            guard.misses = guard.misses.saturating_add(1);
            return None;
        }

        let new_seq = guard.next_access_seq();
        let (old_ts, old_seq, cloned_value) = {
            let Some(partition) = guard.partitions.get_mut(project_slug) else {
                guard.misses = guard.misses.saturating_add(1);
                return None;
            };
            let Some(entry) = partition.entries.get_mut(key) else {
                guard.misses = guard.misses.saturating_add(1);
                return None;
            };
            let old_ts = entry.last_accessed_at_ms;
            let old_seq = entry.access_seq;
            entry.last_accessed_at_ms = now_ms;
            entry.access_seq = new_seq;
            let val = entry.value.clone();
            let reused_key = partition
                .lru_order
                .remove(&(old_ts, old_seq))
                .unwrap_or_else(|| key.to_string());
            partition.lru_order.insert((now_ms, new_seq), reused_key);
            (old_ts, old_seq, val)
        };

        let reused_global = guard
            .global_lru
            .remove(&(old_ts, old_seq))
            .unwrap_or_else(|| (project_slug.to_string(), key.to_string()));
        guard.global_lru.insert((now_ms, new_seq), reused_global);
        guard.hits = guard.hits.saturating_add(1);
        Some(cloned_value)
    }

    fn prepare_insert_payload(
        &self,
        project_slug: &str,
        key: &str,
        value: &V,
        ttl_override: Option<Duration>,
    ) -> Option<(usize, i64, i64)> {
        if self.config.max_entries_per_project == 0 || self.config.max_total_entries == 0 {
            return None;
        }
        if validate_cache_project_slug(project_slug).is_err() || !is_valid_cache_key(key) {
            return None;
        }
        let ttl = ttl_override.unwrap_or(self.config.default_ttl);
        let ttl_ms = i64::try_from(ttl.as_millis()).unwrap_or(i64::MAX);
        if ttl_ms <= 0 {
            return None;
        }
        let serialized = serde_json::to_vec(value).ok()?;
        if serialized.len() > self.config.max_entry_bytes {
            return None;
        }
        let now_ms = self.clock.now_epoch_ms();
        let expires_at_ms = now_ms.saturating_add(ttl_ms);
        if expires_at_ms <= 0 || expires_at_ms <= now_ms {
            return None;
        }
        Some((serialized.len(), now_ms, expires_at_ms))
    }

    /// Inserts or replaces `(project_slug, key)` in RAM, enforcing per-project and global LRU
    /// capacities. Returns `false` if the serialized payload exceeds `max_entry_bytes`, the
    /// effective TTL is zero, capacity is zero, or `project_slug`/`key` fails validation.
    pub fn insert(
        &self,
        project_slug: &str,
        key: String,
        value: V,
        ttl_override: Option<Duration>,
    ) -> bool {
        let Some((estimated_bytes, now_ms, expires_at_ms)) =
            self.prepare_insert_payload(project_slug, &key, &value, ttl_override)
        else {
            return false;
        };
        let item = PreparedEntry {
            key,
            value,
            estimated_bytes,
            created_at_ms: now_ms,
            expires_at_ms,
            last_accessed_at_ms: now_ms,
        };
        let mut guard = self.state.write().unwrap_or_else(PoisonError::into_inner);
        guard.insert_with_caps(&self.config, project_slug, item, now_ms)
    }

    /// Commits a value computed after [`Self::begin_load`] only if neither the global epoch nor
    /// `project_slug`'s invalidation epoch has advanced since `token` was issued.
    ///
    /// Returns `false` when the token is stale, targets a different project, or the entry cannot
    /// be inserted (oversized payload, zero TTL, invalid key).
    pub fn commit_loaded(
        &self,
        token: &CacheEpochToken,
        project_slug: &str,
        key: String,
        value: V,
        ttl_override: Option<Duration>,
    ) -> bool {
        if token.project_slug != project_slug {
            return false;
        }
        let Some((estimated_bytes, now_ms, expires_at_ms)) =
            self.prepare_insert_payload(project_slug, &key, &value, ttl_override)
        else {
            return false;
        };
        let item = PreparedEntry {
            key,
            value,
            estimated_bytes,
            created_at_ms: now_ms,
            expires_at_ms,
            last_accessed_at_ms: now_ms,
        };
        let mut guard = self.state.write().unwrap_or_else(PoisonError::into_inner);
        if guard.global_epoch != token.global_epoch
            || guard.project_epoch(project_slug) != token.project_epoch
        {
            return false;
        }
        guard.insert_with_caps(&self.config, project_slug, item, now_ms)
    }

    /// Removes `(project_slug, key)` from RAM, returning `true` if an entry was present.
    pub fn remove(&self, project_slug: &str, key: &str) -> bool {
        let mut guard = self.state.write().unwrap_or_else(PoisonError::into_inner);
        guard.remove_entry(project_slug, key).is_some()
    }

    /// Removes every entry in `project_slug` whose key starts with `key_prefix` from RAM,
    /// returning the number of removed entries without disturbing sibling keys in the partition.
    pub fn remove_by_prefix(&self, project_slug: &str, key_prefix: &str) -> usize {
        let mut guard = self.state.write().unwrap_or_else(PoisonError::into_inner);
        let matching_keys: Vec<String> =
            guard
                .partitions
                .get(project_slug)
                .map_or_default(|partition| {
                    partition
                        .entries
                        .keys()
                        .filter(|k| k.starts_with(key_prefix))
                        .cloned()
                        .collect()
                });
        let mut removed = 0_usize;
        for key in matching_keys {
            if guard.remove_entry(project_slug, &key).is_some() {
                removed += 1;
            }
        }
        removed
    }

    /// Clears `project_slug`'s RAM partition and advances its invalidation epoch so in-flight
    /// loads started before this call cannot commit stale values.
    pub fn invalidate_project(&self, project_slug: &str) {
        let mut guard = self.state.write().unwrap_or_else(PoisonError::into_inner);
        let epoch = guard
            .project_epochs
            .entry(project_slug.to_string())
            .or_insert(0);
        *epoch = epoch.wrapping_add(1);
        if let Some(partition) = guard.partitions.remove(project_slug) {
            for entry in partition.entries.into_values() {
                guard
                    .global_lru
                    .remove(&(entry.last_accessed_at_ms, entry.access_seq));
                guard
                    .global_expiry
                    .remove(&(entry.expires_at_ms, entry.entry_id));
                guard.total_entries = guard.total_entries.saturating_sub(1);
                guard.total_estimated_bytes = guard
                    .total_estimated_bytes
                    .saturating_sub(entry.estimated_bytes);
            }
        }
    }

    /// Clears `project_slug`'s RAM partition, advances its invalidation epoch, and deletes its
    /// persisted rows for this namespace from [`CachePersistenceStore`].
    ///
    /// # Errors
    /// Returns [`bridge_core::BridgeError::InvalidInput`] if `project_slug` or this cache's
    /// namespace is invalid, or [`bridge_core::BridgeError::Storage`] on persistence failure.
    pub async fn invalidate_project_persisted(&self, project_slug: &str) -> BridgeResult<usize> {
        self.invalidate_project(project_slug);
        self.persistence
            .invalidate_project(&self.config.namespace, project_slug)
            .await
    }

    /// Clears every project partition in RAM and advances the global invalidation epoch.
    pub fn invalidate_all(&self) {
        let mut guard = self.state.write().unwrap_or_else(PoisonError::into_inner);
        guard.global_epoch = guard.global_epoch.wrapping_add(1);
        guard.partitions.clear();
        guard.global_lru.clear();
        guard.global_expiry.clear();
        guard.total_entries = 0;
        guard.total_estimated_bytes = 0;
    }

    /// Evicts all expired RAM entries against `clock.now_epoch_ms()` and prunes empty partitions.
    pub fn sweep_expired(&self) -> usize {
        let now_ms = self.clock.now_epoch_ms();
        let mut guard = self.state.write().unwrap_or_else(PoisonError::into_inner);
        guard.sweep_expired(now_ms)
    }

    /// Returns a point-in-time [`CacheStats`] snapshot.
    #[must_use]
    pub fn stats(&self) -> CacheStats {
        let guard = self.state.read().unwrap_or_else(PoisonError::into_inner);
        CacheStats {
            namespace: self.config.namespace.clone(),
            schema_version: self.config.schema_version,
            live_entries: guard.total_entries,
            estimated_bytes: guard.total_estimated_bytes,
            hits: guard.hits,
            misses: guard.misses,
            evictions: guard.evictions,
            expired_evictions: guard.expired_evictions,
            reloaded_on_startup: guard.reloaded_on_startup,
            pruned_on_startup: guard.pruned_on_startup,
            flushed_on_shutdown: guard.flushed_on_shutdown,
            last_reload_ms: guard.last_reload_ms,
            last_flush_ms: guard.last_flush_ms,
        }
    }

    fn decode_persisted_entries(
        &self,
        rows: Vec<PersistedCacheEntry>,
    ) -> (Vec<(PersistedCacheEntry, V)>, usize) {
        let mut discarded_corrupt = 0_usize;
        let mut decoded = Vec::with_capacity(rows.len());
        for row in rows {
            if row.payload_bytes.len() > self.config.max_entry_bytes
                || validate_cache_project_slug(&row.project_slug).is_err()
                || !is_valid_cache_key(&row.cache_key)
            {
                discarded_corrupt += 1;
                continue;
            }
            match serde_json::from_slice::<V>(&row.payload_bytes) {
                Ok(value) => decoded.push((row, value)),
                Err(err) => {
                    warn!(
                        namespace = %self.config.namespace,
                        project = %row.project_slug,
                        error = %err,
                        "discarding corrupt persisted cache entry during startup warm-up"
                    );
                    discarded_corrupt += 1;
                }
            }
        }
        (decoded, discarded_corrupt)
    }

    fn apply_reloaded_entries(
        &self,
        guard: &mut CacheState<V>,
        decoded: Vec<(PersistedCacheEntry, V)>,
        start_global_epoch: u64,
        start_project_epochs: &HashMap<String, u64>,
        current_now_ms: i64,
    ) -> usize {
        if guard.global_epoch != start_global_epoch
            || self.config.max_entries_per_project == 0
            || self.config.max_total_entries == 0
        {
            return 0;
        }
        let mut per_project_counts: HashMap<String, usize> = guard
            .partitions
            .iter()
            .map(|(slug, partition)| (slug.clone(), partition.entries.len()))
            .collect();
        let mut projected_total = guard.total_entries;

        // `decoded` arrives in most-recently-accessed order; select up to capacity caps first,
        // then insert in reverse so hotter entries receive higher `access_seq` tie-breakers.
        let mut accepted: Vec<(PersistedCacheEntry, V)> = Vec::new();
        for (entry, value) in decoded {
            let start_proj_epoch = start_project_epochs
                .get(&entry.project_slug)
                .copied()
                .unwrap_or(0);
            if guard.project_epoch(&entry.project_slug) != start_proj_epoch
                || is_expired(entry.expires_at_ms, current_now_ms)
            {
                continue;
            }
            if guard
                .partitions
                .get(&entry.project_slug)
                .is_some_and(|p| p.entries.contains_key(&entry.cache_key))
            {
                // Never clobber a fresher live entry inserted after startup.
                continue;
            }
            let proj_count = per_project_counts
                .get(&entry.project_slug)
                .copied()
                .unwrap_or(0);
            if proj_count >= self.config.max_entries_per_project
                || projected_total >= self.config.max_total_entries
            {
                continue;
            }
            per_project_counts.insert(entry.project_slug.clone(), proj_count + 1);
            projected_total += 1;
            accepted.push((entry, value));
        }

        let reloaded = accepted.len();
        for (entry, value) in accepted.into_iter().rev() {
            let estimated_bytes = entry.payload_bytes.len();
            guard.insert_raw_entry(
                &entry.project_slug,
                PreparedEntry {
                    key: entry.cache_key,
                    value,
                    estimated_bytes,
                    created_at_ms: entry.created_at_ms,
                    expires_at_ms: entry.expires_at_ms,
                    last_accessed_at_ms: entry.last_accessed_at_ms,
                },
            );
        }
        reloaded
    }

    /// Prunes expired and schema-mismatched rows from persistence and reloads live entries into
    /// RAM respecting capacity caps, without failing on corrupt blobs or clobbering fresher
    /// entries inserted concurrently after startup.
    ///
    /// # Errors
    /// Returns any storage or validation error from [`CachePersistenceStore`].
    pub async fn warm_from_store(&self) -> BridgeResult<CacheReloadReport> {
        let started = Instant::now();
        let now_ms = self.clock.now_epoch_ms();

        let (start_global_epoch, start_project_epochs) = {
            let guard = self.state.read().unwrap_or_else(PoisonError::into_inner);
            (guard.global_epoch, guard.project_epochs.clone())
        };

        let pruned_expired = self.persistence.prune_expired(now_ms).await?;
        let discarded_schema_mismatch = self
            .persistence
            .count_schema_mismatches(&self.config.namespace, self.config.schema_version, now_ms)
            .await?;
        let _ = self
            .persistence
            .prune_stale_versions(&self.config.namespace, self.config.schema_version)
            .await?;

        let rows = self
            .persistence
            .load_valid_entries(
                &self.config.namespace,
                self.config.schema_version,
                now_ms,
                self.config.max_total_entries,
            )
            .await?;
        let (decoded, discarded_corrupt) = self.decode_persisted_entries(rows);

        let current_now_ms = self.clock.now_epoch_ms();
        let mut guard = self.state.write().unwrap_or_else(PoisonError::into_inner);
        let _ = guard.sweep_expired(current_now_ms);
        let reloaded = self.apply_reloaded_entries(
            &mut guard,
            decoded,
            start_global_epoch,
            &start_project_epochs,
            current_now_ms,
        );

        let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        guard.reloaded_on_startup = reloaded;
        guard.pruned_on_startup = pruned_expired;
        guard.last_reload_ms = Some(duration_ms);
        drop(guard);

        Ok(CacheReloadReport {
            namespace: self.config.namespace.clone(),
            reloaded,
            pruned_expired,
            discarded_schema_mismatch,
            discarded_corrupt,
            duration_ms,
        })
    }

    /// Sweeps expired RAM entries, serializes all live entries, atomically replaces this
    /// namespace in [`CachePersistenceStore`], and prunes expired persisted rows.
    ///
    /// # Errors
    /// Returns any storage or validation error from [`CachePersistenceStore`].
    pub async fn flush_to_store(&self) -> BridgeResult<CacheFlushReport> {
        let started = Instant::now();
        let now_ms = self.clock.now_epoch_ms();

        let snapshot: Vec<(String, String, V, i64, i64, i64)> = {
            let mut guard = self.state.write().unwrap_or_else(PoisonError::into_inner);
            let _ = guard.sweep_expired(now_ms);
            let mut items = Vec::with_capacity(guard.total_entries);
            for (project_slug, partition) in &guard.partitions {
                for (key, entry) in &partition.entries {
                    if !is_expired(entry.expires_at_ms, now_ms) && entry.expires_at_ms > 0 {
                        items.push((
                            project_slug.clone(),
                            key.clone(),
                            entry.value.clone(),
                            entry.created_at_ms,
                            entry.expires_at_ms,
                            entry.last_accessed_at_ms,
                        ));
                    }
                }
            }
            items
        };

        let mut persisted = Vec::with_capacity(snapshot.len());
        for (project_slug, cache_key, value, created_at_ms, expires_at_ms, last_accessed_at_ms) in
            snapshot
        {
            let payload_bytes = match serde_json::to_vec(&value) {
                Ok(bytes) if bytes.len() <= self.config.max_entry_bytes => bytes,
                Ok(bytes) => {
                    warn!(
                        namespace = %self.config.namespace,
                        project = %project_slug,
                        bytes = bytes.len(),
                        limit = self.config.max_entry_bytes,
                        "skipping oversized cache entry during shutdown flush"
                    );
                    continue;
                }
                Err(err) => {
                    warn!(
                        namespace = %self.config.namespace,
                        project = %project_slug,
                        error = %err,
                        "skipping unserializable cache entry during shutdown flush"
                    );
                    continue;
                }
            };
            let entry = PersistedCacheEntry {
                namespace: self.config.namespace.clone(),
                project_slug,
                cache_key,
                schema_version: self.config.schema_version,
                payload_bytes,
                created_at_ms,
                expires_at_ms,
                last_accessed_at_ms,
            };
            if let Err(err) = validate_cache_entry(&entry) {
                warn!(
                    namespace = %self.config.namespace,
                    error = %err,
                    "skipping invalid cache entry during shutdown flush"
                );
                continue;
            }
            persisted.push(entry);
        }

        let saved = self
            .persistence
            .save_entries(&self.config.namespace, &persisted, true)
            .await?;
        let pruned_expired = self.persistence.prune_expired(now_ms).await?;

        let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        {
            let mut guard = self.state.write().unwrap_or_else(PoisonError::into_inner);
            guard.flushed_on_shutdown = saved;
            guard.last_flush_ms = Some(duration_ms);
        }

        Ok(CacheFlushReport {
            namespace: self.config.namespace.clone(),
            saved,
            pruned_expired,
            duration_ms,
        })
    }
}

#[async_trait]
impl<V> ManagedTtlCache for PersistentTtlCache<V>
where
    V: Serialize + DeserializeOwned + Clone + Send + Sync + 'static,
{
    fn namespace(&self) -> &str {
        Self::namespace(self)
    }

    async fn warm_from_store(&self) -> BridgeResult<CacheReloadReport> {
        Self::warm_from_store(self).await
    }

    async fn flush_to_store(&self) -> BridgeResult<CacheFlushReport> {
        Self::flush_to_store(self).await
    }

    fn sweep_expired(&self) -> usize {
        Self::sweep_expired(self)
    }

    fn invalidate_project(&self, project_slug: &str) {
        Self::invalidate_project(self, project_slug);
    }

    fn stats(&self) -> CacheStats {
        Self::stats(self)
    }
}
