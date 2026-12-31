//! Per-project in-memory L2-normalized `f32` vector index cache for exact cosine search.
//!
//! Strictly pure safe Rust (`#![forbid(unsafe_code)]`) with zero heap allocations inside the
//! dot-product scoring loop. Vectors are lazily hydrated per project from `SQLite` on first
//! recall and updated incrementally on memory mutations.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::mem::size_of;
use std::sync::RwLock;

use bridge_core::{BridgeResult, BridgeStore, MemoryEmbeddingRecord, l2_normalize};

/// Single pre-decoded, L2-normalized embedding entry stored in [`ProjectVectorIndex`].
#[derive(Debug, Clone)]
pub struct VectorEntry {
    /// Owning memory identifier.
    pub memory_id: String,
    /// Embedding provider identifier (normalized lowercase).
    pub provider: String,
    /// Embedding model identifier.
    pub model: String,
    /// Expected dimensionality (`vector.len()`).
    pub dims: usize,
    /// Memory `content_hash` when this vector was generated.
    pub content_hash: String,
    /// L2-normalized `f32` embedding vector.
    pub vector: Vec<f32>,
}

impl VectorEntry {
    /// Constructs a [`VectorEntry`] from a persisted [`MemoryEmbeddingRecord`], defensively
    /// ensuring L2 unit normalization.
    #[must_use]
    pub fn from_record(record: MemoryEmbeddingRecord) -> Self {
        let vector = ensure_unit_norm(record.vector);
        let dims = vector.len();
        Self {
            memory_id: record.memory_id,
            provider: record.provider.trim().to_ascii_lowercase(),
            model: record.model.trim().to_string(),
            dims,
            content_hash: record.content_hash,
            vector,
        }
    }

    fn estimated_heap_bytes(&self) -> usize {
        self.memory_id.capacity()
            + self.provider.capacity()
            + self.model.capacity()
            + self.content_hash.capacity()
            + self.vector.capacity().saturating_mul(size_of::<f32>())
    }
}

/// Ensures `vector` is L2-normalized without reallocating when already within tolerance.
fn ensure_unit_norm(vector: Vec<f32>) -> Vec<f32> {
    if vector.is_empty() {
        return vector;
    }
    let mut norm_sq = 0.0_f64;
    for &v in &vector {
        if !v.is_finite() {
            return vec![0.0_f32; vector.len()];
        }
        let d = f64::from(v);
        norm_sq += d * d;
    }
    if norm_sq == 0.0 || !norm_sq.is_finite() {
        return vec![0.0_f32; vector.len()];
    }
    if (norm_sq - 1.0).abs() <= 1e-3 {
        vector
    } else {
        l2_normalize(&vector)
    }
}

/// Tight, zero-allocation, auto-vectorizable inner dot product for equal-length L2-normalized
/// `f32` slices.
#[inline]
#[must_use]
pub fn dot_product_normalized(lhs: &[f32], rhs: &[f32]) -> f64 {
    if lhs.is_empty() || lhs.len() != rhs.len() {
        return 0.0;
    }
    let mut s0 = 0.0_f32;
    let mut s1 = 0.0_f32;
    let mut s2 = 0.0_f32;
    let mut s3 = 0.0_f32;

    let (lhs_chunks, lhs_rem) = lhs.as_chunks::<4>();
    let (rhs_chunks, rhs_rem) = rhs.as_chunks::<4>();

    for (a, b) in lhs_chunks.iter().zip(rhs_chunks.iter()) {
        s0 += a[0] * b[0];
        s1 += a[1] * b[1];
        s2 += a[2] * b[2];
        s3 += a[3] * b[3];
    }

    let mut tail = 0.0_f32;
    for (&a, &b) in lhs_rem.iter().zip(rhs_rem.iter()) {
        tail += a * b;
    }

    let sum = (s0 + s1) + (s2 + s3) + tail;
    if sum.is_finite() {
        f64::from(sum).clamp(-1.0, 1.0)
    } else {
        0.0
    }
}

/// Contiguous per-project vector index supporting O(1) incremental updates and exact cosine top-N.
#[derive(Debug, Default, Clone)]
pub struct ProjectVectorIndex {
    entries: Vec<VectorEntry>,
    by_id: HashMap<String, usize>,
}

impl ProjectVectorIndex {
    /// Creates an empty [`ProjectVectorIndex`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of vectors currently indexed.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` when no vectors are indexed.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Inserts or replaces a [`VectorEntry`], defensively ensuring L2 normalization.
    pub fn upsert(&mut self, mut entry: VectorEntry) {
        entry.provider = entry.provider.trim().to_ascii_lowercase();
        entry.model = entry.model.trim().to_string();
        entry.vector = ensure_unit_norm(entry.vector);
        entry.dims = entry.vector.len();

        if let Some(&idx) = self.by_id.get(&entry.memory_id)
            && let Some(slot) = self.entries.get_mut(idx)
        {
            *slot = entry;
            return;
        }
        let idx = self.entries.len();
        self.by_id.insert(entry.memory_id.clone(), idx);
        self.entries.push(entry);
    }

