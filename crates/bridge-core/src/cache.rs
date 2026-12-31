//! Deterministic clock abstractions, persistent TTL cache DTOs, validation helpers,
//! and the [`CachePersistenceStore`] trait (plus [`InMemoryCachePersistenceStore`] fake).
//!
//! Downstream crates depend on [`Clock`] and [`CachePersistenceStore`] rather than concrete
//! system time or `SQLite` connections so TTL expiration, graceful shutdown flush, and
//! startup reload can be verified deterministically without sleeps.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicI64, Ordering as AtomicOrdering};
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::error::{BridgeError, BridgeResult};

/// Maximum allowed length (in Unicode scalar values) of a cache namespace.
pub const MAX_CACHE_NAMESPACE_CHARS: usize = 96;

/// Maximum allowed length (in Unicode scalar values) of a cache project partition slug.
pub const MAX_CACHE_PROJECT_SLUG_CHARS: usize = 128;

/// Maximum allowed length (in Unicode scalar values) of a cache key.
pub const MAX_CACHE_KEY_CHARS: usize = 256;

/// Maximum allowed serialized payload size in bytes for a single persisted cache entry (512 `KiB`).
pub const MAX_CACHE_ENTRY_BYTES: usize = 512 * 1024;

/// Deterministic wall-clock source returning Unix epoch milliseconds.
pub trait Clock: Send + Sync {
    /// Returns the current timestamp in Unix epoch milliseconds.
    fn now_epoch_ms(&self) -> i64;
}

impl<T: Clock + ?Sized> Clock for &T {
    fn now_epoch_ms(&self) -> i64 {
        (**self).now_epoch_ms()
    }
}

impl<T: Clock + ?Sized> Clock for Arc<T> {
    fn now_epoch_ms(&self) -> i64 {
        (**self).now_epoch_ms()
    }
}

/// Production [`Clock`] backed by the system UTC clock via [`jiff::Timestamp::now`].
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_epoch_ms(&self) -> i64 {
        Timestamp::now().as_millisecond()
    }
}

/// Controllable deterministic [`Clock`] for hermetic unit and integration tests.
///
/// Always compiled (not gated by `#[cfg(test)]`) so downstream crates can share the same
/// test clock across integration tests without duplicating mocks.
#[derive(Debug)]
pub struct FakeClock {
    now_ms: AtomicI64,
}

impl FakeClock {
    /// Creates a new [`FakeClock`] initialized to `epoch_ms` Unix epoch milliseconds.
    #[must_use]
    pub const fn new(epoch_ms: i64) -> Self {
        Self {
            now_ms: AtomicI64::new(epoch_ms),
        }
    }

    /// Sets the clock to an exact Unix epoch millisecond timestamp.
    pub fn set(&self, epoch_ms: i64) {
        self.now_ms.store(epoch_ms, AtomicOrdering::SeqCst);
    }

    /// Advances (or rewinds, when negative) the clock by `delta_ms` milliseconds using
    /// saturating arithmetic, returning the updated timestamp.
    pub fn advance_ms(&self, delta_ms: i64) -> i64 {
        let mut updated = 0;
        let _ = self
            .now_ms
            .try_update(AtomicOrdering::SeqCst, AtomicOrdering::SeqCst, |current| {
                updated = current.saturating_add(delta_ms);
                Some(updated)
            });
        updated
    }

    /// Advances (or rewinds, when negative) the clock by `secs` seconds using saturating
    /// arithmetic, returning the updated timestamp in milliseconds.
    pub fn advance_secs(&self, secs: i64) -> i64 {
        self.advance_ms(secs.saturating_mul(1_000))
    }

    /// Advances the clock forward by `duration` using saturating millisecond conversion,
    /// returning the updated timestamp in milliseconds.
    pub fn advance(&self, duration: Duration) -> i64 {
        let delta_ms = i64::try_from(duration.as_millis()).unwrap_or(i64::MAX);
        self.advance_ms(delta_ms)
    }
}

impl Clock for FakeClock {
    fn now_epoch_ms(&self) -> i64 {
        self.now_ms.load(AtomicOrdering::SeqCst)
    }
}

