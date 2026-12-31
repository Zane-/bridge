//! Hybrid `RRF` (`k = 60`) memory recall engine, semantic + lexical duplicate detection,
//! pinned budget packing, telemetry recording, and per-project embedding lifecycle management.

use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

use bridge_core::{
    BridgeError, BridgeResult, BridgeStore, CachePersistenceStore, Clock,
    DEFAULT_MIN_SIMILARITY_BPS, HubEvent, InMemoryCachePersistenceStore, MAX_CACHE_ENTRY_BYTES,
    MemoryConfidence, MemoryEmbeddingRecord, MemoryEmbeddingStatus, MemoryFilter,
    MemoryPromptInput, MemoryRecallHit, MemoryRecallMode, MemoryRecallResponse, MemorySource,
    ProjectMemory, ProjectMemorySettings, RecordMemoryRecall, RepoMemoryOverride, SkillMode,
    SystemClock, estimate_tokens, format_memory_prompt_section, l2_normalize, now_rfc3339,
    redact_secrets,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::Notify;
use tokio::sync::broadcast;
use tracing::{debug, warn};

use crate::cache::{PersistentTtlCache, TtlCacheConfig};

use crate::memory::embeddings::{
    EmbeddingConfig, EmbeddingProvider, EmbeddingProviderRegistry, MAX_EMBEDDING_INPUT_CHARS,
    format_memory_for_embedding, truncate_chars,
};
use crate::memory::index::{ProjectVectorCache, VectorEntry};
use crate::memory::mirror::{sync_project_mirror, write_mirrored_memory};
use crate::memory::repo_loader::{
    REPO_TIP_CHECK_TTL, RepoMemoryCache, apply_repo_memory_overrides,
};
use crate::memory::scoring::{
    PreparedTriggerQuery, build_similarity_probe_text, extract_substantive_tokens, fuse_rrf_hits,
    matches_concepts_and_kinds, memory_matches_filter, normalize_title_for_match,
    resolve_recall_modes, score_memory_triggers_prepared, score_repo_memory_lexical,
    score_similar_indexed, sort_memories_canonical, tokenize_for_similarity,
};

pub use crate::memory::scoring::{
    PRIORITY_TIEBREAK_WEIGHT, RRF_K, RRF_WEIGHT_BM25, RRF_WEIGHT_TRIGGER, RRF_WEIGHT_VECTOR,
    SIMILAR_COSINE_THRESHOLD, SIMILAR_LEXICAL_JACCARD_THRESHOLD, glob_matches,
    score_memory_triggers,
};

const QUERY_EMBED_TIMEOUT: Duration = Duration::from_millis(2_500);
const MIN_CANDIDATE_POOL: usize = 25;
const MAX_SIMILAR_RESULTS: usize = 5;

/// Persistent TTL cache namespace storing L2-normalized query embedding vectors (`Vec<f32>`).
///
/// Keys are `SHA-256` hashes over `(provider, model, redacted_truncated_query)` and values store
/// only floating-point vectors — never raw query text or unredacted secrets.
pub const QUERY_EMBEDDING_CACHE_NAMESPACE: &str = "memory.query_embeddings";

/// Active schema version for [`QUERY_EMBEDDING_CACHE_NAMESPACE`].
pub const QUERY_EMBEDDING_CACHE_SCHEMA_VERSION: u32 = 1;

/// Default TTL (`24h`) for cached query embedding vectors.
pub const QUERY_EMBEDDING_CACHE_DEFAULT_TTL: Duration = Duration::from_hours(24);

/// Default maximum cached query embeddings retained per project partition.
pub const QUERY_EMBEDDING_CACHE_MAX_PER_PROJECT: usize = 512;

/// Default maximum total cached query embeddings retained across all projects.
pub const QUERY_EMBEDDING_CACHE_MAX_TOTAL: usize = 4_096;

/// Returns the default [`TtlCacheConfig`] for [`MemoryEngine`]'s query embedding cache.
#[must_use]
pub fn default_query_embedding_cache_config() -> TtlCacheConfig {
    TtlCacheConfig {
        namespace: QUERY_EMBEDDING_CACHE_NAMESPACE.to_string(),
        schema_version: QUERY_EMBEDDING_CACHE_SCHEMA_VERSION,
        default_ttl: QUERY_EMBEDDING_CACHE_DEFAULT_TTL,
        max_entries_per_project: QUERY_EMBEDDING_CACHE_MAX_PER_PROJECT,
        max_total_entries: QUERY_EMBEDDING_CACHE_MAX_TOTAL,
        max_entry_bytes: MAX_CACHE_ENTRY_BYTES,
    }
}

/// Computes the deterministic, secret-free cache key for a redacted, truncated query string.
#[must_use]
pub(crate) fn query_embedding_cache_key(
    provider_name: &str,
    model_name: &str,
    redacted_truncated_query: &str,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(provider_name.as_bytes());
    hasher.update([0_u8]);
    hasher.update(model_name.as_bytes());
    hasher.update([0_u8]);
    hasher.update(redacted_truncated_query.as_bytes());
    hex::encode(hasher.finalize())
}

/// Empirically calibrated default minimum cosine similarity (`0.56`) for `nomic-embed-text` when
/// the project keeps the untouched [`DEFAULT_MIN_SIMILARITY_BPS`] (`3500` = `0.35`), eliminating
/// unrelated cosine anisotropy false positives (`~0.48–0.55`) without sacrificing recall.
pub const NOMIC_EMBED_TEXT_DEFAULT_MIN_SIMILARITY: f64 = 0.56;

/// Resolves the effective minimum cosine similarity (`0.0..=1.0`) for dense vector recall.
///
/// Honors any explicit per-request `override_sim` or non-default `settings_bps`. When both remain
/// at their defaults (`override_sim.is_none()` and `settings_bps == DEFAULT_MIN_SIMILARITY_BPS`)
/// and `provider_model` refers to `nomic-embed-text` (case-insensitive), applies
/// [`NOMIC_EMBED_TEXT_DEFAULT_MIN_SIMILARITY`] (`0.56`).
#[must_use]
pub fn effective_min_similarity(
    settings_bps: u16,
    provider_model: &str,
    override_sim: Option<f64>,
) -> f64 {
    if let Some(explicit) = override_sim.filter(|v| v.is_finite()) {
        return explicit.clamp(0.0, 1.0);
    }
    if settings_bps == DEFAULT_MIN_SIMILARITY_BPS
        && provider_model
            .trim()
            .to_ascii_lowercase()
            .contains("nomic-embed-text")
    {
        return NOMIC_EMBED_TEXT_DEFAULT_MIN_SIMILARITY;
    }
    (f64::from(settings_bps) / 10_000.0).clamp(0.0, 1.0)
}

type RepoRootResolver = Arc<dyn Fn(&str) -> Option<PathBuf> + Send + Sync>;

/// Input request for [`MemoryEngine::recall`].
#[allow(clippy::struct_excessive_bools)] // Independent optional flags for recall API callers.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RecallRequest {
    /// Owning project slug (normalized lowercase).
    #[serde(default)]
    pub project_slug: String,
    /// Natural-language turn prompt, message, or search query.
    #[serde(default)]
    pub query: String,
    /// Optional explicit concept tag filters.
    #[serde(default)]
    pub concepts: Vec<String>,
    /// Optional explicit memory kind filters.
    #[serde(default)]
    pub kinds: Vec<String>,
    /// Optional explicit recall mode filter for the recalled hits section (`None` defaults to `[Ambient]`).
    #[serde(default)]
    pub recall_modes: Option<Vec<MemoryRecallMode>>,
    /// Calling agent handle for [`bridge_core::MemoryScope`] filtering and telemetry.
    #[serde(default)]
    pub agent_id: Option<String>,
    /// Active turn mode for [`bridge_core::MemoryScope`] filtering.
    #[serde(default)]
    pub mode: Option<SkillMode>,
    /// File paths touched by the turn/PR used for glob/filename trigger boosting.
    #[serde(default)]
    pub touched_paths: Vec<String>,
    /// Previously injected `pinned_revision` on a resumed session to skip unchanged pinned content.
    #[serde(default)]
    pub known_pinned_revision: Option<String>,
    /// Memory IDs recently injected in earlier turns of the same resumed session (skipped in ambient recall).
    #[serde(default)]
    pub recently_injected_ids: Vec<String>,
    /// Optional dispatch run ID for persisting recall telemetry.
    #[serde(default)]
    pub run_id: Option<String>,
    /// Optional override for `settings.ambient_top_k`.
    #[serde(default)]
    pub top_k_override: Option<usize>,
    /// Optional override for minimum cosine similarity (`0.0..=1.0`).
    #[serde(default)]
    pub min_similarity_override: Option<f64>,
    /// When `true` and `run_id` is non-empty, persists recall entries via [`BridgeStore::record_memory_recalls`].
    #[serde(default)]
    pub record_telemetry: bool,
    /// When `true`, refreshes `origin/<default_branch>` before reading `.bridge/memory/`.
    #[serde(default)]
    pub refresh_repo_origin: bool,
    /// When `true`, allows `Hidden` memories when explicitly requested in `recall_modes`.
    #[serde(default)]
    pub include_hidden: bool,
}