    /// Removes `memory_id` in O(1) via swap-remove. Returns `true` if an entry existed.
    pub fn remove(&mut self, memory_id: &str) -> bool {
        let Some(idx) = self.by_id.remove(memory_id) else {
            return false;
        };
        self.entries.swap_remove(idx);
        if let Some(moved) = self.entries.get(idx) {
            self.by_id.insert(moved.memory_id.clone(), idx);
        }
        true
    }

    /// Performs exact cosine top-N search against all vectors matching `model` and `query_vec.len()`.
    ///
    /// Both `query_vec` and indexed vectors are expected to be L2-normalized. Returns
    /// `(memory_id, cosine_similarity)` sorted descending by similarity, with `memory_id` ascending
    /// as a deterministic tie-breaker.
    #[must_use]
    pub fn search_cosine(
        &self,
        query_vec: &[f32],
        model: &str,
        top_n: usize,
    ) -> Vec<(String, f64)> {
        if top_n == 0 || query_vec.is_empty() || !query_vec.iter().all(|v| v.is_finite()) {
            return Vec::new();
        }
        let dims = query_vec.len();
        let wanted_model = model.trim();
        let mut scored: Vec<(usize, f64)> = Vec::new();

        for (idx, entry) in self.entries.iter().enumerate() {
            if entry.dims != dims || entry.model != wanted_model {
                continue;
            }
            let score = dot_product_normalized(query_vec, &entry.vector);
            scored.push((idx, score));
        }

        self.finalize_top_n(scored, top_n)
    }

    /// Performs exact cosine top-N search restricted to entries matching `(provider, model)` and
    /// whose `content_hash` matches `expected_hashes[memory_id]`.
    #[must_use]
    pub fn search_cosine_filtered(
        &self,
        query_vec: &[f32],
        provider: &str,
        model: &str,
        expected_hashes: &HashMap<&str, &str>,
        top_n: usize,
    ) -> Vec<(String, f64)> {
        if top_n == 0
            || query_vec.is_empty()
            || expected_hashes.is_empty()
            || !query_vec.iter().all(|v| v.is_finite())
        {
            return Vec::new();
        }
        let dims = query_vec.len();
        let wanted_provider = provider.trim().to_ascii_lowercase();
        let wanted_model = model.trim();
        let mut scored: Vec<(usize, f64)> = Vec::new();

        for (idx, entry) in self.entries.iter().enumerate() {
            if entry.dims != dims
                || entry.model != wanted_model
                || entry.provider != wanted_provider
            {
                continue;
            }
            let Some(&expected_hash) = expected_hashes.get(entry.memory_id.as_str()) else {
                continue;
            };
            if entry.content_hash != expected_hash {
                continue;
            }
            let score = dot_product_normalized(query_vec, &entry.vector);
            scored.push((idx, score));
        }

        self.finalize_top_n(scored, top_n)
    }

    /// Performs exact cosine top-N search restricted to entries matching `(provider, model)` and
    /// satisfying `predicate(memory_id, content_hash)` without allocating a filter map per query.
    #[must_use]
    pub fn search_cosine_matching<F>(
        &self,
        query_vec: &[f32],
        provider: &str,
        model: &str,
        top_n: usize,
        mut predicate: F,
    ) -> Vec<(String, f64)>
    where
        F: FnMut(&str, &str) -> bool,
    {
        if top_n == 0 || query_vec.is_empty() || !query_vec.iter().all(|v| v.is_finite()) {
            return Vec::new();
        }
        let dims = query_vec.len();
        let wanted_provider = provider.trim().to_ascii_lowercase();
        let wanted_model = model.trim();
        let mut scored: Vec<(usize, f64)> = Vec::new();

        for (idx, entry) in self.entries.iter().enumerate() {
            if entry.dims != dims
                || entry.model != wanted_model
                || entry.provider != wanted_provider
            {
                continue;
            }
            if !predicate(entry.memory_id.as_str(), entry.content_hash.as_str()) {
                continue;
            }
            let score = dot_product_normalized(query_vec, &entry.vector);
            scored.push((idx, score));
        }

        self.finalize_top_n(scored, top_n)
    }