/// Single persisted cache entry stored in a [`CachePersistenceStore`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedCacheEntry {
    /// Logical cache namespace (e.g. `"memory:recall_snapshot"` or `"skill:trigger_eval"`).
    pub namespace: String,
    /// Strict project partition key ensuring cross-project isolation.
    pub project_slug: String,
    /// Entry key unique within `(namespace, project_slug)`.
    pub cache_key: String,
    /// Payload schema version; entries with mismatched versions are discarded on reload.
    pub schema_version: u32,
    /// Serialized, secret-redacted payload bytes (bounded by [`MAX_CACHE_ENTRY_BYTES`]).
    pub payload_bytes: Vec<u8>,
    /// Creation timestamp in Unix epoch milliseconds.
    pub created_at_ms: i64,
    /// Expiration timestamp in Unix epoch milliseconds (live while `expires_at_ms > now_epoch_ms`).
    pub expires_at_ms: i64,
    /// Most recent read/write access timestamp in Unix epoch milliseconds.
    pub last_accessed_at_ms: i64,
}

/// Runtime observability metrics snapshot for a persistent TTL cache instance.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheStats {
    /// Logical cache namespace.
    pub namespace: String,
    /// Active payload schema version.
    pub schema_version: u32,
    /// Current number of live entries in RAM.
    pub live_entries: usize,
    /// Estimated total serialized bytes held in RAM.
    pub estimated_bytes: usize,
    /// Cumulative cache hits.
    pub hits: u64,
    /// Cumulative cache misses.
    pub misses: u64,
    /// Cumulative capacity-driven LRU evictions.
    pub evictions: u64,
    /// Cumulative TTL expiration evictions.
    pub expired_evictions: u64,
    /// Entries reloaded from persistence during the last startup warm-up.
    pub reloaded_on_startup: usize,
    /// Expired entries pruned from persistence during the last startup warm-up.
    pub pruned_on_startup: usize,
    /// Entries flushed to persistence during the last shutdown flush.
    pub flushed_on_shutdown: usize,
    /// Duration of the last startup reload in milliseconds, if run.
    pub last_reload_ms: Option<u64>,
    /// Duration of the last shutdown flush in milliseconds, if run.
    pub last_flush_ms: Option<u64>,
}

/// Structured summary returned by startup cache warm-up (`warm_from_store`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheReloadReport {
    /// Logical cache namespace reloaded.
    pub namespace: String,
    /// Number of valid entries loaded into RAM.
    pub reloaded: usize,
    /// Number of expired rows pruned from persistence.
    pub pruned_expired: usize,
    /// Number of live rows discarded due to `schema_version` mismatch.
    pub discarded_schema_mismatch: usize,
    /// Number of rows discarded because payload deserialization failed.
    pub discarded_corrupt: usize,
    /// Elapsed wall-clock duration of the reload in milliseconds.
    pub duration_ms: u64,
}

/// Structured summary returned by graceful shutdown cache flush (`flush_to_store`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheFlushReport {
    /// Logical cache namespace flushed.
    pub namespace: String,
    /// Number of live entries written to persistence.
    pub saved: usize,
    /// Number of expired rows pruned from persistence.
    pub pruned_expired: usize,
    /// Elapsed wall-clock duration of the flush in milliseconds.
    pub duration_ms: u64,
}

/// Validates a cache namespace identifier.
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] if `namespace` is empty, has leading/trailing
/// whitespace, contains control characters, or exceeds [`MAX_CACHE_NAMESPACE_CHARS`].
pub fn validate_cache_namespace(namespace: &str) -> BridgeResult<()> {
    let trimmed = namespace.trim();
    if trimmed.is_empty() {
        return Err(BridgeError::InvalidInput(
            "cache namespace must not be empty".to_string(),
        ));
    }
    if namespace != trimmed {
        return Err(BridgeError::InvalidInput(
            "cache namespace must not have leading or trailing whitespace".to_string(),
        ));
    }
    if namespace.chars().any(char::is_control) {
        return Err(BridgeError::InvalidInput(
            "cache namespace must not contain control characters".to_string(),
        ));
    }
    if namespace.chars().count() > MAX_CACHE_NAMESPACE_CHARS {
        return Err(BridgeError::InvalidInput(format!(
            "cache namespace must be at most {MAX_CACHE_NAMESPACE_CHARS} characters"
        )));
    }
    Ok(())
}

/// Validates a cache project partition slug.
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] if `project_slug` is empty, has leading/trailing
/// whitespace, contains control characters, or exceeds [`MAX_CACHE_PROJECT_SLUG_CHARS`].
pub fn validate_cache_project_slug(project_slug: &str) -> BridgeResult<()> {
    let trimmed = project_slug.trim();
    if trimmed.is_empty() {
        return Err(BridgeError::InvalidInput(
            "cache project_slug must not be empty".to_string(),
        ));
    }
    if project_slug != trimmed {
        return Err(BridgeError::InvalidInput(
            "cache project_slug must not have leading or trailing whitespace".to_string(),
        ));
    }
    if project_slug.chars().any(char::is_control) {
        return Err(BridgeError::InvalidInput(
            "cache project_slug must not contain control characters".to_string(),
        ));
    }
    if project_slug.chars().count() > MAX_CACHE_PROJECT_SLUG_CHARS {
        return Err(BridgeError::InvalidInput(format!(
            "cache project_slug must be at most {MAX_CACHE_PROJECT_SLUG_CHARS} characters"
        )));
    }
    Ok(())
}