/// Combined Hub + trusted default-branch repository memories for a project.
#[derive(Debug, Clone, Default)]
pub struct EffectiveMemoriesResult {
    /// Merged memories (`SQLite` entries + non-shadowed `.bridge/memory/` entries with overrides applied).
    pub memories: Vec<ProjectMemory>,
    /// Trusted git ref inspected for repo memories, if any.
    pub repo_ref: Option<String>,
    /// Pinned 40-char commit SHA inspected for repo memories, if any.
    pub repo_commit_sha: Option<String>,
    /// Non-fatal diagnostic if the repo checkout could not be inspected.
    pub repo_error: Option<String>,
    /// Per-file non-fatal warnings from loading `.bridge/memory/`.
    pub warnings: Vec<String>,
}

/// Summary returned by [`MemoryEngine::reindex_project`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReindexSummary {
    /// Number of memories newly embedded during this re-index run.
    pub embedded: usize,
    /// Number of memories that failed to embed during this run.
    pub failed: usize,
    /// Updated [`MemoryEmbeddingStatus`] for the project after re-indexing.
    pub status: MemoryEmbeddingStatus,
}

#[derive(Default)]
struct RankedCandidates {
    hits: Vec<MemoryRecallHit>,
    used_vector: bool,
    query_cache_hit: bool,
}

#[derive(Default)]
struct VectorRanksOutcome {
    ranks: HashMap<String, (usize, f64)>,
    used_vector: bool,
    query_cache_hit: bool,
}

struct DedupLookupIndex {
    norm_titles: HashMap<String, Vec<usize>>,
    token_counts: Vec<usize>,
    token_postings: HashMap<String, Vec<usize>>,
}

impl DedupLookupIndex {
    fn build(memories: &[ProjectMemory]) -> Self {
        let mut norm_titles: HashMap<String, Vec<usize>> = HashMap::new();
        let mut token_counts = vec![0_usize; memories.len()];
        let mut token_postings: HashMap<String, Vec<usize>> = HashMap::new();
        for (idx, mem) in memories.iter().enumerate() {
            if mem.recall == MemoryRecallMode::Hidden {
                continue;
            }
            let norm_title = normalize_title_for_match(&mem.title);
            if !norm_title.is_empty() {
                norm_titles.entry(norm_title).or_default().push(idx);
            }
            let tokens = tokenize_for_similarity(&mem.title, &mem.body, &mem.concepts);
            token_counts[idx] = tokens.len();
            for tok in tokens {
                token_postings.entry(tok).or_default().push(idx);
            }
        }
        Self {
            norm_titles,
            token_counts,
            token_postings,
        }
    }
}

/// Cached per-project memory snapshot + secondary lookup indexes avoiding full `SQLite` table scans,
/// 5x JSON deserialization per row, and corpus-wide tokenization on hot recall/dedup paths.
///
/// Strictly project-isolated and kept fresh via monotonic invalidation epochs on every
/// `create_memory`/`update_memory`/`delete_memory`/`upsert_project` mutation, explicit cache
/// invalidation hooks, and bounded `REPO_TIP_CHECK_TTL` default-branch tip checks.
struct ProjectRecallSnapshot {
    memories: Vec<ProjectMemory>,
    by_id: HashMap<String, usize>,
    pinned_indices: Vec<usize>,
    triggered_indices: Vec<usize>,
    repo_indices: Vec<usize>,
    all_scopes_empty: bool,
    unscoped_indexed_concepts: Vec<String>,
    unscoped_indexed_count: usize,
    has_repo_memories: bool,
    repo_overrides: Vec<RepoMemoryOverride>,
    checked_at: Mutex<Instant>,
    repo_root: Option<PathBuf>,
    repo_root_from_resolver: bool,
    default_branch: Option<String>,
    repo_commit_sha: Option<String>,
    dedup_index: OnceLock<DedupLookupIndex>,
}

struct SnapshotRepoMeta {
    has_repo_memories: bool,
    repo_overrides: Vec<RepoMemoryOverride>,
    repo_root: Option<PathBuf>,
    repo_root_from_resolver: bool,
    default_branch: Option<String>,
    repo_commit_sha: Option<String>,
}

impl ProjectRecallSnapshot {
    fn build(memories: Vec<ProjectMemory>, repo_meta: SnapshotRepoMeta) -> Self {
        let mut by_id = HashMap::with_capacity(memories.len());
        let mut pinned_indices = Vec::new();
        let mut triggered_indices = Vec::new();
        let mut repo_indices = Vec::new();
        let mut all_scopes_empty = true;
        let mut concepts_set = BTreeSet::new();
        let mut indexed_count = 0_usize;

        for (idx, mem) in memories.iter().enumerate() {
            by_id.insert(mem.id.clone(), idx);
            if !mem.scope.is_empty() {
                all_scopes_empty = false;
            }
            if mem.recall == MemoryRecallMode::Pinned
                && mem.confidence != MemoryConfidence::NeedsReview
            {
                pinned_indices.push(idx);
            }
            if !mem.triggers.is_empty() {
                triggered_indices.push(idx);
            }
            if mem.source == MemorySource::Repo {
                repo_indices.push(idx);
            }
            if matches!(
                mem.recall,
                MemoryRecallMode::Indexed | MemoryRecallMode::Ambient
            ) {
                indexed_count += 1;
                for c in &mem.concepts {
                    concepts_set.insert(c.clone());
                }
            }
        }

        Self {
            memories,
            by_id,
            pinned_indices,
            triggered_indices,
            repo_indices,
            all_scopes_empty,
            unscoped_indexed_concepts: concepts_set.into_iter().collect(),
            unscoped_indexed_count: indexed_count,
            has_repo_memories: repo_meta.has_repo_memories,
            repo_overrides: repo_meta.repo_overrides,
            checked_at: Mutex::new(Instant::now()),
            repo_root: repo_meta.repo_root,
            repo_root_from_resolver: repo_meta.repo_root_from_resolver,
            default_branch: repo_meta.default_branch,
            repo_commit_sha: repo_meta.repo_commit_sha,
            dedup_index: OnceLock::new(),
        }
    }

    fn checked_at_elapsed(&self) -> Duration {
        self.checked_at
            .lock()
            .map_or(REPO_TIP_CHECK_TTL, |ts| ts.elapsed())
    }

    fn touch_checked_at(&self) {
        if let Ok(mut ts) = self.checked_at.lock() {
            *ts = Instant::now();
        }
    }

    #[cfg(test)]
    fn set_checked_at_for_test(&self, ts: Instant) {
        if let Ok(mut guard) = self.checked_at.lock() {
            *guard = ts;
        }
    }

    fn dedup_index(&self) -> &DedupLookupIndex {
        self.dedup_index
            .get_or_init(|| DedupLookupIndex::build(&self.memories))
    }

    fn scoped_pinned(&self, agent_id: Option<&str>, mode: Option<SkillMode>) -> Vec<ProjectMemory> {
        self.pinned_indices
            .iter()
            .filter_map(|&idx| self.memories.get(idx))
            .filter(|m| m.scope.matches(agent_id, mode))
            .cloned()
            .collect()
    }

    fn scoped_index_summary(
        &self,
        agent_id: Option<&str>,
        mode: Option<SkillMode>,
    ) -> (Option<Vec<String>>, usize) {
        if self.all_scopes_empty {
            return (None, self.unscoped_indexed_count);
        }
        let mut set = BTreeSet::new();
        let mut count = 0_usize;
        for mem in &self.memories {
            if !mem.scope.matches(agent_id, mode) {
                continue;
            }
            if matches!(
                mem.recall,
                MemoryRecallMode::Indexed | MemoryRecallMode::Ambient
            ) {
                count += 1;
                for c in &mem.concepts {
                    set.insert(c.clone());
                }
            }
        }
        (Some(set.into_iter().collect()), count)
    }
}

struct CandidateFilter<'a> {
    search_modes: &'a [MemoryRecallMode],
    agent_id: Option<&'a str>,
    mode: Option<SkillMode>,
    concepts: &'a [String],
    kinds: &'a [String],
    recent_set: HashSet<&'a str>,
}

impl CandidateFilter<'_> {
    fn accepts(&self, mem: &ProjectMemory) -> bool {
        self.search_modes.contains(&mem.recall)
            && mem.scope.matches(self.agent_id, self.mode)
            && !self.recent_set.contains(mem.id.as_str())
            && matches_concepts_and_kinds(mem, self.concepts, self.kinds)
    }
}

#[derive(Default)]
struct RecallCacheState {
    global_epoch: u64,
    project_epochs: HashMap<String, u64>,
    snapshots: HashMap<String, Arc<ProjectRecallSnapshot>>,
}

impl RecallCacheState {
    fn epochs_for(&self, slug: &str) -> (u64, u64) {
        (
            self.global_epoch,
            self.project_epochs.get(slug).copied().unwrap_or(0),
        )
    }

    fn bump_project(&mut self, slug: &str) {
        let epoch = self.project_epochs.entry(slug.to_string()).or_insert(0);
        *epoch = epoch.wrapping_add(1);
        self.snapshots.remove(slug);
    }

