//! Specialized Skill Trigger Engine (`SKILL.md` v2): effective skill resolution (project admin,
//! trusted repo, and Hub-global skills with per-project overrides), a dedicated skill-only
//! vector index, precision-first trigger evaluation, and the `skills.trigger` context hook.
//!
//! Strict SRP isolation from Project Memory: the engine owns its own [`SkillVectorCache`]
//! (hydrated only from `skill_embeddings`), its own persistent query-embedding cache
//! (`skills.query_embeddings`), its own calibrated similarity threshold, and its own prompt
//! budget. It shares only the Hub's [`EmbeddingProviderRegistry`] and repo-root resolver.

pub mod eval_runner;
mod evaluate;
pub mod hook;
pub mod index;
pub mod matcher;
pub mod registry;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::{Duration, Instant};

use bridge_core::{
    BridgeError, BridgeResult, BridgeStore, CachePersistenceStore, Clock, ExternalSkillRegistry,
    HUB_GLOBAL_SKILL_SCOPE, InMemoryCachePersistenceStore, MAX_CACHE_ENTRY_BYTES, Project,
    ProjectSkill, SkillActivationMode, SkillEmbeddingRecord, SkillMode, SkillRegistrySource,
    SkillRegistrySyncOutcome, SkillTriggerMatch, SkillTriggerTestResponse, SystemClock,
    apply_project_skill_overrides, encode_vector_f32, is_local_file_repo_url, l2_normalize,
    redact_secrets,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tracing::{debug, warn};

use crate::cache::{PersistentTtlCache, TtlCacheConfig};
use crate::memory::{EmbeddingProvider, EmbeddingProviderRegistry};
use crate::skills::load_trusted_repo_skills;

pub use eval_runner::{
    SkillEvalRunner, evaluate_skill_directory, evaluate_skill_directory_with_options,
};
pub use hook::{SKILL_TRIGGER_HOOK_ID, SKILL_TRIGGER_SECTION_TAG, SkillTriggerHook};
pub use index::{SkillVectorCache, SkillVectorEntry, cosine_normalized};
pub use matcher::{
    DeterministicHits, ErrorPattern, NOMIC_EMBED_TEXT_DEFAULT_SKILL_MIN_SIMILARITY, PreparedTurn,
    dedupe_by_precedence, deterministic_hits, effective_skill_min_similarity,
    error_pattern_matches, keyword_matches, normalize_trigger_text, path_trigger_matches,
    skill_eligible,
};
pub use registry::{
    EXTERNAL_SKILL_REGISTRY_CACHE_DEFAULT_TTL, EXTERNAL_SKILL_REGISTRY_CACHE_MAX_PER_PROJECT,
    EXTERNAL_SKILL_REGISTRY_CACHE_MAX_TOTAL, EXTERNAL_SKILL_REGISTRY_CACHE_NAMESPACE,
    EXTERNAL_SKILL_REGISTRY_CACHE_SCHEMA_VERSION, PinnedGitSkillRegistryLoader,
    default_external_registry_cache_config, external_registry_cache_key,
    external_registry_cache_scope, validate_registry_id_for_mirror,
};

/// Persistent TTL cache namespace for skill-trigger query embeddings (`Vec<f32>` only; keys are
/// `SHA-256(provider\0model\0redacted_truncated_query)`, so no raw query text is persisted).
pub const SKILL_QUERY_EMBEDDING_CACHE_NAMESPACE: &str = "skills.query_embeddings";
/// Active schema version for [`SKILL_QUERY_EMBEDDING_CACHE_NAMESPACE`].
pub const SKILL_QUERY_EMBEDDING_CACHE_SCHEMA_VERSION: u32 = 1;
/// Default TTL (`24h`) for cached skill query embeddings.
pub const SKILL_QUERY_EMBEDDING_CACHE_DEFAULT_TTL: Duration = Duration::from_hours(24);
/// Maximum cached skill query embeddings per project.
pub const SKILL_QUERY_EMBEDDING_CACHE_MAX_PER_PROJECT: usize = 256;
/// Maximum cached skill query embeddings across all projects.
pub const SKILL_QUERY_EMBEDDING_CACHE_MAX_TOTAL: usize = 2_048;
/// `embedding_mode` reported when skill-only cosine matching was used.
pub const EMBEDDING_MODE_COSINE: &str = "cosine";
/// `embedding_mode` reported when only deterministic triggers could be evaluated.
pub const EMBEDDING_MODE_DETERMINISTIC_ONLY: &str = "deterministic_only";
/// Hard cap on `max_triggered` requests.
pub const MAX_TRIGGERED_SKILLS_CAP: usize = 10;
/// Maximum characters accepted in a trigger tester query.
pub const MAX_TRIGGER_TEST_QUERY_CHARS: usize = 8_000;
/// Maximum touched paths accepted in a trigger tester request.
pub const MAX_TRIGGER_TEST_PATHS: usize = 200;

const SKILL_QUERY_EMBED_TIMEOUT: Duration = Duration::from_millis(1_500);
const SKILL_INTENT_EMBED_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_SKILL_QUERY_EMBED_CHARS: usize = 4_000;
const MAX_SKILL_INTENT_EMBED_CHARS: usize = 2_000;
const SKILL_EMBED_BATCH_SIZE: usize = 16;
const REPO_SKILLS_CACHE_TTL: Duration = Duration::from_secs(30);
const EMBED_FAILURE_BACKOFF: Duration = Duration::from_secs(60);

type RepoRootResolver = Arc<dyn Fn(&str) -> Option<PathBuf> + Send + Sync>;

/// Returns the default [`TtlCacheConfig`] for the skill query-embedding cache.
#[must_use]
pub fn default_skill_query_embedding_cache_config() -> TtlCacheConfig {
    TtlCacheConfig {
        namespace: SKILL_QUERY_EMBEDDING_CACHE_NAMESPACE.to_string(),
        schema_version: SKILL_QUERY_EMBEDDING_CACHE_SCHEMA_VERSION,
        default_ttl: SKILL_QUERY_EMBEDDING_CACHE_DEFAULT_TTL,
        max_entries_per_project: SKILL_QUERY_EMBEDDING_CACHE_MAX_PER_PROJECT,
        max_total_entries: SKILL_QUERY_EMBEDDING_CACHE_MAX_TOTAL,
        max_entry_bytes: MAX_CACHE_ENTRY_BYTES,
    }
}

/// Deterministic, secret-free cache key for a redacted, truncated skill query.
#[must_use]
pub fn skill_query_embedding_cache_key(
    provider: &str,
    model: &str,
    redacted_truncated_query: &str,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(provider.as_bytes());
    hasher.update([0_u8]);
    hasher.update(model.as_bytes());
    hasher.update([0_u8]);
    hasher.update(redacted_truncated_query.as_bytes());
    hex::encode(hasher.finalize())
}

fn normalize_slug(raw: &str) -> String {
    raw.trim().to_ascii_lowercase()
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    text.chars().take(max_chars).collect()
}

/// Every skill in effect for a project (admin + trusted repo + Hub-global) with per-project
/// overrides applied. Same-name shadowed skills are kept so clients can show them as suppressed;
/// evaluation deduplicates with [`dedupe_by_precedence`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectiveSkills {
    /// Project slug.
    pub project_slug: String,
    /// Project default branch.
    pub default_branch: String,
    /// Trusted git ref read for repo skills.
    pub repo_ref: Option<String>,
    /// Commit SHA of `repo_ref`.
    pub repo_commit_sha: Option<String>,
    /// Non-fatal repo inspection diagnostic.
    pub repo_error: Option<String>,
    /// Per-file repo skill warnings.
    pub warnings: Vec<String>,
    /// Combined skills (admin, then repo, then Hub-global).
    pub skills: Vec<ProjectSkill>,
}