    /// Counts indexed entries matching `(provider, model)` and current `expected_hashes`.
    #[must_use]
    pub fn count_matching(
        &self,
        provider: &str,
        model: &str,
        expected_hashes: &HashMap<&str, &str>,
    ) -> usize {
        let wanted_provider = provider.trim().to_ascii_lowercase();
        let wanted_model = model.trim();
        self.entries
            .iter()
            .filter(|entry| {
                entry.provider == wanted_provider
                    && entry.model == wanted_model
                    && expected_hashes
                        .get(entry.memory_id.as_str())
                        .is_some_and(|&expected| expected == entry.content_hash)
            })
            .count()
    }

    /// Returns `true` when `memory_id` is already indexed with matching `(provider, model, content_hash)`.
    #[must_use]
    pub fn has_matching(
        &self,
        memory_id: &str,
        provider: &str,
        model: &str,
        content_hash: &str,
    ) -> bool {
        let wanted_provider = provider.trim().to_ascii_lowercase();
        let wanted_model = model.trim();
        self.by_id
            .get(memory_id)
            .and_then(|&idx| self.entries.get(idx))
            .is_some_and(|entry| {
                entry.provider == wanted_provider
                    && entry.model == wanted_model
                    && entry.content_hash == content_hash
            })
    }

    /// Estimates resident heap + inline memory footprint in bytes for observability and benchmarks.
    #[must_use]
    pub fn estimated_bytes(&self) -> usize {
        let entries_inline = self
            .entries
            .capacity()
            .saturating_mul(size_of::<VectorEntry>());
        let entries_heap: usize = self
            .entries
            .iter()
            .map(VectorEntry::estimated_heap_bytes)
            .sum();
        let map_buckets = self
            .by_id
            .capacity()
            .saturating_mul(size_of::<String>() + size_of::<usize>() + size_of::<usize>());
        let map_keys: usize = self.by_id.keys().map(String::capacity).sum();
        size_of::<Self>() + entries_inline + entries_heap + map_buckets + map_keys
    }

    fn finalize_top_n(&self, mut scored: Vec<(usize, f64)>, top_n: usize) -> Vec<(String, f64)> {
        let cmp = |&(idx_a, score_a): &(usize, f64), &(idx_b, score_b): &(usize, f64)| {
            score_b
                .partial_cmp(&score_a)
                .unwrap_or(Ordering::Equal)
                .then_with(|| {
                    let id_a = self.entries.get(idx_a).map_or("", |e| e.memory_id.as_str());
                    let id_b = self.entries.get(idx_b).map_or("", |e| e.memory_id.as_str());
                    id_a.cmp(id_b)
                })
        };
        if scored.len() > top_n {
            scored.select_nth_unstable_by(top_n, cmp);
            scored.truncate(top_n);
        }
        scored.sort_by(cmp);
        scored
            .into_iter()
            .filter_map(|(idx, score)| {
                self.entries
                    .get(idx)
                    .map(|entry| (entry.memory_id.clone(), score))
            })
            .collect()
    }
}

#[derive(Debug, Default)]
struct ProjectCachePartition {
    loaded_from_store: bool,
    index: ProjectVectorIndex,
}

/// Thread-safe, strictly project-isolated cache of [`ProjectVectorIndex`] instances.
#[derive(Debug, Default)]
pub struct ProjectVectorCache {
    projects: RwLock<HashMap<String, ProjectCachePartition>>,
}

impl ProjectVectorCache {
    /// Creates a new empty [`ProjectVectorCache`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Ensures `project_slug`'s persisted embeddings have been hydrated from `store`.
    ///
    /// # Errors
    /// Returns any storage error from [`BridgeStore::list_memory_embeddings`].
    pub async fn ensure_loaded(
        &self,
        store: &dyn BridgeStore,
        project_slug: &str,
    ) -> BridgeResult<()> {
        let slug = normalize_slug(project_slug);
        if let Ok(guard) = self.projects.read()
            && guard
                .get(&slug)
                .is_some_and(|partition| partition.loaded_from_store)
        {
            return Ok(());
        }

        let records = store.list_memory_embeddings(&slug).await?;
        let mut index = ProjectVectorIndex::new();
        for record in records {
            index.upsert(VectorEntry::from_record(record));
        }

        if let Ok(mut guard) = self.projects.write() {
            guard.insert(
                slug,
                ProjectCachePartition {
                    loaded_from_store: true,
                    index,
                },
            );
        }
        Ok(())
    }

    /// Upserts a single vector into `project_slug`'s in-memory index.
    pub fn upsert(&self, project_slug: &str, entry: VectorEntry) {
        let slug = normalize_slug(project_slug);
        if let Ok(mut guard) = self.projects.write() {
            let partition = guard.entry(slug).or_default();
            partition.index.upsert(entry);
        }
    }

    /// Removes `memory_id` from `project_slug`'s in-memory index.
    pub fn remove(&self, project_slug: &str, memory_id: &str) {
        let slug = normalize_slug(project_slug);
        if let Ok(mut guard) = self.projects.write()
            && let Some(partition) = guard.get_mut(&slug)
        {
            partition.index.remove(memory_id);
        }
    }