    fn bump_global(&mut self) {
        self.global_epoch = self.global_epoch.wrapping_add(1);
        self.snapshots.clear();
    }
}

struct ResolvedRepoLocation {
    repo_root: Option<PathBuf>,
    repo_root_from_resolver: bool,
    default_branch: Option<String>,
}

struct EffectiveMemoriesWithRepo {
    result: EffectiveMemoriesResult,
    repo_location: ResolvedRepoLocation,
    repo_overrides: Vec<RepoMemoryOverride>,
}

enum CachedSnapshotCheck {
    Reuse(Arc<ProjectRecallSnapshot>),
    Rebuild { already_refreshed_origin: bool },
}

/// Central project-isolated memory recall, caching, embedding, and repo-merging engine.
pub struct MemoryEngine {
    store: Arc<dyn BridgeStore>,
    registry: Arc<EmbeddingProviderRegistry>,
    vector_cache: Arc<ProjectVectorCache>,
    repo_cache: Arc<RepoMemoryCache>,
    query_embedding_cache: Arc<PersistentTtlCache<Vec<f32>>>,
    recall_cache: RwLock<RecallCacheState>,
    store_events: Mutex<broadcast::Receiver<HubEvent>>,
    data_dir: PathBuf,
    embed_notify: Arc<Notify>,
    repo_roots: Arc<RwLock<HashMap<String, PathBuf>>>,
    repo_root_resolver: Option<RepoRootResolver>,
    #[cfg(test)]
    snapshot_build_pause: Mutex<Option<(Arc<Notify>, Arc<Notify>)>>,
}

impl std::fmt::Debug for MemoryEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemoryEngine")
            .field("default_config", self.registry.default_config())
            .field("data_dir", &self.data_dir)
            .finish_non_exhaustive()
    }
}

impl MemoryEngine {
    /// Creates a [`MemoryEngine`] backed by `store` and instantiates the default embedding
    /// provider from `default_config`.
    #[must_use]
    pub fn new(
        store: Arc<dyn BridgeStore>,
        default_config: EmbeddingConfig,
        data_dir: PathBuf,
    ) -> Self {
        let registry = Arc::new(EmbeddingProviderRegistry::from_config(default_config));
        Self::from_registry(store, registry, data_dir)
    }

    /// Creates a [`MemoryEngine`] with an explicit default [`EmbeddingProvider`] (useful for
    /// hermetic tests and benchmarks).
    #[must_use]
    pub fn with_provider(
        store: Arc<dyn BridgeStore>,
        default_config: EmbeddingConfig,
        provider: Arc<dyn EmbeddingProvider>,
        data_dir: PathBuf,
    ) -> Self {
        let registry = Arc::new(EmbeddingProviderRegistry::with_default_provider(
            default_config,
            provider,
        ));
        Self::from_registry(store, registry, data_dir)
    }

    /// Creates a [`MemoryEngine`] from a shared [`EmbeddingProviderRegistry`].
    #[must_use]
    pub fn from_registry(
        store: Arc<dyn BridgeStore>,
        registry: Arc<EmbeddingProviderRegistry>,
        data_dir: PathBuf,
    ) -> Self {
        let store_events = Mutex::new(store.subscribe());
        let query_embedding_cache = Arc::new(PersistentTtlCache::new(
            default_query_embedding_cache_config(),
            Arc::new(SystemClock),
            Arc::new(InMemoryCachePersistenceStore::new()),
        ));
        Self {
            store,
            registry,
            vector_cache: Arc::new(ProjectVectorCache::new()),
            repo_cache: Arc::new(RepoMemoryCache::new()),
            query_embedding_cache,
            recall_cache: RwLock::new(RecallCacheState::default()),
            store_events,
            data_dir,
            embed_notify: Arc::new(Notify::new()),
            repo_roots: Arc::new(RwLock::new(HashMap::new())),
            repo_root_resolver: None,
            #[cfg(test)]
            snapshot_build_pause: Mutex::new(None),
        }
    }

    fn invalidate_recall_snapshot(&self, project_slug: &str) {
        let slug = normalize_slug(project_slug);
        if let Ok(mut guard) = self.recall_cache.write() {
            guard.bump_project(&slug);
        }
    }

    /// Invalidates cached repo and recall snapshots for `project_slug` (e.g. after updating a
    /// project's `default_branch` or `codepaths`).
    pub fn invalidate_project_recall(&self, project_slug: &str) {
        let slug = normalize_slug(project_slug);
        self.repo_cache.invalidate_project(&slug);
        self.invalidate_recall_snapshot(&slug);
    }

    fn read_recall_cache_state(
        &self,
        slug: &str,
    ) -> ((u64, u64), Option<Arc<ProjectRecallSnapshot>>) {
        self.recall_cache.read().map_or(((0, 0), None), |guard| {
            (guard.epochs_for(slug), guard.snapshots.get(slug).cloned())
        })
    }

    fn current_recall_epochs(&self, slug: &str) -> (u64, u64) {
        self.recall_cache
            .read()
            .map_or((0, 0), |guard| guard.epochs_for(slug))
    }

    fn epochs_unchanged(&self, slug: &str, expected: (u64, u64)) -> bool {
        self.drain_store_events();
        self.current_recall_epochs(slug) == expected
    }

    #[cfg(test)]
    pub(crate) fn age_recall_snapshot_for_test(&self, project_slug: &str, age: Duration) {
        let slug = normalize_slug(project_slug);
        if let Ok(guard) = self.recall_cache.read()
            && let Some(snap) = guard.snapshots.get(&slug)
            && let Some(past) = Instant::now().checked_sub(age)
        {
            snap.set_checked_at_for_test(past);
        }
    }

    #[cfg(test)]
    pub(crate) fn set_snapshot_build_pause_once(&self, entered: Arc<Notify>, release: Arc<Notify>) {
        if let Ok(mut guard) = self.snapshot_build_pause.lock() {
            *guard = Some((entered, release));
        }
    }

    fn drain_store_events(&self) {
        let Ok(mut rx) = self.store_events.lock() else {
            return;
        };
        let mut invalidated_all = false;
        let mut dirty_projects: Vec<String> = Vec::new();
        let mut updated_projects: Vec<String> = Vec::new();
        loop {
            match rx.try_recv() {
                Ok(
                    HubEvent::MemoryUpdated { project_slug, .. }
                    | HubEvent::MemoryDeleted { project_slug, .. },
                ) => {
                    dirty_projects.push(normalize_slug(&project_slug));
                }
                Ok(HubEvent::ProjectUpdated(project)) => {
                    let slug = normalize_slug(&project.slug);
                    dirty_projects.push(slug.clone());
                    updated_projects.push(slug);
                }
                Ok(_) => {}
                Err(broadcast::error::TryRecvError::Lagged(_)) => {
                    invalidated_all = true;
                }
                Err(
                    broadcast::error::TryRecvError::Empty | broadcast::error::TryRecvError::Closed,
                ) => break,
            }
        }
        drop(rx);

        for slug in updated_projects {
            self.repo_cache.invalidate_project(&slug);
        }

        if invalidated_all {
            if let Ok(mut guard) = self.recall_cache.write() {
                guard.bump_global();
            }
        } else if !dirty_projects.is_empty()
            && let Ok(mut guard) = self.recall_cache.write()
        {
            for slug in dirty_projects {
                guard.bump_project(&slug);
            }
        }
    }

    /// Attaches a custom [`PersistentTtlCache`] for query embeddings (useful for custom TTLs or
    /// tests).
    #[must_use]
    pub fn with_query_embedding_cache(mut self, cache: Arc<PersistentTtlCache<Vec<f32>>>) -> Self {
        self.query_embedding_cache = cache;
        self
    }

    /// Configures the query embedding cache with an injected [`Clock`] and
    /// [`CachePersistenceStore`] (e.g. `SystemClock` + `SqliteStore` in `bridge serve`, or
    /// `FakeClock` + `InMemoryCachePersistenceStore`/`SqliteStore` in tests).
    #[must_use]
    pub fn with_cache_persistence(
        mut self,
        clock: Arc<dyn Clock>,
        persistence: Arc<dyn CachePersistenceStore>,
    ) -> Self {
        self.query_embedding_cache = Arc::new(PersistentTtlCache::new(
            default_query_embedding_cache_config(),
            clock,
            persistence,
        ));
        self
    }

    /// Attaches a dynamic fallback resolver for mapping `project_slug -> repo_root` (e.g.
    /// `DispatchBaseline::repo_path_for`).
    #[must_use]
    pub fn with_repo_root_resolver<F>(mut self, resolver: F) -> Self
    where
        F: Fn(&str) -> Option<PathBuf> + Send + Sync + 'static,
    {
        self.repo_root_resolver = Some(Arc::new(resolver));
        self
    }

    /// Registers or replaces an explicit local repo root for `project_slug`.
    pub fn set_repo_root(&self, project_slug: &str, repo_root: PathBuf) {
        let slug = normalize_slug(project_slug);
        if let Ok(mut guard) = self.repo_roots.write() {
            guard.insert(slug.clone(), repo_root);
        }
        self.repo_cache.invalidate_project(&slug);
        self.invalidate_recall_snapshot(&slug);
    }