/// Result of a skill (re-)index pass (`POST /api/projects/{slug}/skills/reindex`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillReindexSummary {
    /// Skill intent vectors newly embedded.
    pub embedded: usize,
    /// Triggered skills whose vectors were already current (or that could not be embedded
    /// because the provider is lexical-only).
    pub skipped: usize,
    /// Skills whose embedding failed.
    pub failed: usize,
    /// `"cosine"` or `"deterministic_only"`.
    pub mode: String,
}

/// One simulated or live turn evaluated by [`SkillEngine::evaluate`].
#[derive(Debug, Clone, Default)]
pub struct SkillTurnInput {
    /// Turn text.
    pub query: String,
    /// Turn mode (`None` matches every mode filter).
    pub mode: Option<SkillMode>,
    /// Touched repository paths.
    pub touched_paths: Vec<String>,
    /// Optional cap override (clamped to `1..=10`).
    pub max_triggered: Option<usize>,
    /// Whether `always` skills are listed alongside triggered ones.
    pub include_always: bool,
}

/// Full evaluation result for one turn.
#[derive(Debug, Clone, Default)]
pub struct SkillTriggerEvaluation {
    /// Tester-shaped response (includes `always` skills when requested).
    pub response: SkillTriggerTestResponse,
    /// Fired `triggered` skills only, ranked and capped.
    pub triggered: Vec<SkillTriggerMatch>,
    /// `[TRIGGERED SKILLS]` prompt section for `triggered` (empty when nothing fired).
    pub triggered_prompt_section: String,
    /// Whether this call's query embedding came from the persistent query cache.
    pub cache_hit: bool,
}