/// Validates all field bounds and invariants of a [`PersistedCacheEntry`].
///
/// Rejects empty `namespace`/`project_slug`/`cache_key`, control characters, length overflows
/// beyond [`MAX_CACHE_NAMESPACE_CHARS`]/[`MAX_CACHE_PROJECT_SLUG_CHARS`]/[`MAX_CACHE_KEY_CHARS`],
/// payload sizes above [`MAX_CACHE_ENTRY_BYTES`], and non-positive `expires_at_ms` (`<= 0`).
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] describing the first violated constraint.
pub fn validate_cache_entry(entry: &PersistedCacheEntry) -> BridgeResult<()> {
    validate_cache_namespace(&entry.namespace)?;
    validate_cache_project_slug(&entry.project_slug)?;

    if entry.cache_key.trim().is_empty() {
        return Err(BridgeError::InvalidInput(
            "cache_key must not be empty".to_string(),
        ));
    }
    if entry.cache_key.chars().any(char::is_control) {
        return Err(BridgeError::InvalidInput(
            "cache_key must not contain control characters".to_string(),
        ));
    }
    if entry.cache_key.chars().count() > MAX_CACHE_KEY_CHARS {
        return Err(BridgeError::InvalidInput(format!(
            "cache_key must be at most {MAX_CACHE_KEY_CHARS} characters"
        )));
    }
    if entry.payload_bytes.len() > MAX_CACHE_ENTRY_BYTES {
        return Err(BridgeError::InvalidInput(format!(
            "cache payload size {} exceeds maximum of {MAX_CACHE_ENTRY_BYTES} bytes",
            entry.payload_bytes.len()
        )));
    }
    if entry.expires_at_ms <= 0 {
        return Err(BridgeError::InvalidInput(format!(
            "cache expires_at_ms must be positive, got {}",
            entry.expires_at_ms
        )));
    }
    Ok(())
}

/// Persistence contract backing a persistent TTL RAM cache across Hub restarts.
#[async_trait]
pub trait CachePersistenceStore: Send + Sync {
    /// Loads live entries for `namespace` whose `schema_version` matches and whose
    /// `expires_at_ms > now_epoch_ms`, ordered by `last_accessed_at_ms DESC, created_at_ms DESC`
    /// (with deterministic `(project_slug ASC, cache_key ASC)` tie-breaking) and capped to `limit`.
    ///
    /// # Errors
    /// Returns [`BridgeError::InvalidInput`] if `namespace` is invalid, or [`BridgeError::Storage`]
    /// on persistence read failure.
    async fn load_valid_entries(
        &self,
        namespace: &str,
        schema_version: u32,
        now_epoch_ms: i64,
        limit: usize,
    ) -> BridgeResult<Vec<PersistedCacheEntry>>;

    /// Counts live (`expires_at_ms > now_epoch_ms`) entries in `namespace` whose stored
    /// `schema_version` differs from `schema_version`.
    ///
    /// # Errors
    /// Returns [`BridgeError::InvalidInput`] if `namespace` is invalid, or [`BridgeError::Storage`]
    /// on persistence read failure.
    async fn count_schema_mismatches(
        &self,
        namespace: &str,
        schema_version: u32,
        now_epoch_ms: i64,
    ) -> BridgeResult<usize>;

    /// Deletes all persisted entries in `namespace` whose `schema_version` differs from
    /// `current_schema_version`, returning the number of deleted rows.
    ///
    /// # Errors
    /// Returns [`BridgeError::InvalidInput`] if `namespace` is invalid, or [`BridgeError::Storage`]
    /// on persistence write failure.
    async fn prune_stale_versions(
        &self,
        namespace: &str,
        current_schema_version: u32,
    ) -> BridgeResult<usize>;

    /// Persists `entries` belonging to `namespace`, returning the number of entries written.
    ///
    /// Every entry is validated via [`validate_cache_entry`] and checked to have
    /// `entry.namespace == namespace` before any mutation occurs. When `replace_namespace` is
    /// `true`, all existing rows for `namespace` are atomically replaced inside a single
    /// transaction so evicted or deleted keys cannot resurrect on restart.
    ///
    /// # Errors
    /// Returns [`BridgeError::InvalidInput`] if `namespace` or any entry is invalid or belongs to
    /// another namespace, or [`BridgeError::Storage`] on persistence write failure.
    async fn save_entries(
        &self,
        namespace: &str,
        entries: &[PersistedCacheEntry],
        replace_namespace: bool,
    ) -> BridgeResult<usize>;