    /// Removes an explicit repo root mapping for `project_slug`.
    pub fn remove_repo_root(&self, project_slug: &str) {
        let slug = normalize_slug(project_slug);
        if let Ok(mut guard) = self.repo_roots.write() {
            guard.remove(&slug);
        }
        self.repo_cache.invalidate_project(&slug);
        self.invalidate_recall_snapshot(&slug);
    }

    /// Resolves the local repository root for `project_slug`, if configured.
    #[must_use]
    pub fn repo_root_for(&self, project_slug: &str) -> Option<PathBuf> {
        let slug = normalize_slug(project_slug);
        if let Ok(guard) = self.repo_roots.read()
            && let Some(path) = guard.get(&slug)
        {
            return Some(path.clone());
        }
        self.repo_root_resolver
            .as_ref()
            .and_then(|resolver| resolver(&slug))
    }

    /// Returns the underlying [`BridgeStore`].
    #[must_use]
    pub fn store(&self) -> &Arc<dyn BridgeStore> {
        &self.store
    }

    /// Returns the Hub's default [`EmbeddingConfig`].
    #[must_use]
    pub fn default_config(&self) -> &EmbeddingConfig {
        self.registry.default_config()
    }

    /// Returns the Hub's default [`EmbeddingProvider`].
    #[must_use]
    pub fn provider(&self) -> Arc<dyn EmbeddingProvider> {
        self.registry.default_provider()
    }

    /// Returns the Hub's shared [`EmbeddingProviderRegistry`] (shared with the skill engine).
    #[must_use]
    pub fn embedding_registry(&self) -> Arc<EmbeddingProviderRegistry> {
        Arc::clone(&self.registry)
    }

    /// Resolves the active [`EmbeddingProvider`] for a project's [`ProjectMemorySettings`].
    #[must_use]
    pub fn resolve_provider(&self, settings: &ProjectMemorySettings) -> Arc<dyn EmbeddingProvider> {
        self.registry.resolve_for_settings(settings)
    }

    /// Returns the shared per-project [`ProjectVectorCache`].
    #[must_use]
    pub fn vector_cache(&self) -> &Arc<ProjectVectorCache> {
        &self.vector_cache
    }

    /// Returns the shared [`RepoMemoryCache`].
    #[must_use]
    pub fn repo_cache(&self) -> &Arc<RepoMemoryCache> {
        &self.repo_cache
    }

    /// Returns the shared persistent query-embedding TTL cache for lifecycle registration and
    /// inspection.
    #[must_use]
    pub fn query_embedding_cache(&self) -> Arc<PersistentTtlCache<Vec<f32>>> {
        Arc::clone(&self.query_embedding_cache)
    }

    /// Returns the Hub data directory used for optional disk mirrors.
    #[must_use]
    pub fn data_dir(&self) -> &PathBuf {
        &self.data_dir
    }

    /// Returns the background embedder wakeup [`Notify`] handle.
    #[must_use]
    pub fn embed_notify(&self) -> &Arc<Notify> {
        &self.embed_notify
    }

    /// Wakes the background embedder worker immediately.
    pub fn notify_embedder(&self) {
        self.embed_notify.notify_one();
    }

    /// Handles cache invalidation, vector-cache reconciliation, optional disk-mirror sync, and
    /// embedder wakeup after any memory create/update/delete mutation.
    pub async fn on_memory_mutated(&self, project_slug: &str, memory_id: &str, deleted: bool) {
        let slug = normalize_slug(project_slug);
        if slug.is_empty() {
            return;
        }
        self.invalidate_recall_snapshot(&slug);

        let settings = self.store.get_memory_settings(&slug).await.ok();
        let mirror_to_disk = settings.as_ref().is_some_and(|s| s.mirror_to_disk);
        let mut needs_embed = false;

        if deleted {
            self.vector_cache.remove(&slug, memory_id);
        } else {
            match self.store.get_memory(memory_id).await.ok().flatten() {
                Some(ref memory)
                    if memory.recall != MemoryRecallMode::Hidden
                        && memory.project_slug.eq_ignore_ascii_case(&slug) =>
                {
                    needs_embed = self
                        .reconcile_vector_cache_for_active_memory(&slug, memory, settings.as_ref())
                        .await;
                    if mirror_to_disk {
                        self.mirror_single_memory_best_effort(&slug, memory);
                    }
                }
                Some(ref memory) => {
                    self.vector_cache.remove(&slug, memory_id);
                    if mirror_to_disk && memory.project_slug.eq_ignore_ascii_case(&slug) {
                        self.mirror_single_memory_best_effort(&slug, memory);
                    }
                }
                None => {
                    self.vector_cache.remove(&slug, memory_id);
                }
            }
        }

        if mirror_to_disk {
            self.sync_disk_mirror_best_effort(&slug).await;
        }

        if needs_embed {
            self.notify_embedder();
        }
    }

    /// Reconciles `vector_cache` for a live (non-`Hidden`) memory after mutation:
    /// - Preserves an existing matching `(provider, model, content_hash)` vector on metadata-only edits.
    /// - Re-hydrates a matching persisted `SQLite` embedding immediately (e.g. `Hidden -> Ambient`).
    /// - Removes stale entries and returns `true` when the background embedder needs to re-embed.
    async fn reconcile_vector_cache_for_active_memory(
        &self,
        slug: &str,
        memory: &ProjectMemory,
        settings: Option<&ProjectMemorySettings>,
    ) -> bool {
        let provider = settings.map_or_else(|| self.provider(), |s| self.resolve_provider(s));
        if provider.is_lexical_only() {
            self.vector_cache.remove(slug, &memory.id);
            return false;
        }
        if self.vector_cache.has_matching(
            slug,
            &memory.id,
            provider.name(),
            provider.model(),
            &memory.content_hash,
        ) {
            return false;
        }
        if memory.embedded
            && let Ok(records) = self.store.list_memory_embeddings(slug).await
            && let Some(record) = records.into_iter().find(|rec| {
                rec.memory_id == memory.id
                    && rec.provider.trim().eq_ignore_ascii_case(provider.name())
                    && rec.model.trim() == provider.model().trim()
                    && rec.content_hash == memory.content_hash
            })
        {
            self.vector_cache
                .upsert(slug, VectorEntry::from_record(record));
            return false;
        }
        self.vector_cache.remove(slug, &memory.id);
        true
    }

    fn mirror_single_memory_best_effort(&self, slug: &str, memory: &ProjectMemory) {
        if memory.source != MemorySource::Repo
            && let Err(err) = write_mirrored_memory(&self.data_dir, memory)
        {
            warn!(
                project = %slug,
                memory_id = %memory.id,
                error = %err,
                "failed to write disk mirror for updated memory"
            );
        }
    }

    async fn sync_disk_mirror_best_effort(&self, project_slug: &str) {
        match self
            .store
            .list_memories(MemoryFilter {
                project_slug: Some(project_slug.to_string()),
                ..MemoryFilter::default()
            })
            .await
        {
            Ok(memories) => {
                if let Err(err) = sync_project_mirror(&self.data_dir, project_slug, &memories) {
                    warn!(
                        project = %project_slug,
                        error = %err,
                        "failed to sync project memory disk mirror"
                    );
                }
            }
            Err(err) => {
                warn!(
                    project = %project_slug,
                    error = %err,
                    "failed to list memories for disk mirror sync"
                );
            }
        }
    }

    async fn resolve_repo_location(&self, slug: &str) -> BridgeResult<ResolvedRepoLocation> {
        let project_row = self.store.get_project(slug).await?;
        let resolver_root = self.repo_root_for(slug);
        let repo_root_from_resolver = resolver_root.is_some();
        let repo_root = resolver_root.or_else(|| {
            project_row.as_ref().and_then(|project| {
                project.codepaths.iter().find_map(|raw| {
                    let trimmed = raw.trim();
                    if trimmed.is_empty() || trimmed.contains("://") {
                        return None;
                    }
                    let candidate = PathBuf::from(trimmed);
                    (candidate.is_absolute() && candidate.join(".git").exists())
                        .then_some(candidate)
                })
            })
        });
        let default_branch = project_row
            .map(|p| p.default_branch)
            .or_else(|| repo_root.as_ref().map(|_| "main".to_string()));
        Ok(ResolvedRepoLocation {
            repo_root,
            repo_root_from_resolver,
            default_branch,
        })
    }

    /// Loads combined effective memories for `project_slug` (`SQLite` + trusted `.bridge/memory/`
    /// with `repo_memory_overrides` applied), applying `filter`.
    ///
    /// # Errors
    /// Returns [`BridgeError::InvalidInput`] if `project_slug` is blank, or any storage error.
    pub async fn load_effective_memories(
        &self,
        project_slug: &str,
        filter: &MemoryFilter,
        refresh_repo_origin: bool,
    ) -> BridgeResult<EffectiveMemoriesResult> {
        let slug = require_project_slug(project_slug)?;
        let loaded = self
            .load_effective_memories_inner(&slug, filter, refresh_repo_origin, true)
            .await?;
        Ok(loaded.result)
    }