#[derive(Debug, Clone, Default)]
struct RepoSkillsSnapshot {
    repo_ref: Option<String>,
    repo_commit_sha: Option<String>,
    error: Option<String>,
    warnings: Vec<String>,
    skills: Vec<ProjectSkill>,
}

#[derive(Debug, Clone)]
struct CachedRepoSkills {
    loaded_at: Instant,
    snapshot: RepoSkillsSnapshot,
}

/// Project-isolated skill trigger engine.
pub struct SkillEngine {
    store: Arc<dyn BridgeStore>,
    registry: Arc<EmbeddingProviderRegistry>,
    vectors: SkillVectorCache,
    query_embedding_cache: Arc<PersistentTtlCache<Vec<f32>>>,
    registry_source: Option<Arc<dyn SkillRegistrySource>>,
    pinned_registry_loader: Option<Arc<PinnedGitSkillRegistryLoader>>,
    repo_root_resolver: Option<RepoRootResolver>,
    repo_cache: RwLock<HashMap<String, CachedRepoSkills>>,
    inflight: Mutex<HashSet<String>>,
    embed_failures: Mutex<HashMap<String, Instant>>,
}

impl std::fmt::Debug for SkillEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SkillEngine")
            .field("registry", &self.registry)
            .field("query_embedding_cache", &self.query_embedding_cache)
            .finish_non_exhaustive()
    }
}

impl SkillEngine {
    /// Creates a [`SkillEngine`] sharing the Hub's embedding `registry`, with an in-memory
    /// query-embedding cache (see [`Self::with_cache_persistence`]).
    #[must_use]
    pub fn new(store: Arc<dyn BridgeStore>, registry: Arc<EmbeddingProviderRegistry>) -> Self {
        Self {
            store,
            registry,
            vectors: SkillVectorCache::new(),
            query_embedding_cache: Arc::new(PersistentTtlCache::new(
                default_skill_query_embedding_cache_config(),
                Arc::new(SystemClock),
                Arc::new(InMemoryCachePersistenceStore::new()),
            )),
            registry_source: None,
            pinned_registry_loader: None,
            repo_root_resolver: None,
            repo_cache: RwLock::new(HashMap::new()),
            inflight: Mutex::new(HashSet::new()),
            embed_failures: Mutex::new(HashMap::new()),
        }
    }

    /// Backs the query-embedding cache with an injected [`Clock`] and [`CachePersistenceStore`].
    #[must_use]
    pub fn with_cache_persistence(
        mut self,
        clock: Arc<dyn Clock>,
        persistence: Arc<dyn CachePersistenceStore>,
    ) -> Self {
        self.query_embedding_cache = Arc::new(PersistentTtlCache::new(
            default_skill_query_embedding_cache_config(),
            clock,
            persistence,
        ));
        self
    }

    /// Attaches a custom query-embedding cache.
    #[must_use]
    pub fn with_query_embedding_cache(mut self, cache: Arc<PersistentTtlCache<Vec<f32>>>) -> Self {
        self.query_embedding_cache = cache;
        self
    }

    /// Attaches a [`SkillRegistrySource`] implementation (e.g. a mock/fake in tests).
    #[must_use]
    pub fn with_registry_source(mut self, source: Arc<dyn SkillRegistrySource>) -> Self {
        self.registry_source = Some(source);
        self.pinned_registry_loader = None;
        self
    }