    /// Deletes all persisted entries across all namespaces with `expires_at_ms <= now_epoch_ms`,
    /// returning the number of deleted rows.
    ///
    /// # Errors
    /// Returns [`BridgeError::Storage`] on persistence write failure.
    async fn prune_expired(&self, now_epoch_ms: i64) -> BridgeResult<usize>;

    /// Deletes all persisted entries for `(namespace, project_slug)`, returning the number of
    /// deleted rows. Never touches other namespaces or other projects.
    ///
    /// # Errors
    /// Returns [`BridgeError::InvalidInput`] if `namespace` or `project_slug` is invalid, or
    /// [`BridgeError::Storage`] on persistence write failure.
    async fn invalidate_project(&self, namespace: &str, project_slug: &str) -> BridgeResult<usize>;

    /// Deletes all persisted entries for `namespace`, returning the number of deleted rows.
    /// Never touches other namespaces.
    ///
    /// # Errors
    /// Returns [`BridgeError::InvalidInput`] if `namespace` is invalid, or [`BridgeError::Storage`]
    /// on persistence write failure.
    async fn invalidate_namespace(&self, namespace: &str) -> BridgeResult<usize>;
}

#[async_trait]
impl<T: CachePersistenceStore + ?Sized> CachePersistenceStore for Arc<T> {
    async fn load_valid_entries(
        &self,
        namespace: &str,
        schema_version: u32,
        now_epoch_ms: i64,
        limit: usize,
    ) -> BridgeResult<Vec<PersistedCacheEntry>> {
        (**self)
            .load_valid_entries(namespace, schema_version, now_epoch_ms, limit)
            .await
    }

    async fn count_schema_mismatches(
        &self,
        namespace: &str,
        schema_version: u32,
        now_epoch_ms: i64,
    ) -> BridgeResult<usize> {
        (**self)
            .count_schema_mismatches(namespace, schema_version, now_epoch_ms)
            .await
    }

    async fn prune_stale_versions(
        &self,
        namespace: &str,
        current_schema_version: u32,
    ) -> BridgeResult<usize> {
        (**self)
            .prune_stale_versions(namespace, current_schema_version)
            .await
    }

    async fn save_entries(
        &self,
        namespace: &str,
        entries: &[PersistedCacheEntry],
        replace_namespace: bool,
    ) -> BridgeResult<usize> {
        (**self)
            .save_entries(namespace, entries, replace_namespace)
            .await
    }

    async fn prune_expired(&self, now_epoch_ms: i64) -> BridgeResult<usize> {
        (**self).prune_expired(now_epoch_ms).await
    }

    async fn invalidate_project(&self, namespace: &str, project_slug: &str) -> BridgeResult<usize> {
        (**self).invalidate_project(namespace, project_slug).await
    }

    async fn invalidate_namespace(&self, namespace: &str) -> BridgeResult<usize> {
        (**self).invalidate_namespace(namespace).await
    }
}

type CacheKeyTuple = (String, String, String);

/// Thread-safe `RwLock`-backed in-memory [`CachePersistenceStore`] fake for deterministic tests.
///
/// Mirrors the exact validation, ordering, transaction atomicity, and isolation semantics of the
/// `SQLite` implementation.
#[derive(Debug, Default, Clone)]
pub struct InMemoryCachePersistenceStore {
    entries: Arc<RwLock<BTreeMap<CacheKeyTuple, PersistedCacheEntry>>>,
}

impl InMemoryCachePersistenceStore {
    /// Creates an empty [`InMemoryCachePersistenceStore`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns a deterministic snapshot of all stored entries ordered by
    /// `(namespace, project_slug, cache_key)`.
    #[must_use]
    pub fn entries_snapshot(&self) -> Vec<PersistedCacheEntry> {
        let guard = self.entries.read().unwrap_or_else(PoisonError::into_inner);
        guard.values().cloned().collect()
    }

    /// Returns the total number of currently stored entries across all namespaces.
    #[must_use]
    pub fn len(&self) -> usize {
        let guard = self.entries.read().unwrap_or_else(PoisonError::into_inner);
        guard.len()
    }