    async fn load_effective_memories_inner(
        &self,
        slug: &str,
        filter: &MemoryFilter,
        refresh_repo_origin: bool,
        invalidate_on_repo_change: bool,
    ) -> BridgeResult<EffectiveMemoriesWithRepo> {
        let mut combined = self
            .store
            .list_memories(MemoryFilter {
                project_slug: Some(slug.to_string()),
                ..MemoryFilter::default()
            })
            .await?;

        let mut result = EffectiveMemoriesResult::default();
        let repo_location = self.resolve_repo_location(slug).await?;
        let mut repo_overrides = Vec::new();
        let mut repo_sha_changed = false;

        if let Some(ref repo_root) = repo_location.repo_root {
            let default_branch = repo_location.default_branch.as_deref().unwrap_or("main");
            let (mut repo_outcome, sha_changed) = self
                .repo_cache
                .load_with_change_flag(repo_root, slug, default_branch, refresh_repo_origin)
                .await;
            repo_sha_changed = sha_changed;
            result.repo_ref = repo_outcome.repo_ref;
            result.repo_commit_sha = repo_outcome.repo_commit_sha;
            result.repo_error = repo_outcome.error;
            result.warnings = repo_outcome.warnings;

            if !repo_outcome.memories.is_empty() {
                repo_overrides = self.store.list_repo_memory_overrides(slug).await?;
                apply_repo_memory_overrides(&mut repo_outcome.memories, &repo_overrides);
                let hub_slugs: HashSet<String> = combined
                    .iter()
                    .map(|m| m.slug.to_ascii_lowercase())
                    .collect();
                for repo_mem in repo_outcome.memories {
                    if !hub_slugs.contains(&repo_mem.slug.to_ascii_lowercase()) {
                        combined.push(repo_mem);
                    }
                }
            }
        }

        if invalidate_on_repo_change {
            let cached_differs = self
                .recall_cache
                .read()
                .ok()
                .and_then(|guard| guard.snapshots.get(slug).cloned())
                .is_some_and(|cached| {
                    cached.repo_commit_sha != result.repo_commit_sha
                        || cached.repo_root != repo_location.repo_root
                        || cached.default_branch != repo_location.default_branch
                });
            if repo_sha_changed || cached_differs {
                self.invalidate_recall_snapshot(slug);
            }
        }

        let mut filtered: Vec<ProjectMemory> = combined
            .into_iter()
            .filter(|m| memory_matches_filter(m, filter))
            .collect();
        sort_memories_canonical(&mut filtered);
        if let Some(limit) = filter.limit {
            filtered.truncate(limit);
        }
        result.memories = filtered;
        Ok(EffectiveMemoriesWithRepo {
            result,
            repo_location,
            repo_overrides,
        })
    }

    async fn check_cached_snapshot(
        &self,
        slug: &str,
        cached: Arc<ProjectRecallSnapshot>,
        start_epochs: (u64, u64),
        refresh_repo_origin: bool,
    ) -> BridgeResult<CachedSnapshotCheck> {
        let resolver_root = self.repo_root_for(slug);
        if (cached.repo_root_from_resolver || resolver_root.is_some())
            && cached.repo_root != resolver_root
        {
            return Ok(CachedSnapshotCheck::Rebuild {
                already_refreshed_origin: false,
            });
        }

        let needs_repo_recheck =
            refresh_repo_origin || cached.checked_at_elapsed() >= REPO_TIP_CHECK_TTL;
        if !needs_repo_recheck {
            if !cached.has_repo_memories {
                return Ok(CachedSnapshotCheck::Reuse(cached));
            }
            let current_overrides = self.store.list_repo_memory_overrides(slug).await?;
            if current_overrides == cached.repo_overrides
                && self.epochs_unchanged(slug, start_epochs)
            {
                return Ok(CachedSnapshotCheck::Reuse(cached));
            }
            return Ok(CachedSnapshotCheck::Rebuild {
                already_refreshed_origin: false,
            });
        }

        let loc = self.resolve_repo_location(slug).await?;
        if loc.repo_root != cached.repo_root || loc.default_branch != cached.default_branch {
            return Ok(CachedSnapshotCheck::Rebuild {
                already_refreshed_origin: false,
            });
        }

        let mut already_refreshed_origin = false;
        if let Some(ref root) = loc.repo_root {
            let branch = loc.default_branch.as_deref().unwrap_or("main");
            let (repo_outcome, _) = self
                .repo_cache
                .load_checking_tip(root, slug, branch, refresh_repo_origin)
                .await;
            already_refreshed_origin = refresh_repo_origin;
            if repo_outcome.repo_commit_sha != cached.repo_commit_sha {
                return Ok(CachedSnapshotCheck::Rebuild {
                    already_refreshed_origin,
                });
            }
            if cached.has_repo_memories || !repo_outcome.memories.is_empty() {
                let current_overrides = self.store.list_repo_memory_overrides(slug).await?;
                if current_overrides != cached.repo_overrides {
                    return Ok(CachedSnapshotCheck::Rebuild {
                        already_refreshed_origin,
                    });
                }
            }
        } else if cached.repo_commit_sha.is_some() {
            return Ok(CachedSnapshotCheck::Rebuild {
                already_refreshed_origin: false,
            });
        }

        if !self.epochs_unchanged(slug, start_epochs) {
            return Ok(CachedSnapshotCheck::Rebuild {
                already_refreshed_origin,
            });
        }

        cached.touch_checked_at();
        Ok(CachedSnapshotCheck::Reuse(cached))
    }

    async fn load_recall_snapshot(
        &self,
        slug: &str,
        refresh_repo_origin: bool,
    ) -> BridgeResult<Arc<ProjectRecallSnapshot>> {
        self.drain_store_events();
        let (start_epochs, maybe_cached) = self.read_recall_cache_state(slug);

        let mut already_refreshed_origin = false;
        if let Some(cached) = maybe_cached {
            match self
                .check_cached_snapshot(slug, cached, start_epochs, refresh_repo_origin)
                .await?
            {
                CachedSnapshotCheck::Reuse(snapshot) => return Ok(snapshot),
                CachedSnapshotCheck::Rebuild {
                    already_refreshed_origin: refreshed,
                } => {
                    already_refreshed_origin = refreshed;
                }
            }
        }

        self.drain_store_events();
        let build_epochs = self.current_recall_epochs(slug);

        let effective = self
            .load_effective_memories_inner(
                slug,
                &MemoryFilter::default(),
                refresh_repo_origin && !already_refreshed_origin,
                false,
            )
            .await?;
        let has_repo_memories = effective
            .result
            .memories
            .iter()
            .any(|m| m.source == MemorySource::Repo);
        let repo_overrides = if has_repo_memories {
            effective.repo_overrides
        } else {
            Vec::new()
        };
        let snapshot = Arc::new(ProjectRecallSnapshot::build(
            effective.result.memories,
            SnapshotRepoMeta {
                has_repo_memories,
                repo_overrides,
                repo_root: effective.repo_location.repo_root,
                repo_root_from_resolver: effective.repo_location.repo_root_from_resolver,
                default_branch: effective.repo_location.default_branch,
                repo_commit_sha: effective.result.repo_commit_sha,
            },
        ));

        #[cfg(test)]
        {
            let pause = self
                .snapshot_build_pause
                .lock()
                .ok()
                .and_then(|mut g| g.take());
            if let Some((entered, release)) = pause {
                entered.notify_one();
                release.notified().await;
            }
        }

        self.drain_store_events();
        if let Ok(mut guard) = self.recall_cache.write()
            && guard.epochs_for(slug) == build_epochs
        {
            guard
                .snapshots
                .insert(slug.to_string(), Arc::clone(&snapshot));
        }
        Ok(snapshot)
    }

    /// Executes the full turn recall pipeline: pinned budget packing + revision skip, hybrid `RRF`
    /// ambient recall, compact `[MEMORY INDEX]` concept directory, prompt rendering, and optional
    /// per-run telemetry persistence.
    ///
    /// # Errors
    /// Returns [`BridgeError::InvalidInput`] if `request.project_slug` is blank, or any storage
    /// error reading memories or project settings. Embedding backend outages degrade gracefully to
    /// lexical-only retrieval and never fail recall.
    pub async fn recall(&self, request: &RecallRequest) -> BridgeResult<MemoryRecallResponse> {
        let (response, _) = self.recall_with_cache_hit(request).await?;
        Ok(response)
    }