    /// Attaches a concrete [`PinnedGitSkillRegistryLoader`] as both the [`SkillRegistrySource`]
    /// and the lifecycle-managed external registry cache/mirror owner.
    #[must_use]
    pub fn with_pinned_registry_loader(
        mut self,
        loader: Arc<PinnedGitSkillRegistryLoader>,
    ) -> Self {
        self.registry_source = Some(Arc::clone(&loader) as Arc<dyn SkillRegistrySource>);
        self.pinned_registry_loader = Some(loader);
        self
    }

    /// Returns the attached [`SkillRegistrySource`], if configured.
    #[must_use]
    pub fn registry_source(&self) -> Option<Arc<dyn SkillRegistrySource>> {
        self.registry_source.clone()
    }

    /// Returns the attached [`PinnedGitSkillRegistryLoader`], if configured.
    #[must_use]
    pub fn pinned_registry_loader(&self) -> Option<Arc<PinnedGitSkillRegistryLoader>> {
        self.pinned_registry_loader.clone()
    }

    /// Returns the external skill registry persistent TTL cache when backed by a
    /// [`PinnedGitSkillRegistryLoader`].
    #[must_use]
    pub fn external_registry_cache(&self) -> Option<Arc<PersistentTtlCache<Vec<ProjectSkill>>>> {
        self.pinned_registry_loader.as_ref().map(|l| l.cache())
    }

    /// Returns whether local `file://` external skill registry URLs are permitted.
    #[must_use]
    pub fn allow_local_file_registry_urls(&self) -> bool {
        self.pinned_registry_loader
            .as_ref()
            .is_some_and(|l| l.allow_local_file_urls())
    }

    /// Invalidates cached skills for `registry` in RAM and persisted storage.
    pub async fn invalidate_registry_cache(&self, registry: &ExternalSkillRegistry) {
        if let Some(ref loader) = self.pinned_registry_loader {
            loader.invalidate_registry(registry).await;
        }
    }

    /// Removes the local bare mirror directory for `registry_id`, if backed by a pinned loader.
    pub async fn remove_registry_mirror(&self, registry_id: &str) {
        if let Some(ref loader) = self.pinned_registry_loader {
            loader.remove_mirror(registry_id).await;
        }
    }

    /// Forces a fresh pinned git fetch for registry `registry_id`, records sync telemetry in the
    /// store, and triggers background re-embedding for affected projects.
    ///
    /// # Errors
    /// Returns [`BridgeError::NotFound`] if the registry does not exist, [`BridgeError::InvalidInput`]
    /// if policy validation fails, or any git/store error.
    pub async fn sync_registry(
        self: &Arc<Self>,
        registry_id: &str,
    ) -> BridgeResult<SkillRegistrySyncOutcome> {
        let clean_id = registry_id.trim();
        let registry = self
            .store
            .get_skill_registry(clean_id)
            .await?
            .ok_or_else(|| BridgeError::NotFound(format!("skill registry '{clean_id}'")))?;
        if !self.allow_local_file_registry_urls() && is_local_file_repo_url(&registry.repo_url) {
            return Err(BridgeError::InvalidInput(
                "local file:// external skill registry URLs are disabled by Hub security policy"
                    .to_string(),
            ));
        }
        let source = self.registry_source.as_ref().ok_or_else(|| {
            BridgeError::Storage("external skill registry loader is not configured".to_string())
        })?;

        let target_slug = registry
            .project_slug
            .as_deref()
            .unwrap_or(HUB_GLOBAL_SKILL_SCOPE);
        let synced_at = jiff::Timestamp::now().to_string();

        match source
            .load_registry_skills(&registry, target_slug, true)
            .await
        {
            Ok((skills, warnings, cache_hit)) => {
                let skill_count = skills.len();
                self.store
                    .record_skill_registry_sync(&registry.id, &synced_at, skill_count, None)
                    .await?;
                let scope = (!registry.is_global)
                    .then_some(registry.project_slug.as_deref())
                    .flatten();
                self.on_skill_mutated(scope);
                Ok(SkillRegistrySyncOutcome {
                    registry_id: registry.id,
                    pinned_commit_sha: registry.pinned_commit_sha,
                    skill_count,
                    warnings,
                    cache_hit,
                    synced_at,
                })
            }
            Err(err) => {
                let _ = self
                    .store
                    .record_skill_registry_sync(
                        &registry.id,
                        &synced_at,
                        registry.cached_skill_count,
                        Some(&err.to_string()),
                    )
                    .await;
                Err(err)
            }
        }
    }

