//! Dedicated, project-partitioned skill intent vector cache (`SkillVectorCache`).
//!
//! Strict SRP isolation from Project Memory: vectors are hydrated **only** from the
//! `skill_embeddings` table (`BridgeStore::list_skill_embeddings`), never from
//! `memory_embeddings`, and every lookup is keyed by `project_slug` so one project's skill
//! vectors can never answer another project's turn.

use std::collections::{BTreeMap, HashMap};
use std::sync::{PoisonError, RwLock};

use bridge_core::{SkillEmbeddingRecord, decode_vector_f32, l2_normalize};

/// One cached, L2-normalized skill intent vector.
#[derive(Debug, Clone, PartialEq)]
pub struct SkillVectorEntry {
    /// Skill identifier.
    pub skill_id: String,
    /// Embedding provider that produced the vector.
    pub provider: String,
    /// Embedding model that produced the vector.
    pub model: String,
    /// Intent hash the vector was computed from.
    pub intent_hash: String,
    /// L2-normalized vector.
    pub vector: Vec<f32>,
}

impl SkillVectorEntry {
    /// Whether this entry is valid for `(provider, model, intent_hash)`.
    #[must_use]
    pub fn is_current(&self, provider: &str, model: &str, intent_hash: &str) -> bool {
        self.provider == provider && self.model == model && self.intent_hash == intent_hash
    }
}

#[derive(Debug, Default)]
struct ProjectPartition {
    hydrated: bool,
    entries: BTreeMap<String, SkillVectorEntry>,
}

#[derive(Debug, Default)]
struct CacheState {
    partitions: HashMap<String, ProjectPartition>,
    global_epoch: u64,
    project_epochs: HashMap<String, u64>,
}

impl CacheState {
    fn epoch_for(&self, slug: &str) -> (u64, u64) {
        (
            self.global_epoch,
            self.project_epochs.get(slug).copied().unwrap_or(0),
        )
    }
}

/// Invalidation token captured before an async hydration or embedding pass so a concurrent
/// invalidation can never be overwritten by stale in-flight results.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillVectorEpoch {
    slug: String,
    epochs: (u64, u64),
}

/// In-memory, project-partitioned skill intent vector index.
#[derive(Debug, Default)]
pub struct SkillVectorCache {
    state: RwLock<CacheState>,
}

fn normalize_slug(slug: &str) -> String {
    slug.trim().to_ascii_lowercase()
}

/// Dot product of two L2-normalized vectors (cosine similarity), `None` on dimension mismatch.
#[must_use]
pub fn cosine_normalized(lhs: &[f32], rhs: &[f32]) -> Option<f64> {
    if lhs.is_empty() || lhs.len() != rhs.len() {
        return None;
    }
    let dot: f64 = lhs
        .iter()
        .zip(rhs)
        .map(|(a, b)| f64::from(*a) * f64::from(*b))
        .sum();
    dot.is_finite().then_some(dot.clamp(-1.0, 1.0))
}

impl SkillVectorCache {
    /// Creates an empty cache.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, CacheState> {
        self.state.read().unwrap_or_else(PoisonError::into_inner)
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, CacheState> {
        self.state.write().unwrap_or_else(PoisonError::into_inner)
    }

    /// Captures the current invalidation epoch for `project_slug`.
    #[must_use]
    pub fn begin(&self, project_slug: &str) -> SkillVectorEpoch {
        let slug = normalize_slug(project_slug);
        let epochs = self.read().epoch_for(&slug);
        SkillVectorEpoch { slug, epochs }
    }

    /// Whether `project_slug`'s partition has been hydrated from `skill_embeddings`.
    #[must_use]
    pub fn is_hydrated(&self, project_slug: &str) -> bool {
        let slug = normalize_slug(project_slug);
        self.read()
            .partitions
            .get(&slug)
            .is_some_and(|p| p.hydrated)
    }

    /// Hydrates `project_slug` from persisted `skill_embeddings` rows (decoded and
    /// re-normalized). Rows for another project, or with corrupt vectors, are skipped. Returns
    /// the number of loaded vectors, or `None` when `token` went stale.
    pub fn hydrate(
        &self,
        token: &SkillVectorEpoch,
        records: Vec<SkillEmbeddingRecord>,
    ) -> Option<usize> {
        let mut entries = BTreeMap::new();
        for record in records {
            if normalize_slug(&record.project_slug) != token.slug {
                continue;
            }
            let Ok(raw) = decode_vector_f32(&record.vector_bytes) else {
                continue;
            };
            if raw.is_empty() || raw.len() != record.dims {
                continue;
            }
            entries.insert(
                record.skill_id.clone(),
                SkillVectorEntry {
                    skill_id: record.skill_id,
                    provider: record.provider,
                    model: record.model,
                    intent_hash: record.intent_hash,
                    vector: l2_normalize(&raw),
                },
            );
        }
        let mut guard = self.write();
        if guard.epoch_for(&token.slug) != token.epochs {
            return None;
        }
        let loaded = entries.len();
        let partition = guard.partitions.entry(token.slug.clone()).or_default();
        // Keep any vector embedded after the token was minted but before hydration finished.
        for (id, entry) in entries {
            partition.entries.entry(id).or_insert(entry);
        }
        partition.hydrated = true;
        Some(loaded)
    }