    /// Executes the full turn recall pipeline (identical to [`Self::recall`]) and also returns a
    /// per-call boolean that is `true` **only** when this invocation served its query embedding
    /// directly from `query_embedding_cache`.
    ///
    /// # Errors
    /// Returns [`BridgeError::InvalidInput`] if `request.project_slug` is blank, or any storage
    /// error reading memories or project settings. Embedding backend outages degrade gracefully to
    /// lexical-only retrieval and never fail recall.
    pub async fn recall_with_cache_hit(
        &self,
        request: &RecallRequest,
    ) -> BridgeResult<(MemoryRecallResponse, bool)> {
        let slug = require_project_slug(&request.project_slug)?;
        let settings = self.store.get_memory_settings(&slug).await?;
        let provider = self.resolve_provider(&settings);
        let snapshot = self
            .load_recall_snapshot(&slug, request.refresh_repo_origin)
            .await?;

        let agent_id = request
            .agent_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let search_modes = resolve_recall_modes(
            request.recall_modes.as_deref(),
            request.include_hidden,
            &[MemoryRecallMode::Ambient],
        );

        let pinned = snapshot.scoped_pinned(agent_id, request.mode);
        let (scoped_concepts_buf, indexed_count) =
            snapshot.scoped_index_summary(agent_id, request.mode);
        let index_concepts: &[String] = scoped_concepts_buf
            .as_deref()
            .unwrap_or(&snapshot.unscoped_indexed_concepts);

        let recent_set: HashSet<&str> = request
            .recently_injected_ids
            .iter()
            .map(String::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .collect();
        let filter = CandidateFilter {
            search_modes: &search_modes,
            agent_id,
            mode: request.mode,
            concepts: &request.concepts,
            kinds: &request.kinds,
            recent_set,
        };

        let top_k = request
            .top_k_override
            .unwrap_or(settings.ambient_top_k)
            .clamp(1, 50);
        let min_similarity = effective_min_similarity(
            settings.min_similarity_bps,
            provider.model(),
            request.min_similarity_override,
        );

        let ranked = self
            .rank_snapshot_candidates(
                &slug,
                &request.query,
                &request.touched_paths,
                &snapshot,
                &filter,
                provider.as_ref(),
                min_similarity,
                top_k,
            )
            .await;

        let response = assemble_recall_response(
            &slug,
            &settings,
            provider.as_ref(),
            request.known_pinned_revision.as_deref(),
            &pinned,
            index_concepts,
            indexed_count,
            &ranked,
        );

        if request.record_telemetry
            && let Some(run_id) = request
                .run_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            self.record_recall_telemetry(&slug, run_id, agent_id, &response)
                .await;
        }
        Ok((response, ranked.query_cache_hit))
    }

    async fn record_recall_telemetry(
        &self,
        project_slug: &str,
        run_id: &str,
        agent_id: Option<&str>,
        response: &MemoryRecallResponse,
    ) {
        let actor = agent_id.unwrap_or("unknown").to_string();
        let mut records = Vec::with_capacity(response.pinned.len() + response.ambient.len());
        for pinned in &response.pinned {
            records.push(RecordMemoryRecall {
                project_slug: project_slug.to_string(),
                memory_id: pinned.id.clone(),
                memory_title: pinned.title.clone(),
                memory_slug: pinned.slug.clone(),
                run_id: Some(run_id.to_string()),
                agent_id: actor.clone(),
                recall_mode: MemoryRecallMode::Pinned,
                score: None,
                reason: "pinned".to_string(),
            });
        }
        for hit in &response.ambient {
            records.push(RecordMemoryRecall {
                project_slug: project_slug.to_string(),
                memory_id: hit.memory.id.clone(),
                memory_title: hit.memory.title.clone(),
                memory_slug: hit.memory.slug.clone(),
                run_id: Some(run_id.to_string()),
                agent_id: actor.clone(),
                recall_mode: hit.memory.recall,
                score: Some(hit.score),
                reason: hit.reason.clone(),
            });
        }
        if !records.is_empty()
            && let Err(err) = self.store.record_memory_recalls(records).await
        {
            warn!(
                project = %project_slug,
                run_id = %run_id,
                error = %err,
                "failed to persist memory recall telemetry"
            );
        }
    }

    /// Explicit hybrid `RRF` search across the requested `recall_modes`, `concepts`, and `kinds`.
    ///
    /// When `recall_modes` is empty, searches `[Pinned, Ambient, Indexed]` (excluding `Hidden`).
    /// When `query` is blank, returns filtered memories ordered by priority and recency.
    ///
    /// # Errors
    /// Returns [`BridgeError::InvalidInput`] if `project_slug` is blank, or any storage error.
    #[allow(clippy::too_many_arguments)]
    pub async fn search_memories(
        &self,
        project_slug: &str,
        query: &str,
        concepts: &[String],
        kinds: &[String],
        recall_modes: &[MemoryRecallMode],
        agent_id: Option<&str>,
        mode: Option<SkillMode>,
        top_k: usize,
        min_similarity_override: Option<f64>,
    ) -> BridgeResult<Vec<MemoryRecallHit>> {
        let slug = require_project_slug(project_slug)?;
        if top_k == 0 {
            return Ok(Vec::new());
        }
        let settings = self.store.get_memory_settings(&slug).await?;
        let provider = self.resolve_provider(&settings);
        let modes: Vec<MemoryRecallMode> = if recall_modes.is_empty() {
            vec![
                MemoryRecallMode::Pinned,
                MemoryRecallMode::Ambient,
                MemoryRecallMode::Indexed,
            ]
        } else {
            recall_modes.to_vec()
        };

        let snapshot = self.load_recall_snapshot(&slug, false).await?;
        let filter = CandidateFilter {
            search_modes: &modes,
            agent_id,
            mode,
            concepts,
            kinds,
            recent_set: HashSet::new(),
        };

        if query.trim().is_empty() {
            return Ok(snapshot
                .memories
                .iter()
                .filter(|m| filter.accepts(m))
                .take(top_k)
                .cloned()
                .map(|memory| MemoryRecallHit {
                    score: 1.0,
                    vector_score: None,
                    lexical_score: None,
                    trigger_boost: 0.0,
                    reason: "filter match".to_string(),
                    memory,
                })
                .collect());
        }

        let min_similarity = effective_min_similarity(
            settings.min_similarity_bps,
            provider.model(),
            min_similarity_override,
        );
        let ranked = self
            .rank_snapshot_candidates(
                &slug,
                query,
                &[],
                &snapshot,
                &filter,
                provider.as_ref(),
                min_similarity,
                top_k,
            )
            .await;
        Ok(ranked.hits)
    }