    /// Attaches the Hub's `project_slug -> repo_root` resolver.
    #[must_use]
    pub fn with_repo_root_resolver<F>(mut self, resolver: F) -> Self
    where
        F: Fn(&str) -> Option<PathBuf> + Send + Sync + 'static,
    {
        self.repo_root_resolver = Some(Arc::new(resolver));
        self
    }

    /// The persistent query-embedding cache (for lifecycle registration and stats).
    #[must_use]
    pub fn query_embedding_cache(&self) -> Arc<PersistentTtlCache<Vec<f32>>> {
        Arc::clone(&self.query_embedding_cache)
    }

    /// The dedicated skill vector cache.
    #[must_use]
    pub const fn vector_cache(&self) -> &SkillVectorCache {
        &self.vectors
    }

    /// The shared embedding provider registry.
    #[must_use]
    pub fn embedding_registry(&self) -> Arc<EmbeddingProviderRegistry> {
        Arc::clone(&self.registry)
    }

    /// Resolves the project's embedding provider (project memory settings override, else the
    /// Hub default, e.g. Ollama `nomic-embed-text`).
    pub async fn resolve_provider(&self, project_slug: &str) -> Arc<dyn EmbeddingProvider> {
        match self.store.get_memory_settings(project_slug).await {
            Ok(settings) => self.registry.resolve_for_settings(&settings),
            Err(_) => self.registry.default_provider(),
        }
    }

    fn repo_root_for(&self, project: &Project) -> Result<PathBuf, String> {
        if let Some(path) = self
            .repo_root_resolver
            .as_ref()
            .and_then(|resolve| resolve(&project.slug))
            && path.is_absolute()
            && path.join(".git").exists()
        {
            return Ok(path);
        }
        for raw in &project.codepaths {
            let trimmed = raw.trim();
            if trimmed.is_empty() || trimmed.contains("://") {
                continue;
            }
            let candidate = PathBuf::from(trimmed);
            if candidate.is_absolute() && candidate.join(".git").exists() {
                return Ok(candidate);
            }
        }
        Err(format!(
            "project '{}' has no local git repository path configured (set repo_path in \
             dispatch.toml or add an absolute local checkout path to project.codepaths)",
            project.slug
        ))
    }

    async fn load_repo_skills(&self, project: &Project, refresh: bool) -> RepoSkillsSnapshot {
        let slug = normalize_slug(&project.slug);
        if !refresh
            && let Some(cached) = self
                .repo_cache
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .get(&slug)
            && cached.loaded_at.elapsed() < REPO_SKILLS_CACHE_TTL
        {
            return cached.snapshot.clone();
        }
        let snapshot = match self.repo_root_for(project) {
            Ok(dir) => {
                let outcome =
                    load_trusted_repo_skills(&dir, &slug, project.default_branch.trim(), refresh)
                        .await;
                RepoSkillsSnapshot {
                    repo_ref: outcome.repo_ref,
                    repo_commit_sha: outcome.repo_commit_sha,
                    error: outcome.error,
                    warnings: outcome.warnings,
                    skills: outcome.skills,
                }
            }
            Err(msg) => RepoSkillsSnapshot {
                error: Some(msg),
                ..RepoSkillsSnapshot::default()
            },
        };
        self.repo_cache
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(
                slug,
                CachedRepoSkills {
                    loaded_at: Instant::now(),
                    snapshot: snapshot.clone(),
                },
            );
        snapshot
    }