    /// Returns `true` when no entries are currently stored.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

fn compare_reload_order(a: &PersistedCacheEntry, b: &PersistedCacheEntry) -> Ordering {
    b.last_accessed_at_ms
        .cmp(&a.last_accessed_at_ms)
        .then_with(|| b.created_at_ms.cmp(&a.created_at_ms))
        .then_with(|| a.project_slug.cmp(&b.project_slug))
        .then_with(|| a.cache_key.cmp(&b.cache_key))
}

#[async_trait]
impl CachePersistenceStore for InMemoryCachePersistenceStore {
    async fn load_valid_entries(
        &self,
        namespace: &str,
        schema_version: u32,
        now_epoch_ms: i64,
        limit: usize,
    ) -> BridgeResult<Vec<PersistedCacheEntry>> {
        validate_cache_namespace(namespace)?;
        if limit == 0 {
            return Ok(Vec::new());
        }
        let guard = self.entries.read().map_err(|_| {
            BridgeError::Storage("in-memory cache persistence lock poisoned".to_string())
        })?;
        let mut matched: Vec<PersistedCacheEntry> = guard
            .values()
            .filter(|entry| {
                entry.namespace == namespace
                    && entry.schema_version == schema_version
                    && entry.expires_at_ms > now_epoch_ms
            })
            .cloned()
            .collect();
        matched.sort_by(compare_reload_order);
        matched.truncate(limit);
        Ok(matched)
    }

    async fn count_schema_mismatches(
        &self,
        namespace: &str,
        schema_version: u32,
        now_epoch_ms: i64,
    ) -> BridgeResult<usize> {
        validate_cache_namespace(namespace)?;
        let guard = self.entries.read().map_err(|_| {
            BridgeError::Storage("in-memory cache persistence lock poisoned".to_string())
        })?;
        let count = guard
            .values()
            .filter(|entry| {
                entry.namespace == namespace
                    && entry.schema_version != schema_version
                    && entry.expires_at_ms > now_epoch_ms
            })
            .count();
        Ok(count)
    }

    async fn prune_stale_versions(
        &self,
        namespace: &str,
        current_schema_version: u32,
    ) -> BridgeResult<usize> {
        validate_cache_namespace(namespace)?;
        let mut guard = self.entries.write().map_err(|_| {
            BridgeError::Storage("in-memory cache persistence lock poisoned".to_string())
        })?;
        let before = guard.len();
        guard.retain(|_, entry| {
            !(entry.namespace == namespace && entry.schema_version != current_schema_version)
        });
        Ok(before.saturating_sub(guard.len()))
    }

    async fn save_entries(
        &self,
        namespace: &str,
        entries: &[PersistedCacheEntry],
        replace_namespace: bool,
    ) -> BridgeResult<usize> {
        validate_cache_namespace(namespace)?;
        for entry in entries {
            validate_cache_entry(entry)?;
            if entry.namespace != namespace {
                return Err(BridgeError::InvalidInput(format!(
                    "cache entry namespace '{}' does not match target namespace '{namespace}'",
                    entry.namespace
                )));
            }
        }
        if !replace_namespace && entries.is_empty() {
            return Ok(0);
        }

        let mut guard = self.entries.write().map_err(|_| {
            BridgeError::Storage("in-memory cache persistence lock poisoned".to_string())
        })?;
        if replace_namespace {
            guard.retain(|_, entry| entry.namespace != namespace);
        }
        for entry in entries {
            guard.insert(
                (
                    entry.namespace.clone(),
                    entry.project_slug.clone(),
                    entry.cache_key.clone(),
                ),
                entry.clone(),
            );
        }
        Ok(entries.len())
    }

    async fn prune_expired(&self, now_epoch_ms: i64) -> BridgeResult<usize> {
        let mut guard = self.entries.write().map_err(|_| {
            BridgeError::Storage("in-memory cache persistence lock poisoned".to_string())
        })?;
        let before = guard.len();
        guard.retain(|_, entry| entry.expires_at_ms > now_epoch_ms);
        Ok(before.saturating_sub(guard.len()))
    }

    async fn invalidate_project(&self, namespace: &str, project_slug: &str) -> BridgeResult<usize> {
        validate_cache_namespace(namespace)?;
        validate_cache_project_slug(project_slug)?;
        let mut guard = self.entries.write().map_err(|_| {
            BridgeError::Storage("in-memory cache persistence lock poisoned".to_string())
        })?;
        let before = guard.len();
        guard.retain(|_, entry| {
            !(entry.namespace == namespace && entry.project_slug == project_slug)
        });
        Ok(before.saturating_sub(guard.len()))
    }