    /// Detects near-duplicate memories in `project_slug` using semantic cosine similarity
    /// (`>= 0.88` when embeddings are available) and lexical token-overlap Jaccard similarity
    /// (`>= 0.55` or exact normalized title match) as an always-on fallback.
    ///
    /// # Errors
    /// Returns [`BridgeError::InvalidInput`] if `project_slug` is blank, or any storage error.
    pub async fn find_similar_memories(
        &self,
        project_slug: &str,
        title: &str,
        body: &str,
        concepts: &[String],
        exclude_id: Option<&str>,
    ) -> BridgeResult<Vec<MemoryRecallHit>> {
        let slug = require_project_slug(project_slug)?;
        let snapshot = self.load_recall_snapshot(&slug, false).await?;
        if snapshot.memories.is_empty() {
            return Ok(Vec::new());
        }
        let exclude = exclude_id.map(str::trim).filter(|s| !s.is_empty());

        let settings = self.store.get_memory_settings(&slug).await?;
        let provider = self.resolve_provider(&settings);
        let cosine_scores = self
            .compute_similarity_cosines(
                &slug,
                provider.as_ref(),
                &snapshot,
                exclude,
                title,
                body,
                concepts,
            )
            .await;

        let dedup = snapshot.dedup_index();
        Ok(score_similar_indexed(
            &snapshot.memories,
            &snapshot.by_id,
            &dedup.norm_titles,
            &dedup.token_counts,
            &dedup.token_postings,
            &cosine_scores,
            title,
            body,
            concepts,
            exclude,
            MAX_SIMILAR_RESULTS,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    async fn compute_similarity_cosines(
        &self,
        project_slug: &str,
        provider: &dyn EmbeddingProvider,
        snapshot: &ProjectRecallSnapshot,
        exclude: Option<&str>,
        title: &str,
        body: &str,
        concepts: &[String],
    ) -> HashMap<String, f64> {
        let mut cosine_scores = HashMap::new();
        if provider.is_lexical_only() {
            return cosine_scores;
        }
        let probe_text = build_similarity_probe_text(title, body, concepts);
        if probe_text.trim().is_empty() {
            return cosine_scores;
        }
        let Some((query_vec, _cache_hit)) = self
            .embed_query_bounded(project_slug, provider, &probe_text)
            .await
        else {
            return cosine_scores;
        };
        if self
            .vector_cache
            .ensure_loaded(self.store.as_ref(), project_slug)
            .await
            .is_err()
        {
            return cosine_scores;
        }
        let vec_hits = self.vector_cache.search_cosine_matching(
            project_slug,
            &query_vec,
            provider.name(),
            provider.model(),
            MAX_SIMILAR_RESULTS * 4,
            |memory_id, content_hash| {
                if exclude.is_some_and(|ex| ex == memory_id) {
                    return false;
                }
                snapshot
                    .by_id
                    .get(memory_id)
                    .and_then(|&idx| snapshot.memories.get(idx))
                    .is_some_and(|m| {
                        m.recall != MemoryRecallMode::Hidden && m.content_hash == content_hash
                    })
            },
        );
        for (id, score) in vec_hits {
            cosine_scores.insert(id, score);
        }
        cosine_scores
    }

    /// Immediately computes and persists the dense embedding for a single stored memory and updates
    /// [`ProjectVectorCache`].
    ///
    /// Returns `Ok(false)` when the project's active provider is lexical-only (`"none"`).
    ///
    /// # Errors
    /// Returns [`BridgeError::NotFound`] if the memory does not exist in `project_slug`,
    /// [`BridgeError::Connector`] if the embedding backend fails, or storage errors.
    pub async fn embed_memory_now(
        &self,
        project_slug: &str,
        memory_id: &str,
    ) -> BridgeResult<bool> {
        let slug = require_project_slug(project_slug)?;
        let Some(memory) = self.store.get_memory(memory_id).await? else {
            return Err(BridgeError::NotFound(format!(
                "project memory '{memory_id}'"
            )));
        };
        if !memory.project_slug.eq_ignore_ascii_case(&slug) {
            return Err(BridgeError::NotFound(format!(
                "project memory '{memory_id}' in project '{slug}'"
            )));
        }

        let settings = self.store.get_memory_settings(&slug).await?;
        let provider = self.resolve_provider(&settings);
        if provider.is_lexical_only() {
            return Ok(false);
        }

        let text = format_memory_for_embedding(&memory);
        let vectors = provider.embed_batch(&[text]).await?;
        let Some(vector) = vectors.into_iter().next() else {
            return Err(BridgeError::Connector(
                "embedding provider returned zero vectors for single memory".to_string(),
            ));
        };

        let record = MemoryEmbeddingRecord {
            memory_id: memory.id.clone(),
            project_slug: slug.clone(),
            provider: provider.name().to_string(),
            model: provider.model().to_string(),
            dims: vector.len(),
            content_hash: memory.content_hash.clone(),
            vector,
            updated_at: now_rfc3339(),
        };
        self.store.upsert_memory_embedding(record.clone()).await?;
        self.vector_cache
            .upsert(&slug, VectorEntry::from_record(record));
        Ok(true)
    }

    /// Invalidates cached vectors & repo snapshots for `project_slug`, embeds all stale non-hidden
    /// memories in batches, reloads the vector cache, and returns the updated status.
    ///
    /// # Errors
    /// Returns [`BridgeError::InvalidInput`] if `project_slug` is blank, or any storage error.
    pub async fn reindex_project(&self, project_slug: &str) -> BridgeResult<ReindexSummary> {
        let slug = require_project_slug(project_slug)?;
        self.vector_cache.invalidate_project(&slug);
        self.repo_cache.invalidate_project(&slug);
        self.invalidate_recall_snapshot(&slug);

        let settings = self.store.get_memory_settings(&slug).await?;
        let provider = self.resolve_provider(&settings);
        if provider.is_lexical_only() {
            let status = self.embedding_status(&slug).await?;
            return Ok(ReindexSummary {
                embedded: 0,
                failed: 0,
                status,
            });
        }

        let (embedded, failed) = self
            .embed_all_stale_batches(&slug, provider.as_ref())
            .await?;
        let _ = self
            .vector_cache
            .ensure_loaded(self.store.as_ref(), &slug)
            .await;
        let status = self.embedding_status(&slug).await?;
        Ok(ReindexSummary {
            embedded,
            failed,
            status,
        })
    }

    async fn embed_all_stale_batches(
        &self,
        project_slug: &str,
        provider: &dyn EmbeddingProvider,
    ) -> BridgeResult<(usize, usize)> {
        let batch_size = self.default_config().effective_batch_size();
        let mut embedded = 0_usize;
        let mut failed = 0_usize;
        let mut seen_ids = HashSet::new();

        loop {
            let stale = self
                .store
                .list_stale_memories_for_embedding(
                    project_slug,
                    provider.name(),
                    provider.model(),
                    batch_size,
                )
                .await?;
            let batch: Vec<ProjectMemory> = stale
                .into_iter()
                .filter(|m| seen_ids.insert(m.id.clone()))
                .collect();
            if batch.is_empty() {
                break;
            }
            let (ok_count, err_count, stop) = self
                .embed_and_persist_batch(project_slug, provider, batch)
                .await;
            embedded += ok_count;
            failed += err_count;
            if stop {
                break;
            }
        }
        Ok((embedded, failed))
    }

    async fn embed_and_persist_batch(
        &self,
        project_slug: &str,
        provider: &dyn EmbeddingProvider,
        batch: Vec<ProjectMemory>,
    ) -> (usize, usize, bool) {
        let texts: Vec<String> = batch.iter().map(format_memory_for_embedding).collect();
        let vectors = match provider.embed_batch(&texts).await {
            Ok(vecs) if vecs.len() == batch.len() => vecs,
            Ok(_) => return (0, batch.len(), true),
            Err(err) => {
                warn!(
                    project = %project_slug,
                    provider = %provider.name(),
                    error = %err,
                    "embedding batch failed during reindex_project"
                );
                return (0, batch.len(), true);
            }
        };

        let now = now_rfc3339();
        let mut embedded = 0_usize;
        let mut failed = 0_usize;
        for (memory, vector) in batch.into_iter().zip(vectors) {
            let record = MemoryEmbeddingRecord {
                memory_id: memory.id,
                project_slug: project_slug.to_string(),
                provider: provider.name().to_string(),
                model: provider.model().to_string(),
                dims: vector.len(),
                content_hash: memory.content_hash,
                vector,
                updated_at: now.clone(),
            };
            if let Err(err) = self.store.upsert_memory_embedding(record).await {
                warn!(
                    project = %project_slug,
                    error = %err,
                    "failed to persist reindexed embedding"
                );
                failed += 1;
            } else {
                embedded += 1;
            }
        }
        (embedded, failed, false)
    }

    /// Computes live embedding provider readiness and vector coverage for `project_slug`.
    ///
    /// # Errors
    /// Returns [`BridgeError::InvalidInput`] if `project_slug` is blank, or any storage error.
    pub async fn embedding_status(
        &self,
        project_slug: &str,
    ) -> BridgeResult<MemoryEmbeddingStatus> {
        let slug = require_project_slug(project_slug)?;
        let settings = self.store.get_memory_settings(&slug).await?;
        let provider = self.resolve_provider(&settings);
        let health = provider.health_check().await;

        let embeddable = self
            .store
            .list_memories(MemoryFilter {
                project_slug: Some(slug.clone()),
                exclude_hidden: true,
                ..MemoryFilter::default()
            })
            .await?;
        let total_embeddable = embeddable.len();

        let embedded_count = if provider.is_lexical_only() || total_embeddable == 0 {
            0
        } else {
            self.vector_cache
                .ensure_loaded(self.store.as_ref(), &slug)
                .await?;
            let expected_hashes: HashMap<&str, &str> = embeddable
                .iter()
                .map(|m| (m.id.as_str(), m.content_hash.as_str()))
                .collect();
            self.vector_cache.count_matching(
                &slug,
                provider.name(),
                provider.model(),
                &expected_hashes,
            )
        };

        let available = health.available && !provider.is_lexical_only();
        Ok(MemoryEmbeddingStatus {
            provider: provider.name().to_string(),
            model: (!provider.model().is_empty()).then(|| provider.model().to_string()),
            available,
            embedded_count,
            total_embeddable,
            mode: if available {
                "hybrid".to_string()
            } else {
                "lexical_fallback".to_string()
            },
        })
    }

    async fn embed_query_bounded(
        &self,
        project_slug: &str,
        provider: &dyn EmbeddingProvider,
        query: &str,
    ) -> Option<(Vec<f32>, bool)> {
        if provider.is_lexical_only() {
            return None;
        }
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return None;
        }
        let redacted = redact_secrets(trimmed);
        let bounded = truncate_chars(redacted.trim(), MAX_EMBEDDING_INPUT_CHARS);
        if bounded.is_empty() {
            return None;
        }
        let slug = normalize_slug(project_slug);
        let cache_key = query_embedding_cache_key(provider.name(), provider.model(), &bounded);
        if !slug.is_empty()
            && let Some(cached) = self.query_embedding_cache.get(&slug, &cache_key)
        {
            return Some((cached, true));
        }
        let epoch_token = (!slug.is_empty()).then(|| self.query_embedding_cache.begin_load(&slug));
        let inputs = vec![bounded];
        let raw_vec =
            match tokio::time::timeout(QUERY_EMBED_TIMEOUT, provider.embed_batch(&inputs)).await {
                Ok(Ok(mut vecs)) => vecs.pop().filter(|v| !v.is_empty())?,
                Ok(Err(err)) => {
                    debug!(
                        provider = %provider.name(),
                        error = %err,
                        "memory query embedding failed; degrading to lexical fallback"
                    );
                    return None;
                }
                Err(_) => {
                    warn!(
                        provider = %provider.name(),
                        timeout_ms = QUERY_EMBED_TIMEOUT.as_millis(),
                        "memory query embedding timed out; degrading to lexical fallback"
                    );
                    return None;
                }
            };
        if !raw_vec.iter().all(|v| v.is_finite()) {
            warn!(
                provider = %provider.name(),
                "ignoring non-finite query embedding vector"
            );
            return None;
        }
        let normalized = l2_normalize(&raw_vec);
        if let Some(ref token) = epoch_token {
            let _ = self.query_embedding_cache.commit_loaded(
                token,
                &slug,
                cache_key,
                normalized.clone(),
                None,
            );
        }
        Some((normalized, false))
    }

    #[allow(clippy::too_many_arguments)]
    async fn rank_snapshot_candidates(
        &self,
        project_slug: &str,
        query: &str,
        touched_paths: &[String],
        snapshot: &ProjectRecallSnapshot,
        filter: &CandidateFilter<'_>,
        provider: &dyn EmbeddingProvider,
        min_similarity: f64,
        top_k: usize,
    ) -> RankedCandidates {
        if snapshot.memories.is_empty() || (query.trim().is_empty() && touched_paths.is_empty()) {
            return RankedCandidates::default();
        }
        let pool_size = top_k.saturating_mul(4).max(MIN_CANDIDATE_POOL);

        let vector_outcome = self
            .collect_vector_ranks(project_slug, query, snapshot, filter, provider, pool_size)
            .await;
        let query_tokens = extract_substantive_tokens(query);
        let bm25_ranks = self
            .collect_lexical_ranks(
                project_slug,
                query,
                &query_tokens,
                snapshot,
                filter,
                pool_size,
            )
            .await;
        let trig_ranks = collect_trigger_ranks(snapshot, filter, query, touched_paths);

        let hits = fuse_rrf_hits(
            |id| {
                snapshot
                    .by_id
                    .get(id)
                    .and_then(|&idx| snapshot.memories.get(idx))
                    .filter(|m| filter.accepts(m))
            },
            query,
            &vector_outcome.ranks,
            &bm25_ranks,
            &trig_ranks,
            &query_tokens,
            vector_outcome.used_vector,
            min_similarity,
            top_k,
        );
        RankedCandidates {
            hits,
            used_vector: vector_outcome.used_vector,
            query_cache_hit: vector_outcome.query_cache_hit,
        }
    }

    async fn collect_vector_ranks(
        &self,
        project_slug: &str,
        query: &str,
        snapshot: &ProjectRecallSnapshot,
        filter: &CandidateFilter<'_>,
        provider: &dyn EmbeddingProvider,
        pool_size: usize,
    ) -> VectorRanksOutcome {
        let mut vec_ranks = HashMap::new();
        let Some((query_vec, query_cache_hit)) = self
            .embed_query_bounded(project_slug, provider, query)
            .await
        else {
            return VectorRanksOutcome::default();
        };
        if let Err(err) = self
            .vector_cache
            .ensure_loaded(self.store.as_ref(), project_slug)
            .await
        {
            warn!(
                project = %project_slug,
                error = %err,
                "failed to hydrate memory vector cache; using lexical fallback"
            );
            return VectorRanksOutcome {
                ranks: vec_ranks,
                used_vector: false,
                query_cache_hit,
            };
        }

        let cosine_hits = self.vector_cache.search_cosine_matching(
            project_slug,
            &query_vec,
            provider.name(),
            provider.model(),
            pool_size,
            |memory_id, content_hash| {
                snapshot
                    .by_id
                    .get(memory_id)
                    .and_then(|&idx| snapshot.memories.get(idx))
                    .is_some_and(|m| m.content_hash == content_hash && filter.accepts(m))
            },
        );
        for (idx, (id, cosine)) in cosine_hits.into_iter().enumerate() {
            vec_ranks.insert(id, (idx + 1, cosine));
        }
        VectorRanksOutcome {
            ranks: vec_ranks,
            used_vector: true,
            query_cache_hit,
        }
    }

    async fn collect_lexical_ranks(
        &self,
        project_slug: &str,
        query: &str,
        query_tokens: &[String],
        snapshot: &ProjectRecallSnapshot,
        filter: &CandidateFilter<'_>,
        pool_size: usize,
    ) -> HashMap<String, (usize, f64)> {
        if query.trim().is_empty() {
            return HashMap::new();
        }
        let mut scored: Vec<(String, f64)> = Vec::new();
        let mut seen = HashSet::new();

        match self
            .store
            .search_memories_fts(
                project_slug,
                query,
                filter.search_modes,
                filter.agent_id,
                filter.mode,
                pool_size,
            )
            .await
        {
            Ok(fts_hits) => {
                for (mem, bm25) in fts_hits {
                    let allowed = snapshot
                        .by_id
                        .get(&mem.id)
                        .and_then(|&idx| snapshot.memories.get(idx))
                        .is_some_and(|m| filter.accepts(m));
                    if allowed && seen.insert(mem.id.clone()) {
                        scored.push((mem.id, bm25));
                    }
                }
            }
            Err(err) => {
                warn!(
                    project = %project_slug,
                    error = %err,
                    "FTS5 memory search failed during recall"
                );
            }
        }

        if !query_tokens.is_empty() {
            for &idx in &snapshot.repo_indices {
                let Some(mem) = snapshot.memories.get(idx) else {
                    continue;
                };
                if !filter.accepts(mem) || seen.contains(&mem.id) {
                    continue;
                }
                let score = score_repo_memory_lexical(mem, query_tokens);
                if score > 0.0 {
                    seen.insert(mem.id.clone());
                    scored.push((mem.id.clone(), score));
                }
            }
        }

        scored.sort_by(|(id_a, sa), (id_b, sb)| {
            sb.partial_cmp(sa)
                .unwrap_or(Ordering::Equal)
                .then_with(|| id_a.cmp(id_b))
        });
        scored
            .into_iter()
            .enumerate()
            .map(|(idx, (id, score))| (id, (idx + 1, score)))
            .collect()
    }
}

fn collect_trigger_ranks(
    snapshot: &ProjectRecallSnapshot,
    filter: &CandidateFilter<'_>,
    query: &str,
    touched_paths: &[String],
) -> HashMap<String, (usize, f64, String)> {
    if snapshot.triggered_indices.is_empty() {
        return HashMap::new();
    }
    let prepared = PreparedTriggerQuery::new(query, touched_paths);
    let mut trigger_scored: Vec<(String, f64, String, u8)> = Vec::new();
    for &idx in &snapshot.triggered_indices {
        let Some(mem) = snapshot.memories.get(idx) else {
            continue;
        };
        if !filter.accepts(mem) {
            continue;
        }
        if let Some((score, matched)) = score_memory_triggers_prepared(mem, &prepared) {
            trigger_scored.push((mem.id.clone(), score, matched, mem.priority));
        }
    }
    trigger_scored.sort_by(|(id_a, sa, _, pa), (id_b, sb, _, pb)| {
        sb.partial_cmp(sa)
            .unwrap_or(Ordering::Equal)
            .then_with(|| pb.cmp(pa))
            .then_with(|| id_a.cmp(id_b))
    });
    trigger_scored
        .into_iter()
        .enumerate()
        .map(|(idx, (id, score, label, _))| (id, (idx + 1, score, label)))
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn assemble_recall_response(
    slug: &str,
    settings: &ProjectMemorySettings,
    provider: &dyn EmbeddingProvider,
    known_pinned_revision: Option<&str>,
    pinned: &[ProjectMemory],
    index_concepts: &[String],
    indexed_count: usize,
    ranked: &RankedCandidates,
) -> MemoryRecallResponse {
    let formatted = format_memory_prompt_section(&MemoryPromptInput {
        pinned,
        ambient: &ranked.hits,
        indexed_concepts: index_concepts,
        indexed_count,
        pinned_char_budget: settings.pinned_char_budget,
        ambient_char_budget: settings.ambient_char_budget,
        skip_pinned_if_revision: known_pinned_revision,
    });

    let emitted_pinned = if formatted.pinned_skipped {
        Vec::new()
    } else {
        formatted.included_pinned
    };

    MemoryRecallResponse {
        project_slug: slug.to_string(),
        pinned: emitted_pinned,
        pinned_chars: formatted.pinned_chars,
        pinned_budget: settings.pinned_char_budget,
        pinned_token_count: estimate_tokens(formatted.pinned_chars),
        pinned_token_budget: estimate_tokens(settings.pinned_char_budget),
        pinned_dropped: formatted.pinned_dropped,
        pinned_revision: formatted.pinned_revision,
        ambient: formatted.included_ambient,
        ambient_chars: formatted.ambient_chars,
        ambient_budget: settings.ambient_char_budget,
        indexed_concepts: formatted.included_concepts,
        indexed_count,
        retrieval_mode: if ranked.used_vector {
            "hybrid".to_string()
        } else {
            "lexical_fallback".to_string()
        },
        embedding_provider: if provider.is_lexical_only() {
            "none".to_string()
        } else {
            provider.name().to_string()
        },
        embedding_model: (!provider.model().is_empty()).then(|| provider.model().to_string()),
        prompt_section: formatted.prompt_section,
    }
}

fn normalize_slug(slug: &str) -> String {
    slug.trim().to_ascii_lowercase()
}

fn require_project_slug(project_slug: &str) -> BridgeResult<String> {
    let clean = normalize_slug(project_slug);
    if clean.is_empty() {
        return Err(BridgeError::InvalidInput(
            "project_slug must not be empty".to_string(),
        ));
    }
    Ok(clean)
}