    /// Inserts or replaces one vector, unless `token` went stale. Returns whether it was stored.
    pub fn upsert(&self, token: &SkillVectorEpoch, entry: SkillVectorEntry) -> bool {
        let mut guard = self.write();
        if guard.epoch_for(&token.slug) != token.epochs {
            return false;
        }
        guard
            .partitions
            .entry(token.slug.clone())
            .or_default()
            .entries
            .insert(entry.skill_id.clone(), entry);
        true
    }

    /// Whether a vector for `skill_id` exists and is current for `(provider, model, hash)`.
    #[must_use]
    pub fn has_current(
        &self,
        project_slug: &str,
        skill_id: &str,
        provider: &str,
        model: &str,
        intent_hash: &str,
    ) -> bool {
        let slug = normalize_slug(project_slug);
        self.read()
            .partitions
            .get(&slug)
            .and_then(|p| p.entries.get(skill_id))
            .is_some_and(|e| e.is_current(provider, model, intent_hash))
    }

    /// Cosine similarity between `query` and the current vector of `skill_id`, if any.
    #[must_use]
    pub fn cosine(
        &self,
        project_slug: &str,
        skill_id: &str,
        provider: &str,
        model: &str,
        intent_hash: &str,
        query: &[f32],
    ) -> Option<f64> {
        let slug = normalize_slug(project_slug);
        let guard = self.read();
        let entry = guard.partitions.get(&slug)?.entries.get(skill_id)?;
        if !entry.is_current(provider, model, intent_hash) {
            return None;
        }
        cosine_normalized(&entry.vector, query)
    }

    /// Number of vectors cached for `project_slug`.
    #[must_use]
    pub fn len(&self, project_slug: &str) -> usize {
        let slug = normalize_slug(project_slug);
        self.read()
            .partitions
            .get(&slug)
            .map_or(0, |p| p.entries.len())
    }

    /// Slugs of all hydrated project partitions (sorted).
    #[must_use]
    pub fn hydrated_projects(&self) -> Vec<String> {
        let mut out: Vec<String> = self
            .read()
            .partitions
            .iter()
            .filter(|(_, p)| p.hydrated)
            .map(|(slug, _)| slug.clone())
            .collect();
        out.sort();
        out
    }

    /// Drops `project_slug`'s partition and advances its epoch (forcing re-hydration).
    pub fn invalidate_project(&self, project_slug: &str) {
        let slug = normalize_slug(project_slug);
        let mut guard = self.write();
        let epoch = guard.project_epochs.entry(slug.clone()).or_insert(0);
        *epoch = epoch.wrapping_add(1);
        guard.partitions.remove(&slug);
    }

    /// Drops every partition and advances the global epoch (e.g. a Hub-global skill changed).
    pub fn invalidate_all(&self) {
        let mut guard = self.write();
        guard.global_epoch = guard.global_epoch.wrapping_add(1);
        guard.partitions.clear();
    }
}

#[cfg(test)]
mod tests {
    use bridge_core::encode_vector_f32;

    use super::*;

    fn record(slug: &str, id: &str, v: &[f32]) -> SkillEmbeddingRecord {
        SkillEmbeddingRecord {
            skill_id: id.to_string(),
            project_slug: slug.to_string(),
            provider: "p".into(),
            model: "m".into(),
            dims: v.len(),
            intent_hash: "h".into(),
            vector_bytes: encode_vector_f32(v),
            updated_at: String::new(),
        }
    }

    #[test]
    fn hydration_is_project_isolated_and_epoch_guarded() {
        let cache = SkillVectorCache::new();
        let token = cache.begin("Alpha");
        let loaded = cache.hydrate(
            &token,
            vec![
                record("alpha", "s1", &[3.0, 4.0]),
                record("beta", "s2", &[1.0, 0.0]),
            ],
        );
        assert_eq!(loaded, Some(1));
        assert!(cache.is_hydrated("alpha"));
        assert!(!cache.is_hydrated("beta"));
        let cos = cache.cosine("alpha", "s1", "p", "m", "h", &[0.6, 0.8]);
        assert!(cos.is_some_and(|c| (c - 1.0).abs() < 1e-6));
        assert_eq!(cache.cosine("beta", "s2", "p", "m", "h", &[1.0, 0.0]), None);
        assert_eq!(
            cache.cosine("alpha", "s1", "p", "other", "h", &[0.6, 0.8]),
            None
        );
        assert!(!cache.has_current("alpha", "s1", "p", "m", "stale"));

        let stale = cache.begin("alpha");
        cache.invalidate_project("alpha");
        assert!(!cache.upsert(
            &stale,
            SkillVectorEntry {
                skill_id: "s3".into(),
                provider: "p".into(),
                model: "m".into(),
                intent_hash: "h".into(),
                vector: vec![1.0],
            }
        ));
        assert_eq!(cache.len("alpha"), 0);
        let fresh = cache.begin("alpha");
        cache.invalidate_all();
        assert_eq!(cache.hydrate(&fresh, Vec::new()), None);
        assert_eq!(cache.hydrated_projects(), Vec::<String>::new());
    }

    #[test]
    fn cosine_rejects_dimension_mismatch() {
        assert_eq!(cosine_normalized(&[1.0], &[1.0, 0.0]), None);
        assert_eq!(cosine_normalized(&[], &[]), None);
    }
}