    /// Drops the cached trusted repo skills for `project_slug`.
    pub fn invalidate_repo_skills(&self, project_slug: &str) {
        self.repo_cache
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&normalize_slug(project_slug));
    }

    /// Loads every skill in effect for `project_slug`: project admin skills, trusted
    /// default-branch `.bridge/skills/` skills (`refresh_repo` fetches origin first), and
    /// Hub-global skills, with `project_skill_overrides` applied.
    ///
    /// # Errors
    /// Returns [`BridgeError::NotFound`] for an unknown project, or any store error.
    pub async fn load_effective_skills(
        &self,
        project_slug: &str,
        refresh_repo: bool,
    ) -> BridgeResult<EffectiveSkills> {
        let slug = normalize_slug(project_slug);
        let project = self
            .store
            .get_project(&slug)
            .await?
            .ok_or_else(|| BridgeError::NotFound(format!("project '{slug}'")))?;
        let admin = self.store.list_project_skills(Some(&slug)).await?;
        let repo = self.load_repo_skills(&project, refresh_repo).await;
        let global = self.store.list_global_skills().await?;
        let overrides = self.store.list_project_skill_overrides(&slug).await?;
        let mut warnings = repo.warnings;
        let mut external = Vec::new();
        if let Some(ref source) = self.registry_source {
            let mut registries = self.store.list_skill_registries(Some(&slug), true).await?;
            registries.sort_by(|a, b| {
                a.is_global
                    .cmp(&b.is_global)
                    .then_with(|| {
                        a.name
                            .to_ascii_lowercase()
                            .cmp(&b.name.to_ascii_lowercase())
                    })
                    .then_with(|| a.id.cmp(&b.id))
            });
            for reg in registries.into_iter().filter(|r| r.enabled) {
                // Never block hot PreTurn or reads on a remote git fetch (`force_refresh = false`).
                match source.load_registry_skills(&reg, &slug, false).await {
                    Ok((reg_skills, reg_warnings, _cache_hit)) => {
                        external.extend(reg_skills);
                        warnings.extend(reg_warnings);
                    }
                    Err(err) => {
                        warnings.push(format!("external registry '{}': {err}", reg.name));
                    }
                }
            }
        }

        let mut skills = admin;
        skills.extend(repo.skills);
        skills.extend(global);
        skills.extend(external);
        apply_project_skill_overrides(&mut skills, &overrides);

        Ok(EffectiveSkills {
            project_slug: slug,
            default_branch: project.default_branch.trim().to_string(),
            repo_ref: repo.repo_ref,
            repo_commit_sha: repo.repo_commit_sha,
            repo_error: repo.error,
            warnings,
            skills,
        })
    }

    /// Effective `triggered` skills that take part in semantic matching (enabled, not opted out,
    /// not shadowed), regardless of turn mode.
    fn indexable_skills(skills: &[ProjectSkill]) -> Vec<&ProjectSkill> {
        dedupe_by_precedence(skills)
            .into_iter()
            .filter(|s| {
                skill_eligible(s, None)
                    && s.activation.mode == SkillActivationMode::Triggered
                    && !s.intent_text().trim().is_empty()
            })
            .collect()
    }

    async fn ensure_hydrated(&self, slug: &str) {
        if self.vectors.is_hydrated(slug) {
            return;
        }
        let token = self.vectors.begin(slug);
        match self.store.list_skill_embeddings(slug).await {
            Ok(records) => {
                let _ = self.vectors.hydrate(&token, records);
            }
            Err(err) => warn!(project = %slug, error = %err, "failed to hydrate skill vectors"),
        }
    }

    fn count_stale(
        &self,
        slug: &str,
        skills: &[&ProjectSkill],
        provider: &dyn EmbeddingProvider,
    ) -> usize {
        skills
            .iter()
            .filter(|s| {
                !self.vectors.has_current(
                    slug,
                    &s.id,
                    provider.name(),
                    provider.model(),
                    &s.effective_intent_hash(),
                )
            })
            .count()
    }

    /// Persists one freshly embedded intent vector to `skill_embeddings` and the vector cache.
    async fn store_skill_vector(
        &self,
        token: &index::SkillVectorEpoch,
        slug: &str,
        provider: &dyn EmbeddingProvider,
        skill: &ProjectSkill,
        hash: &str,
        raw: &[f32],
    ) -> bool {
        if raw.is_empty() || !raw.iter().all(|v| v.is_finite()) {
            return false;
        }
        let vector = l2_normalize(raw);
        let record = SkillEmbeddingRecord {
            skill_id: skill.id.clone(),
            project_slug: slug.to_string(),
            provider: provider.name().to_string(),
            model: provider.model().to_string(),
            dims: vector.len(),
            intent_hash: hash.to_string(),
            vector_bytes: encode_vector_f32(&vector),
            updated_at: String::new(),
        };
        if let Err(err) = self.store.upsert_skill_embedding(record).await {
            warn!(project = %slug, skill_id = %skill.id, error = %err, "failed to persist skill embedding");
            return false;
        }
        let _ = self.vectors.upsert(
            token,
            SkillVectorEntry {
                skill_id: skill.id.clone(),
                provider: provider.name().to_string(),
                model: provider.model().to_string(),
                intent_hash: hash.to_string(),
                vector,
            },
        );
        true
    }

    /// Embeds the intent text (`name + description + semantic_phrases`) of every effective
    /// `triggered` skill whose vector is missing or stale for the active `(provider, model)`,
    /// persisting to `skill_embeddings` and updating the [`SkillVectorCache`].
    pub async fn embed_project_skills(
        &self,
        project_slug: &str,
        skills: &[ProjectSkill],
        provider: &dyn EmbeddingProvider,
    ) -> SkillReindexSummary {
        let slug = normalize_slug(project_slug);
        let candidates = Self::indexable_skills(skills);
        if provider.is_lexical_only() {
            return SkillReindexSummary {
                skipped: candidates.len(),
                mode: EMBEDDING_MODE_DETERMINISTIC_ONLY.to_string(),
                ..SkillReindexSummary::default()
            };
        }
        self.ensure_hydrated(&slug).await;
        let token = self.vectors.begin(&slug);
        let (provider_name, model) = (provider.name().to_string(), provider.model().to_string());
        let stale: Vec<(&ProjectSkill, String)> = candidates
            .iter()
            .map(|s| (*s, s.effective_intent_hash()))
            .filter(|(s, hash)| {
                !self
                    .vectors
                    .has_current(&slug, &s.id, &provider_name, &model, hash)
            })
            .collect();
        let mut summary = SkillReindexSummary {
            skipped: candidates.len() - stale.len(),
            ..SkillReindexSummary::default()
        };
        for chunk in stale.chunks(SKILL_EMBED_BATCH_SIZE) {
            let texts: Vec<String> = chunk
                .iter()
                .map(|(s, _)| {
                    truncate_chars(
                        redact_secrets(&s.intent_text()).trim(),
                        MAX_SKILL_INTENT_EMBED_CHARS,
                    )
                })
                .collect();
            let vectors = match tokio::time::timeout(
                SKILL_INTENT_EMBED_TIMEOUT,
                provider.embed_batch(&texts),
            )
            .await
            {
                Ok(Ok(vectors)) if vectors.len() == chunk.len() => vectors,
                Ok(Ok(_)) => {
                    warn!(project = %slug, "skill embedding batch returned a mismatched count");
                    summary.failed += chunk.len();
                    continue;
                }
                Ok(Err(err)) => {
                    debug!(project = %slug, error = %err, "skill intent embedding failed");
                    summary.failed += chunk.len();
                    continue;
                }
                Err(_) => {
                    warn!(project = %slug, "skill intent embedding timed out");
                    summary.failed += chunk.len();
                    continue;
                }
            };
            for ((skill, hash), raw) in chunk.iter().zip(vectors) {
                let stored = self
                    .store_skill_vector(&token, &slug, provider, skill, hash, &raw)
                    .await;
                if stored {
                    summary.embedded += 1;
                } else {
                    summary.failed += 1;
                }
            }
        }
        summary.mode = if summary.failed > 0 && summary.embedded + summary.skipped == 0 {
            EMBEDDING_MODE_DETERMINISTIC_ONLY
        } else {
            EMBEDDING_MODE_COSINE
        }
        .to_string();
        summary
    }

    /// Re-indexes `project_slug`: embeds missing/stale triggered skill vectors and prunes
    /// `skill_embeddings` rows for skills no longer in effect.
    ///
    /// # Errors
    /// Returns [`BridgeError::NotFound`] for an unknown project, or any store error.
    pub async fn reindex_project_skills(
        &self,
        project_slug: &str,
    ) -> BridgeResult<SkillReindexSummary> {
        let slug = normalize_slug(project_slug);
        let effective = self.load_effective_skills(&slug, false).await?;
        let provider = self.resolve_provider(&slug).await;
        let summary = self
            .embed_project_skills(&slug, &effective.skills, provider.as_ref())
            .await;
        let keep: BTreeSet<&str> = Self::indexable_skills(&effective.skills)
            .into_iter()
            .map(|s| s.id.as_str())
            .collect();
        if let Ok(rows) = self.store.list_skill_embeddings(&slug).await {
            for row in rows.iter().filter(|r| !keep.contains(r.skill_id.as_str())) {
                let _ = self
                    .store
                    .delete_skill_embedding(&slug, &row.skill_id)
                    .await;
            }
        }
        self.record_embed_outcome(&slug, &summary);
        Ok(summary)
    }

    pub(crate) fn record_embed_outcome(&self, slug: &str, summary: &SkillReindexSummary) {
        let mut guard = self
            .embed_failures
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if summary.failed > 0 {
            guard.insert(slug.to_string(), Instant::now());
        } else {
            guard.remove(slug);
        }
    }

    fn in_failure_backoff(&self, slug: &str) -> bool {
        self.embed_failures
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(slug)
            .is_some_and(|at| at.elapsed() < EMBED_FAILURE_BACKOFF)
    }

    /// Handles a skill or override mutation: invalidates the affected project's vector cache
    /// (every project's when `project_slug` is `None`, i.e. a Hub-global skill changed) and
    /// re-embeds stale triggered skills in the background.
    pub fn on_skill_mutated(self: &Arc<Self>, project_slug: Option<&str>) {
        let targets = if let Some(slug) = project_slug.map(normalize_slug).filter(|s| !s.is_empty())
        {
            self.vectors.invalidate_project(&slug);
            vec![slug]
        } else {
            let hydrated = self.vectors.hydrated_projects();
            self.vectors.invalidate_all();
            hydrated
        };
        {
            let mut failures = self
                .embed_failures
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if project_slug.is_none() {
                failures.clear();
            }
            for slug in &targets {
                failures.remove(slug);
            }
        }
        for slug in targets {
            self.spawn_background_index(slug);
        }
    }

    fn spawn_background_index(self: &Arc<Self>, slug: String) {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        if self.in_failure_backoff(&slug) {
            return;
        }
        {
            let mut inflight = self.inflight.lock().unwrap_or_else(PoisonError::into_inner);
            if !inflight.insert(slug.clone()) {
                return;
            }
        }
        let engine = Arc::clone(self);
        handle.spawn(async move {
            let outcome = async {
                let effective = engine.load_effective_skills(&slug, false).await?;
                let provider = engine.resolve_provider(&slug).await;
                Ok::<_, BridgeError>(
                    engine
                        .embed_project_skills(&slug, &effective.skills, provider.as_ref())
                        .await,
                )
            }
            .await;
            match outcome {
                Ok(summary) => engine.record_embed_outcome(&slug, &summary),
                Err(err) => {
                    debug!(project = %slug, error = %err, "background skill indexing skipped");
                }
            }
            engine
                .inflight
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&slug);
        });
    }

    async fn embed_query(
        &self,
        slug: &str,
        provider: &dyn EmbeddingProvider,
        query: &str,
    ) -> Option<(Vec<f32>, bool)> {
        let redacted = redact_secrets(query.trim());
        let bounded = truncate_chars(redacted.trim(), MAX_SKILL_QUERY_EMBED_CHARS);
        if bounded.is_empty() {
            return None;
        }
        let key = skill_query_embedding_cache_key(provider.name(), provider.model(), &bounded);
        if let Some(cached) = self.query_embedding_cache.get(slug, &key) {
            return Some((cached, true));
        }
        let token = self.query_embedding_cache.begin_load(slug);
        let inputs = vec![bounded];
        let raw = match tokio::time::timeout(
            SKILL_QUERY_EMBED_TIMEOUT,
            provider.embed_batch(&inputs),
        )
        .await
        {
            Ok(Ok(mut vectors)) => vectors.pop().filter(|v| !v.is_empty())?,
            Ok(Err(err)) => {
                debug!(provider = %provider.name(), error = %err, "skill query embedding failed; deterministic triggers only");
                return None;
            }
            Err(_) => {
                debug!(provider = %provider.name(), "skill query embedding timed out; deterministic triggers only");
                return None;
            }
        };
        if !raw.iter().all(|v| v.is_finite()) {
            return None;
        }
        let normalized = l2_normalize(&raw);
        let _ =
            self.query_embedding_cache
                .commit_loaded(&token, slug, key, normalized.clone(), None);
        Some((normalized, false))
    }
}