    /// Drops the cached index for `project_slug` so the next recall reloads cleanly from `SQLite`.
    pub fn invalidate_project(&self, project_slug: &str) {
        let slug = normalize_slug(project_slug);
        if let Ok(mut guard) = self.projects.write() {
            guard.remove(&slug);
        }
    }

    /// Runs exact cosine top-N search for `project_slug` matching `model`.
    #[must_use]
    pub fn search_cosine(
        &self,
        project_slug: &str,
        query_vec: &[f32],
        model: &str,
        top_n: usize,
    ) -> Vec<(String, f64)> {
        let slug = normalize_slug(project_slug);
        let Ok(guard) = self.projects.read() else {
            return Vec::new();
        };
        guard
            .get(&slug)
            .map_or_else(Vec::new, |p| p.index.search_cosine(query_vec, model, top_n))
    }

    /// Runs exact cosine top-N search for `project_slug` restricted to `(provider, model)` and
    /// active `expected_hashes`.
    #[must_use]
    pub fn search_cosine_filtered(
        &self,
        project_slug: &str,
        query_vec: &[f32],
        provider: &str,
        model: &str,
        expected_hashes: &HashMap<&str, &str>,
        top_n: usize,
    ) -> Vec<(String, f64)> {
        let slug = normalize_slug(project_slug);
        let Ok(guard) = self.projects.read() else {
            return Vec::new();
        };
        guard.get(&slug).map_or_else(Vec::new, |p| {
            p.index
                .search_cosine_filtered(query_vec, provider, model, expected_hashes, top_n)
        })
    }

    /// Runs exact cosine top-N search for `project_slug` restricted to `(provider, model)` and
    /// entries accepted by `predicate(memory_id, content_hash)`.
    #[must_use]
    pub fn search_cosine_matching<F>(
        &self,
        project_slug: &str,
        query_vec: &[f32],
        provider: &str,
        model: &str,
        top_n: usize,
        predicate: F,
    ) -> Vec<(String, f64)>
    where
        F: FnMut(&str, &str) -> bool,
    {
        let slug = normalize_slug(project_slug);
        let Ok(guard) = self.projects.read() else {
            return Vec::new();
        };
        guard.get(&slug).map_or_else(Vec::new, |p| {
            p.index
                .search_cosine_matching(query_vec, provider, model, top_n, predicate)
        })
    }

    /// Counts entries in `project_slug` matching `(provider, model)` and `expected_hashes`.
    #[must_use]
    pub fn count_matching(
        &self,
        project_slug: &str,
        provider: &str,
        model: &str,
        expected_hashes: &HashMap<&str, &str>,
    ) -> usize {
        let slug = normalize_slug(project_slug);
        let Ok(guard) = self.projects.read() else {
            return 0;
        };
        guard.get(&slug).map_or(0, |p| {
            p.index.count_matching(provider, model, expected_hashes)
        })
    }

    /// Returns `true` when `project_slug` already caches a vector for `memory_id` matching
    /// `(provider, model, content_hash)`.
    #[must_use]
    pub fn has_matching(
        &self,
        project_slug: &str,
        memory_id: &str,
        provider: &str,
        model: &str,
        content_hash: &str,
    ) -> bool {
        let slug = normalize_slug(project_slug);
        self.projects
            .read()
            .ok()
            .and_then(|guard| {
                guard.get(&slug).map(|p| {
                    p.index
                        .has_matching(memory_id, provider, model, content_hash)
                })
            })
            .unwrap_or(false)
    }

    /// Returns the number of cached vectors for `project_slug`.
    #[must_use]
    pub fn len_for_project(&self, project_slug: &str) -> usize {
        let slug = normalize_slug(project_slug);
        self.projects
            .read()
            .ok()
            .and_then(|guard| guard.get(&slug).map(|p| p.index.len()))
            .unwrap_or(0)
    }

    /// Returns estimated resident bytes for `project_slug`'s vector index.
    #[must_use]
    pub fn estimated_memory_bytes(&self, project_slug: &str) -> usize {
        let slug = normalize_slug(project_slug);
        self.projects
            .read()
            .ok()
            .and_then(|guard| guard.get(&slug).map(|p| p.index.estimated_bytes()))
            .unwrap_or(0)
    }

    /// Returns total estimated resident bytes across all cached projects.
    #[must_use]
    pub fn total_estimated_memory_bytes(&self) -> usize {
        let Ok(guard) = self.projects.read() else {
            return 0;
        };
        guard
            .values()
            .map(|partition| partition.index.estimated_bytes())
            .sum()
    }
}

fn normalize_slug(slug: &str) -> String {
    slug.trim().to_ascii_lowercase()
}