    async fn invalidate_namespace(&self, namespace: &str) -> BridgeResult<usize> {
        validate_cache_namespace(namespace)?;
        let mut guard = self.entries.write().map_err(|_| {
            BridgeError::Storage("in-memory cache persistence lock poisoned".to_string())
        })?;
        let before = guard.len();
        guard.retain(|_, entry| entry.namespace != namespace);
        Ok(before.saturating_sub(guard.len()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_entry(
        namespace: &str,
        project_slug: &str,
        cache_key: &str,
        schema_version: u32,
        created_at_ms: i64,
        expires_at_ms: i64,
        last_accessed_at_ms: i64,
    ) -> PersistedCacheEntry {
        PersistedCacheEntry {
            namespace: namespace.to_string(),
            project_slug: project_slug.to_string(),
            cache_key: cache_key.to_string(),
            schema_version,
            payload_bytes: format!("payload:{namespace}:{project_slug}:{cache_key}").into_bytes(),
            created_at_ms,
            expires_at_ms,
            last_accessed_at_ms,
        }
    }

    #[test]
    fn system_clock_returns_sane_positive_epoch_ms() {
        let clock = SystemClock;
        let t1 = clock.now_epoch_ms();
        let t2 = clock.now_epoch_ms();
        // Sanity check: well past 2020-01-01T00:00:00Z in ms.
        assert!(t1 > 1_577_836_800_000, "unexpected epoch ms: {t1}");
        assert!(t2 >= t1 - 60_000);
    }

    #[test]
    fn fake_clock_set_and_advance_operations_are_deterministic_and_saturating() {
        let clock = Arc::new(FakeClock::new(1_700_000_000_000));
        assert_eq!(clock.now_epoch_ms(), 1_700_000_000_000);

        assert_eq!(clock.advance_ms(250), 1_700_000_000_250);
        assert_eq!(clock.now_epoch_ms(), 1_700_000_000_250);

        assert_eq!(clock.advance_secs(10), 1_700_000_010_250);
        assert_eq!(clock.advance(Duration::from_millis(750)), 1_700_000_011_000);

        // Rewind via negative delta works too.
        assert_eq!(clock.advance_ms(-1_000), 1_700_000_010_000);

        // Direct set overrides value.
        clock.set(42);
        assert_eq!(clock.now_epoch_ms(), 42);

        // Saturating arithmetic never wraps or panics on extreme values.
        clock.set(i64::MAX - 10);
        assert_eq!(clock.advance_ms(100), i64::MAX);
        assert_eq!(clock.advance_secs(i64::MAX), i64::MAX);
        assert_eq!(clock.advance(Duration::MAX), i64::MAX);

        clock.set(i64::MIN + 10);
        assert_eq!(clock.advance_ms(-100), i64::MIN);

        // Blanket impl works through Arc<FakeClock> and &FakeClock.
        let as_dyn: Arc<dyn Clock> = clock.clone();
        clock.set(999);
        assert_eq!(as_dyn.now_epoch_ms(), 999);
    }

    #[test]
    fn validate_cache_entry_enforces_all_bounds() {
        let valid = mk_entry("memory:recall", "alpha", "k1", 1, 100, 1_000, 100);
        assert!(validate_cache_entry(&valid).is_ok());

        // Exact boundary limits are accepted.
        let max_valid = PersistedCacheEntry {
            namespace: "n".repeat(MAX_CACHE_NAMESPACE_CHARS),
            project_slug: "p".repeat(MAX_CACHE_PROJECT_SLUG_CHARS),
            cache_key: "k".repeat(MAX_CACHE_KEY_CHARS),
            schema_version: 0,
            payload_bytes: vec![0xAB; MAX_CACHE_ENTRY_BYTES],
            created_at_ms: 0,
            expires_at_ms: 1,
            last_accessed_at_ms: 0,
        };
        assert!(validate_cache_entry(&max_valid).is_ok());

        // Empty / whitespace fields rejected.
        for bad_ns in ["", "   ", " leading", "trailing ", "bad\nns"] {
            let mut e = valid.clone();
            e.namespace = bad_ns.to_string();
            assert!(
                matches!(validate_cache_entry(&e), Err(BridgeError::InvalidInput(_))),
                "expected error for namespace '{bad_ns}'"
            );
        }
        for bad_proj in ["", "   ", " alpha", "alpha ", "bad\0proj"] {
            let mut e = valid.clone();
            e.project_slug = bad_proj.to_string();
            assert!(
                matches!(validate_cache_entry(&e), Err(BridgeError::InvalidInput(_))),
                "expected error for project_slug '{bad_proj}'"
            );
        }
        for bad_key in ["", "   ", "bad\tkey"] {
            let mut e = valid.clone();
            e.cache_key = bad_key.to_string();
            assert!(
                matches!(validate_cache_entry(&e), Err(BridgeError::InvalidInput(_))),
                "expected error for cache_key '{bad_key}'"
            );
        }

        // Length overflows rejected.
        let mut long_ns = valid.clone();
        long_ns.namespace = "n".repeat(MAX_CACHE_NAMESPACE_CHARS + 1);
        assert!(matches!(
            validate_cache_entry(&long_ns),
            Err(BridgeError::InvalidInput(_))
        ));

        let mut long_proj = valid.clone();
        long_proj.project_slug = "p".repeat(MAX_CACHE_PROJECT_SLUG_CHARS + 1);
        assert!(matches!(
            validate_cache_entry(&long_proj),
            Err(BridgeError::InvalidInput(_))
        ));

        let mut long_key = valid.clone();
        long_key.cache_key = "k".repeat(MAX_CACHE_KEY_CHARS + 1);
        assert!(matches!(
            validate_cache_entry(&long_key),
            Err(BridgeError::InvalidInput(_))
        ));

        // Payload overflow rejected.
        let mut big_payload = valid.clone();
        big_payload.payload_bytes = vec![0u8; MAX_CACHE_ENTRY_BYTES + 1];
        assert!(matches!(
            validate_cache_entry(&big_payload),
            Err(BridgeError::InvalidInput(_))
        ));

        // Non-positive expiry rejected.
        for bad_exp in [0, -1, i64::MIN] {
            let mut e = valid.clone();
            e.expires_at_ms = bad_exp;
            assert!(
                matches!(validate_cache_entry(&e), Err(BridgeError::InvalidInput(_))),
                "expected error for expires_at_ms={bad_exp}"
            );
        }
    }

    #[test]
    fn dto_serde_round_trips() {
        let stats = CacheStats {
            namespace: "memory:recall".to_string(),
            schema_version: 2,
            live_entries: 12,
            estimated_bytes: 4096,
            hits: 90,
            misses: 10,
            evictions: 3,
            expired_evictions: 4,
            reloaded_on_startup: 8,
            pruned_on_startup: 2,
            flushed_on_shutdown: 12,
            last_reload_ms: Some(5),
            last_flush_ms: Some(7),
        };
        let encoded = serde_json::to_string(&stats).unwrap();
        let decoded: CacheStats = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, stats);

        let reload = CacheReloadReport {
            namespace: "memory:recall".to_string(),
            reloaded: 8,
            pruned_expired: 2,
            discarded_schema_mismatch: 1,
            discarded_corrupt: 0,
            duration_ms: 5,
        };
        let decoded_reload: CacheReloadReport =
            serde_json::from_str(&serde_json::to_string(&reload).unwrap()).unwrap();
        assert_eq!(decoded_reload, reload);

        let flush = CacheFlushReport {
            namespace: "memory:recall".to_string(),
            saved: 12,
            pruned_expired: 3,
            duration_ms: 7,
        };
        let decoded_flush: CacheFlushReport =
            serde_json::from_str(&serde_json::to_string(&flush).unwrap()).unwrap();
        assert_eq!(decoded_flush, flush);
    }

    #[tokio::test]
    async fn in_memory_store_load_ordering_schema_and_expiry_contract() {
        let store = InMemoryCachePersistenceStore::new();
        assert!(store.is_empty());

        let now = 10_000;
        let e1 = mk_entry("ns:a", "alpha", "k1", 1, 1_000, 20_000, 5_000);
        let e2 = mk_entry("ns:a", "alpha", "k2", 1, 2_000, 20_000, 9_000);
        let e3 = mk_entry("ns:a", "beta", "k1", 1, 3_000, 20_000, 9_000);
        let e_expired_exact = mk_entry("ns:a", "alpha", "k_exp_eq", 1, 1_000, now, 9_500);
        let e_old_schema = mk_entry("ns:a", "alpha", "k_v0", 0, 1_000, 20_000, 9_900);
        let e_old_schema_expired = mk_entry("ns:a", "alpha", "k_v0_exp", 0, 1_000, 5_000, 4_000);
        let other_ns = mk_entry("ns:b", "alpha", "k1", 1, 1_000, 20_000, 8_000);

        assert_eq!(
            store
                .save_entries(
                    "ns:a",
                    &[
                        e1.clone(),
                        e2.clone(),
                        e3.clone(),
                        e_expired_exact,
                        e_old_schema,
                        e_old_schema_expired,
                    ],
                    false
                )
                .await
                .unwrap(),
            6
        );
        assert_eq!(
            store
                .save_entries("ns:b", std::slice::from_ref(&other_ns), false)
                .await
                .unwrap(),
            1
        );
        assert_eq!(store.len(), 7);

        // load_valid_entries: strict expires_at_ms > now, matching schema_version,
        // ordered by last_accessed_at_ms DESC, created_at_ms DESC.
        let loaded = store.load_valid_entries("ns:a", 1, now, 10).await.unwrap();
        assert_eq!(loaded, vec![e3.clone(), e2.clone(), e1.clone()]);

        // Limit caps returned entries while keeping highest LRU priority.
        let limited = store.load_valid_entries("ns:a", 1, now, 2).await.unwrap();
        assert_eq!(limited, vec![e3, e2]);
        assert_eq!(
            store.load_valid_entries("ns:a", 1, now, 0).await.unwrap(),
            Vec::<PersistedCacheEntry>::new()
        );

        // count_schema_mismatches counts ONLY live mismatched entries in target namespace.
        assert_eq!(
            store.count_schema_mismatches("ns:a", 1, now).await.unwrap(),
            1
        );
        assert_eq!(
            store.count_schema_mismatches("ns:b", 1, now).await.unwrap(),
            0
        );

        // prune_stale_versions removes all mismatched versions (live and expired) in target ns only.
        assert_eq!(store.prune_stale_versions("ns:a", 1).await.unwrap(), 2);
        assert_eq!(
            store.count_schema_mismatches("ns:a", 1, now).await.unwrap(),
            0
        );

        // prune_expired deletes entries with expires_at_ms <= now.
        assert_eq!(store.prune_expired(now).await.unwrap(), 1);
        assert_eq!(store.len(), 4);
    }

    #[tokio::test]
    async fn in_memory_store_replace_and_invalidation_isolation() {
        let store = InMemoryCachePersistenceStore::new();
        let now = 10_000;

        let e1 = mk_entry("ns:a", "alpha", "k1", 1, 1_000, 20_000, 5_000);
        let e2 = mk_entry("ns:a", "alpha", "k2", 1, 2_000, 20_000, 9_000);
        let e3 = mk_entry("ns:a", "beta", "k1", 1, 3_000, 20_000, 9_000);
        let other_ns = mk_entry("ns:b", "alpha", "k1", 1, 1_000, 20_000, 8_000);

        store
            .save_entries("ns:a", &[e1, e2, e3.clone()], false)
            .await
            .unwrap();
        store
            .save_entries("ns:b", std::slice::from_ref(&other_ns), false)
            .await
            .unwrap();

        // Reject cross-namespace save atomically without mutating existing rows.
        let bad_batch = [
            mk_entry("ns:a", "alpha", "k_new", 1, 1_000, 20_000, 9_000),
            mk_entry("ns:b", "alpha", "k_wrong", 1, 1_000, 20_000, 9_000),
        ];
        assert!(matches!(
            store.save_entries("ns:a", &bad_batch, true).await,
            Err(BridgeError::InvalidInput(_))
        ));
        assert_eq!(store.len(), 4);

        // invalidate_project removes only (ns:a, alpha), leaving (ns:a, beta) and (ns:b, alpha).
        assert_eq!(store.invalidate_project("ns:a", "alpha").await.unwrap(), 2);
        assert_eq!(
            store.load_valid_entries("ns:a", 1, now, 10).await.unwrap(),
            vec![e3]
        );
        assert_eq!(
            store.load_valid_entries("ns:b", 1, now, 10).await.unwrap(),
            vec![other_ns.clone()]
        );

        // replace_namespace atomically swaps ns:a without touching ns:b.
        let replacement = mk_entry("ns:a", "gamma", "fresh", 1, 11_000, 30_000, 11_000);
        assert_eq!(
            store
                .save_entries("ns:a", std::slice::from_ref(&replacement), true)
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            store.load_valid_entries("ns:a", 1, now, 10).await.unwrap(),
            vec![replacement]
        );
        assert_eq!(
            store.load_valid_entries("ns:b", 1, now, 10).await.unwrap(),
            vec![other_ns.clone()]
        );

        // Empty replace_namespace clears ns:a completely while preserving ns:b.
        assert_eq!(store.save_entries("ns:a", &[], true).await.unwrap(), 0);
        assert_eq!(
            store.load_valid_entries("ns:a", 1, now, 10).await.unwrap(),
            Vec::<PersistedCacheEntry>::new()
        );
        assert_eq!(store.entries_snapshot(), vec![other_ns]);

        // invalidate_namespace clears ns:b.
        assert_eq!(store.invalidate_namespace("ns:b").await.unwrap(), 1);
        assert_eq!(store.entries_snapshot(), Vec::<PersistedCacheEntry>::new());
        assert!(store.is_empty());
    }
}
