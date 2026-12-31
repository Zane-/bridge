//! Full-scale release performance benchmark sweep (`100`, `1,000`, `5,000`, `10,000` memories)
//! and live Ollama `nomic-embed-text` empirical retrieval quality & deduplication evaluation.
//!
//! Run on demand in Release mode:
//! `cargo test --release -p bridge-server --test memory_benchmarks -- --ignored --nocapture`

mod memory_corpus;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context, Result, ensure};
use async_trait::async_trait;
use bridge_core::{
    BridgeResult, BridgeStore, CreateProjectMemory, DEFAULT_MIN_SIMILARITY_BPS,
    MemoryEmbeddingRecord, MemoryFilter, MemoryIndexEntry, MemoryIndexResponse, MemoryPromptInput,
    MemoryRecallMode, ProjectMemory, SkillMode, UpsertProject, format_memory_prompt_section,
    now_rfc3339,
};
use bridge_server::memory::{
    DEFAULT_OLLAMA_MODEL, EmbeddingConfig, EmbeddingHealth, EmbeddingProvider,
    LexicalFallbackProvider, MemoryEngine, OllamaEmbeddingProvider, RecallRequest,
    effective_min_similarity,
};
use bridge_store::SqliteStore;
use memory_corpus::{
    DedupMetrics, EMBEDDING_DIMS, IrMetrics, LabeledQuery, OTHER_PROJECT, PRIMARY_PROJECT,
    QueryBucket, dedup_evaluation_probes, format_ir_comparison_table, labeled_positive_queries,
    negative_control_queries, seed_multi_domain_corpus, seeded_subspace_vector, usize_to_f64,
};
use uuid::Uuid;

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(prefix: &str) -> Result<Self> {
        let path = std::env::temp_dir().join(format!("{prefix}-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&path)?;
        Ok(Self(path))
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Instant pre-computed 768-dim embedding provider isolating pure engine latency from HTTP RTT.
struct PrecomputedQueryProvider {
    query_vec: Vec<f32>,
}

impl PrecomputedQueryProvider {
    fn new(query_vec: Vec<f32>) -> Self {
        Self { query_vec }
    }
}

#[async_trait]
impl EmbeddingProvider for PrecomputedQueryProvider {
    fn name(&self) -> &'static str {
        "precomputed"
    }

    fn model(&self) -> &'static str {
        "bench-768"
    }

    fn dimensions(&self) -> usize {
        EMBEDDING_DIMS
    }

    async fn embed_batch(&self, texts: &[String]) -> BridgeResult<Vec<Vec<f32>>> {
        Ok(vec![self.query_vec.clone(); texts.len()])
    }

    async fn health_check(&self) -> EmbeddingHealth {
        EmbeddingHealth {
            available: true,
            provider: self.name().to_string(),
            model: Some(self.model().to_string()),
            dimensions: Some(EMBEDDING_DIMS),
            reason: None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct LatencyStatsMs {
    p50: f64,
    p95: f64,
    p99: f64,
}

impl LatencyStatsMs {
    fn from_samples_ms(mut samples: Vec<f64>) -> Self {
        if samples.is_empty() {
            return Self {
                p50: 0.0,
                p95: 0.0,
                p99: 0.0,
            };
        }
        samples.sort_by(f64::total_cmp);
        let pct = |p: f64| -> f64 {
            let last = samples.len().saturating_sub(1);
            let idx = (usize_to_f64(last) * p).round();
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let pos = (idx as usize).min(last);
            samples[pos]
        };
        Self {
            p50: pct(0.50),
            p95: pct(0.95),
            p99: pct(0.99),
        }
    }
}

struct ScalePointResult {
    scale: usize,
    ram_mib: f64,
    hydrate_p50_ms: f64,
    pinned_pack: LatencyStatsMs,
    fts5: LatencyStatsMs,
    cosine: LatencyStatsMs,
    cosine_filtered: LatencyStatsMs,
    full_recall: LatencyStatsMs,
    recall_qps: f64,
    concept_index_p50_ms: f64,
    write_dedup_p50_ms: f64,
}

async fn run_scale_point(scale: usize) -> Result<ScalePointResult> {
    let dir = TempDirGuard::new(&format!("bridge-mem-bench-{scale}"))?;
    let store: Arc<dyn BridgeStore> = Arc::new(SqliteStore::open_in_memory()?);
    let slug = format!("bench-{scale}");
    store
        .upsert_project(UpsertProject {
            slug: slug.clone(),
            name: format!("Benchmark {scale}"),
            repo: None,
            default_branch: Some("main".to_string()),
            goal: None,
            codepaths: None,
            conventions: None,
            discord_channel_id: None,
            discord_webhook_url: None,
        })
        .await?;

    let needle_vec = seeded_subspace_vector(0xDEAD_BEEF_0001, 0, EMBEDDING_DIMS);
    let provider = Arc::new(PrecomputedQueryProvider::new(needle_vec.clone()));
    let cfg = EmbeddingConfig {
        provider: provider.name().to_string(),
        base_url: String::new(),
        model: provider.model().to_string(),
        dimensions: EMBEDDING_DIMS,
        timeout_ms: 2_000,
        api_key_env: None,
        batch_size: 32,
    };
    let engine = MemoryEngine::with_provider(
        Arc::clone(&store),
        cfg,
        Arc::clone(&provider) as Arc<dyn EmbeddingProvider>,
        dir.0.clone(),
    );

    let now = now_rfc3339();
    let needle = store
        .create_memory(CreateProjectMemory {
            project_slug: slug.clone(),
            slug: Some("needle-wal-snapshot-recovery".to_string()),
            title: "Use BEGIN IMMEDIATE to Avoid SQLITE_BUSY_SNAPSHOT".to_string(),
            body: "Enable WAL journaling and start every write transaction with BEGIN IMMEDIATE so concurrent readers never trigger BENCH_SQLITE_BUSY_SNAPSHOT upgrades.".to_string(),
            recall: MemoryRecallMode::Ambient,
            kind: "gotcha".to_string(),
            concepts: vec!["sqlite".to_string(), "transactions".to_string()],
            triggers: vec![
                "crates/storage/src/tx/**".to_string(),
                "BENCH_SQLITE_BUSY_SNAPSHOT".to_string(),
            ],
            priority: 82,
            author_id: "alice".to_string(),
            ..CreateProjectMemory::default()
        })
        .await?;
    store
        .upsert_memory_embedding(MemoryEmbeddingRecord {
            memory_id: needle.id.clone(),
            project_slug: slug.clone(),
            provider: provider.name().to_string(),
            model: provider.model().to_string(),
            dims: EMBEDDING_DIMS,
            content_hash: needle.content_hash.clone(),
            vector: needle_vec.clone(),
            updated_at: now.clone(),
        })
        .await?;

    let mut pinned_subset = Vec::new();
    let mut all_expected_hashes: Vec<(String, String)> =
        vec![(needle.id.clone(), needle.content_hash.clone())];

    let pinned_target = (scale / 20).clamp(5, 12);
    let indexed_target = (scale * 15) / 100;

    for i in 1..scale {
        let recall = if i <= pinned_target {
            MemoryRecallMode::Pinned
        } else if i <= pinned_target + indexed_target {
            MemoryRecallMode::Indexed
        } else {
            MemoryRecallMode::Ambient
        };
        let dom = i % 8;
        let mem = store
            .create_memory(CreateProjectMemory {
                project_slug: slug.clone(),
                slug: Some(format!("bench-mem-{i:05}")),
                title: format!("Subsystem {dom} Operational Rule #{i:05}"),
                body: format!(
                    "Benchmark corpus entry #{i:05} for domain {dom}: enforce bounded concurrency, deterministic ordering, and check error token BENCH_CODE_{i:05} during rollout verification."
                ),
                recall,
                kind: match i % 5 {
                    0 => "architecture",
                    1 => "workflow",
                    2 => "gotcha",
                    3 => "decision",
                    _ => "preference",
                }
                .to_string(),
                concepts: vec![format!("domain-{dom}"), format!("concept-{}", i % 32)],
                triggers: if i % 5 == 0 {
                    vec![format!("crates/sub-{dom}/src/mod_{:03}/**", i % 200)]
                } else {
                    Vec::new()
                },
                priority: u8::try_from(20 + (i % 60)).unwrap_or(50),
                author_id: "alice".to_string(),
                ..CreateProjectMemory::default()
            })
            .await?;

        let vec = seeded_subspace_vector(
            0x9000_0000 + u64::try_from(i).unwrap_or(0) * 31,
            0,
            EMBEDDING_DIMS,
        );
        store
            .upsert_memory_embedding(MemoryEmbeddingRecord {
                memory_id: mem.id.clone(),
                project_slug: slug.clone(),
                provider: provider.name().to_string(),
                model: provider.model().to_string(),
                dims: EMBEDDING_DIMS,
                content_hash: mem.content_hash.clone(),
                vector: vec,
                updated_at: now.clone(),
            })
            .await?;

        if recall == MemoryRecallMode::Pinned {
            pinned_subset.push(mem.clone());
        }
        if recall == MemoryRecallMode::Ambient {
            all_expected_hashes.push((mem.id, mem.content_hash));
        }
    }

    // 1. Cold-to-warm ProjectVectorCache::ensure_loaded
    let hydrate_iters = if scale >= 5_000 { 5 } else { 10 };
    let mut hydrate_samples = Vec::with_capacity(hydrate_iters);
    for _ in 0..hydrate_iters {
        engine.vector_cache().invalidate_project(&slug);
        let t0 = Instant::now();
        engine
            .vector_cache()
            .ensure_loaded(store.as_ref(), &slug)
            .await?;
        hydrate_samples.push(t0.elapsed().as_secs_f64() * 1_000.0);
    }
    let hydrate_p50_ms = LatencyStatsMs::from_samples_ms(hydrate_samples).p50;
    ensure!(engine.vector_cache().len_for_project(&slug) == scale);

    let ram_mib =
        usize_to_f64(engine.vector_cache().estimated_memory_bytes(&slug)) / (1024.0 * 1024.0);

    // 2. Pinned budget packing + revision hash
    let pinned_concepts: Vec<String> = (0..32).map(|i| format!("concept-{i}")).collect();
    let mut pinned_samples = Vec::with_capacity(100);
    for _ in 0..5 {
        let _ = format_memory_prompt_section(&MemoryPromptInput {
            pinned: &pinned_subset,
            ambient: &[],
            indexed_concepts: &pinned_concepts,
            indexed_count: indexed_target,
            pinned_char_budget: 4_000,
            ambient_char_budget: 4_000,
            skip_pinned_if_revision: None,
        });
    }
    for _ in 0..100 {
        let t0 = Instant::now();
        let formatted = format_memory_prompt_section(&MemoryPromptInput {
            pinned: &pinned_subset,
            ambient: &[],
            indexed_concepts: &pinned_concepts,
            indexed_count: indexed_target,
            pinned_char_budget: 4_000,
            ambient_char_budget: 4_000,
            skip_pinned_if_revision: None,
        });
        std::hint::black_box(&formatted.pinned_revision);
        pinned_samples.push(t0.elapsed().as_secs_f64() * 1_000.0);
    }
    let pinned_pack = LatencyStatsMs::from_samples_ms(pinned_samples);

    // 3. SQLite FTS5 BM25 search
    let fts_iters = 60;
    let mut fts_samples = Vec::with_capacity(fts_iters);
    for _ in 0..5 {
        let _ = store
            .search_memories_fts(
                &slug,
                "concurrent WAL readers hitting BENCH_SQLITE_BUSY_SNAPSHOT",
                &[MemoryRecallMode::Ambient],
                Some("rust-worker"),
                Some(SkillMode::Build),
                25,
            )
            .await?;
    }
    for _ in 0..fts_iters {
        let t0 = Instant::now();
        let hits = store
            .search_memories_fts(
                &slug,
                "concurrent WAL readers hitting BENCH_SQLITE_BUSY_SNAPSHOT",
                &[MemoryRecallMode::Ambient],
                Some("rust-worker"),
                Some(SkillMode::Build),
                25,
            )
            .await?;
        std::hint::black_box(hits.len());
        fts_samples.push(t0.elapsed().as_secs_f64() * 1_000.0);
    }
    let fts5 = LatencyStatsMs::from_samples_ms(fts_samples);

    // 4. In-memory 768-dim cosine search (unfiltered + filtered)
    let cos_iters = 100;
    let mut cos_samples = Vec::with_capacity(cos_iters);
    for _ in 0..5 {
        let _ = engine
            .vector_cache()
            .search_cosine(&slug, &needle_vec, provider.model(), 25);
    }
    for _ in 0..cos_iters {
        let t0 = Instant::now();
        let hits = engine
            .vector_cache()
            .search_cosine(&slug, &needle_vec, provider.model(), 25);
        std::hint::black_box(hits.len());
        cos_samples.push(t0.elapsed().as_secs_f64() * 1_000.0);
    }
    let cosine = LatencyStatsMs::from_samples_ms(cos_samples);

    let expected_hash_map: HashMap<&str, &str> = all_expected_hashes
        .iter()
        .map(|(id, h)| (id.as_str(), h.as_str()))
        .collect();
    let mut cos_filt_samples = Vec::with_capacity(cos_iters);
    for _ in 0..cos_iters {
        let t0 = Instant::now();
        let hits = engine.vector_cache().search_cosine_filtered(
            &slug,
            &needle_vec,
            provider.name(),
            provider.model(),
            &expected_hash_map,
            25,
        );
        std::hint::black_box(hits.len());
        cos_filt_samples.push(t0.elapsed().as_secs_f64() * 1_000.0);
    }
    let cosine_filtered = LatencyStatsMs::from_samples_ms(cos_filt_samples);

    // 5. Full MemoryEngine::recall (warm, N=60)
    let recall_req = RecallRequest {
        project_slug: slug.clone(),
        query: "concurrent WAL readers hitting BENCH_SQLITE_BUSY_SNAPSHOT".to_string(),
        touched_paths: vec!["crates/storage/src/tx/writer.rs".to_string()],
        agent_id: Some("rust-worker".to_string()),
        mode: Some(SkillMode::Build),
        ..RecallRequest::default()
    };
    for _ in 0..5 {
        let r = engine.recall(&recall_req).await?;
        ensure!(r.ambient.first().is_some_and(|h| h.memory.id == needle.id));
    }
    let recall_iters = 60;
    let mut recall_samples = Vec::with_capacity(recall_iters);
    let total_recall_start = Instant::now();
    for _ in 0..recall_iters {
        let t0 = Instant::now();
        let resp = engine.recall(&recall_req).await?;
        std::hint::black_box(&resp.prompt_section);
        recall_samples.push(t0.elapsed().as_secs_f64() * 1_000.0);
    }
    let total_recall_secs = total_recall_start.elapsed().as_secs_f64();
    let full_recall = LatencyStatsMs::from_samples_ms(recall_samples);
    let recall_qps = usize_to_f64(recall_iters) / total_recall_secs.max(1e-9);

    // 6. Concept index build (`list_memories` + `MemoryIndexResponse`)
    let idx_iters = if scale >= 5_000 { 10 } else { 20 };
    let mut idx_samples = Vec::with_capacity(idx_iters);
    for _ in 0..idx_iters {
        let t0 = Instant::now();
        let rows = store
            .list_memories(MemoryFilter {
                project_slug: Some(slug.clone()),
                exclude_hidden: true,
                ..MemoryFilter::default()
            })
            .await?;
        let mut concepts = BTreeSet::new();
        let mut entries = Vec::with_capacity(rows.len());
        for m in &rows {
            for c in &m.concepts {
                concepts.insert(c.clone());
            }
            entries.push(MemoryIndexEntry::from_memory(m));
        }
        let resp = MemoryIndexResponse {
            project_slug: slug.clone(),
            concepts: concepts.into_iter().collect(),
            total: entries.len(),
            entries,
        };
        std::hint::black_box(resp.total);
        idx_samples.push(t0.elapsed().as_secs_f64() * 1_000.0);
    }
    let concept_index_p50_ms = LatencyStatsMs::from_samples_ms(idx_samples).p50;

    // 7. Write + dedup (`find_similar_memories` + `create_memory` + `on_memory_mutated`)
    let write_iters = if scale >= 5_000 { 10 } else { 20 };
    let mut write_samples = Vec::with_capacity(write_iters);
    for w in 0..write_iters {
        let title = format!("New Dedup Benchmark Entry #{w:03}");
        let body = format!(
            "Fresh operational guideline #{w:03} for write-path latency verification with unique ref WRITE_REF_{w:03}."
        );
        let concepts = vec!["write-bench".to_string()];
        let t0 = Instant::now();
        let similar = engine
            .find_similar_memories(&slug, &title, &body, &concepts, None)
            .await?;
        std::hint::black_box(similar.len());
        let created = store
            .create_memory(CreateProjectMemory {
                project_slug: slug.clone(),
                slug: Some(format!("write-bench-{w:03}")),
                title,
                body,
                recall: MemoryRecallMode::Ambient,
                kind: "decision".to_string(),
                concepts,
                author_id: "alice".to_string(),
                ..CreateProjectMemory::default()
            })
            .await?;
        engine.on_memory_mutated(&slug, &created.id, false).await;
        write_samples.push(t0.elapsed().as_secs_f64() * 1_000.0);
    }
    let write_dedup_p50_ms = LatencyStatsMs::from_samples_ms(write_samples).p50;

    Ok(ScalePointResult {
        scale,
        ram_mib,
        hydrate_p50_ms,
        pinned_pack,
        fts5,
        cosine,
        cosine_filtered,
        full_recall,
        recall_qps,
        concept_index_p50_ms,
        write_dedup_p50_ms,
    })
}

#[tokio::test]
#[ignore = "Full-scale release benchmark sweep; run with --release -- --ignored --nocapture"]
async fn benchmark_scalability_sweep_100_to_10000() -> Result<()> {
    let scales = [100_usize, 1_000, 5_000, 10_000];
    let mut results = Vec::new();
    for scale in scales {
        results.push(run_scale_point(scale).await?);
    }

    println!(
        "\n### Bridge Project Memory Scalability Sweep (768-dim f32, warm N>=60)\n\
         | Scale | RAM (MiB) | Hydrate p50 | Pinned Pack p50/p95/p99 | FTS5 BM25 p50/p95/p99 | Cosine p50/p95/p99 | Filtered Cosine p50/p95 | Full Recall p50/p95/p99 | Recall QPS | Index Build p50 | Write+Dedup p50 |\n\
         | ---: | ---: | ---: | :---: | :---: | :---: | :---: | :---: | ---: | ---: | ---: |"
    );
    for r in &results {
        println!(
            "| {} | {:.2} | {:.2} ms | {:.3} / {:.3} / {:.3} ms | {:.3} / {:.3} / {:.3} ms | {:.3} / {:.3} / {:.3} ms | {:.3} / {:.3} ms | {:.3} / {:.3} / {:.3} ms | {:.0} | {:.2} ms | {:.2} ms |",
            r.scale,
            r.ram_mib,
            r.hydrate_p50_ms,
            r.pinned_pack.p50,
            r.pinned_pack.p95,
            r.pinned_pack.p99,
            r.fts5.p50,
            r.fts5.p95,
            r.fts5.p99,
            r.cosine.p50,
            r.cosine.p95,
            r.cosine.p99,
            r.cosine_filtered.p50,
            r.cosine_filtered.p95,
            r.full_recall.p50,
            r.full_recall.p95,
            r.full_recall.p99,
            r.recall_qps,
            r.concept_index_p50_ms,
            r.write_dedup_p50_ms,
        );
    }

    // Design-doc performance assertions (enforced cleanly in release builds)
    let baseline_1k = results
        .iter()
        .find(|r| r.scale == 1_000)
        .context("1,000 scale point missing")?;
    let max_scale = results
        .iter()
        .find(|r| r.scale == 10_000)
        .context("10,000 scale point missing")?;

    ensure!(
        baseline_1k.ram_mib < 4.0,
        "1k RAM target < 4.0 MiB failed: {:.2} MiB",
        baseline_1k.ram_mib
    );
    ensure!(
        max_scale.ram_mib < 40.0,
        "10k RAM target < 40.0 MiB failed: {:.2} MiB",
        max_scale.ram_mib
    );
    ensure!(
        baseline_1k.cosine.p50 < 1.0,
        "1k cosine p50 target < 1.0 ms failed: {:.3} ms",
        baseline_1k.cosine.p50
    );
    ensure!(
        baseline_1k.fts5.p50 < 3.0,
        "1k FTS5 p50 target < 3.0 ms failed: {:.3} ms",
        baseline_1k.fts5.p50
    );
    ensure!(
        baseline_1k.full_recall.p50 < 10.0,
        "1k full hybrid recall p50 target < 10.0 ms failed: {:.3} ms",
        baseline_1k.full_recall.p50
    );
    ensure!(
        max_scale.cosine.p50 < 5.0,
        "10k cosine p50 target < 5.0 ms failed: {:.3} ms",
        max_scale.cosine.p50
    );
    ensure!(
        max_scale.full_recall.p50 < 25.0,
        "10k full hybrid recall p50 target < 25.0 ms failed: {:.3} ms",
        max_scale.full_recall.p50
    );

    Ok(())
}

fn find_rank_by_slug(slugs: &[String], expected_slug: &str) -> Option<usize> {
    slugs
        .iter()
        .position(|s| s == expected_slug)
        .map(|idx| idx + 1)
}

async fn evaluate_vector_only_live(
    engine: &MemoryEngine,
    provider: &dyn EmbeddingProvider,
    all_memories: &[ProjectMemory],
    q: &LabeledQuery,
    min_similarity: f64,
) -> Result<(Vec<String>, Option<f64>)> {
    let query_vec = provider
        .embed_batch(&[q.query.to_string()])
        .await?
        .into_iter()
        .next()
        .context("live Ollama returned empty batch")?;

    let mut id_to_slug = HashMap::new();
    let mut expected_hashes: HashMap<&str, &str> = HashMap::new();
    for mem in all_memories {
        if mem.recall == MemoryRecallMode::Ambient && mem.scope.matches(q.agent_id, q.mode) {
            id_to_slug.insert(mem.id.as_str(), mem.slug.as_str());
            expected_hashes.insert(mem.id.as_str(), mem.content_hash.as_str());
        }
    }

    let raw_hits = engine.vector_cache().search_cosine_filtered(
        PRIMARY_PROJECT,
        &query_vec,
        provider.name(),
        provider.model(),
        &expected_hashes,
        5,
    );
    let top_cos = raw_hits.first().map(|(_, c)| *c);
    let slugs = raw_hits
        .into_iter()
        .filter(|(_, cos)| *cos >= min_similarity)
        .filter_map(|(id, _)| id_to_slug.get(id.as_str()).map(|s| (*s).to_string()))
        .collect();
    Ok((slugs, top_cos))
}

struct LiveIrReport {
    hyb_all: IrMetrics,
}

fn aggregate_by_bucket(
    ranks: &BTreeMap<QueryBucket, Vec<Option<usize>>>,
) -> BTreeMap<QueryBucket, IrMetrics> {
    ranks
        .iter()
        .map(|(b, r)| (*b, IrMetrics::from_ranks(r)))
        .collect()
}

struct LiveIrMetricsBundle<'a> {
    lex_m: &'a BTreeMap<QueryBucket, IrMetrics>,
    vec_m: &'a BTreeMap<QueryBucket, IrMetrics>,
    hyb_m: &'a BTreeMap<QueryBucket, IrMetrics>,
    lex_all: &'a IrMetrics,
    vec_all: &'a IrMetrics,
    hyb_all: &'a IrMetrics,
}

fn print_live_ir_summary(
    bundle: &LiveIrMetricsBundle<'_>,
    embedded_count: usize,
    reindex_secs: f64,
    e2e_stats: LatencyStatsMs,
    diagnostics: &[String],
) {
    let embed_throughput = usize_to_f64(embedded_count) / reindex_secs.max(1e-9);
    println!(
        "{}",
        format_ir_comparison_table(
            "Live Ollama `nomic-embed-text` (768-dim) Empirical Retrieval Quality",
            bundle.lex_m,
            bundle.vec_m,
            bundle.hyb_m,
            bundle.lex_all,
            bundle.vec_all,
            bundle.hyb_all,
        )
    );
    println!(
        "**Live Ollama Performance:**\n\
         - Batch embed throughput (`reindex_project`): `{embedded_count}` memories in `{:.2} ms` (**`{embed_throughput:.1} memories/sec`**)\n\
         - End-to-end hybrid recall latency (including live Ollama HTTP embed): p50 **`{:.2} ms`**, p95 **`{:.2} ms`**, p99 **`{:.2} ms`**",
        reindex_secs * 1_000.0,
        e2e_stats.p50,
        e2e_stats.p95,
        e2e_stats.p99,
    );
    if !diagnostics.is_empty() {
        println!(
            "\n**Non-Rank-1 Live Diagnostics:**\n{}",
            diagnostics.join("\n")
        );
    }
}

async fn run_live_ir_evaluation(
    hybrid_engine: &MemoryEngine,
    lexical_engine: &MemoryEngine,
    ollama_provider: &OllamaEmbeddingProvider,
    all_primary: &[ProjectMemory],
    queries: &[LabeledQuery],
    embedded_count: usize,
    reindex_secs: f64,
) -> Result<LiveIrReport> {
    let mut lex_by_bucket: BTreeMap<QueryBucket, Vec<Option<usize>>> = BTreeMap::new();
    let mut vec_by_bucket: BTreeMap<QueryBucket, Vec<Option<usize>>> = BTreeMap::new();
    let mut hyb_by_bucket: BTreeMap<QueryBucket, Vec<Option<usize>>> = BTreeMap::new();
    let mut lex_all_ranks = Vec::new();
    let mut vec_all_ranks = Vec::new();
    let mut hyb_all_ranks = Vec::new();
    let mut e2e_latency_ms = Vec::new();
    let mut diagnostics = Vec::new();

    for q in queries {
        let req = RecallRequest {
            project_slug: PRIMARY_PROJECT.to_string(),
            query: q.query.to_string(),
            touched_paths: q.touched_paths.iter().map(|s| (*s).to_string()).collect(),
            agent_id: q.agent_id.map(ToString::to_string),
            mode: q.mode,
            top_k_override: Some(5),
            ..RecallRequest::default()
        };

        let lex_resp = lexical_engine.recall(&req).await?;
        let lex_slugs: Vec<String> = lex_resp
            .ambient
            .iter()
            .map(|h| h.memory.slug.clone())
            .collect();
        let lex_rank = find_rank_by_slug(&lex_slugs, q.expected_slug);

        let vec_threshold =
            effective_min_similarity(DEFAULT_MIN_SIMILARITY_BPS, ollama_provider.model(), None);
        let (vec_slugs, _top_cos) = evaluate_vector_only_live(
            hybrid_engine,
            ollama_provider,
            all_primary,
            q,
            vec_threshold,
        )
        .await?;
        let vec_rank = find_rank_by_slug(&vec_slugs, q.expected_slug);

        let t0 = Instant::now();
        let hyb_resp = hybrid_engine.recall(&req).await?;
        e2e_latency_ms.push(t0.elapsed().as_secs_f64() * 1_000.0);
        ensure!(hyb_resp.retrieval_mode == "hybrid");
        let hyb_slugs: Vec<String> = hyb_resp
            .ambient
            .iter()
            .map(|h| h.memory.slug.clone())
            .collect();
        let hyb_rank = find_rank_by_slug(&hyb_slugs, q.expected_slug);

        if hyb_rank.is_none_or(|r| r > 1) {
            let detail: Vec<String> = hyb_resp
                .ambient
                .iter()
                .take(3)
                .map(|h| format!("{}({:.3};{})", h.memory.slug, h.score, h.reason))
                .collect();
            diagnostics.push(format!(
                "- `{}` ({:?}): expected `{}` -> hyb={hyb_rank:?}, vec={vec_rank:?}, lex={lex_rank:?} | top3={detail:?}",
                q.id, q.bucket, q.expected_slug
            ));
        }

        lex_by_bucket.entry(q.bucket).or_default().push(lex_rank);
        vec_by_bucket.entry(q.bucket).or_default().push(vec_rank);
        hyb_by_bucket.entry(q.bucket).or_default().push(hyb_rank);
        lex_all_ranks.push(lex_rank);
        vec_all_ranks.push(vec_rank);
        hyb_all_ranks.push(hyb_rank);
    }

    let lex_m = aggregate_by_bucket(&lex_by_bucket);
    let vec_m = aggregate_by_bucket(&vec_by_bucket);
    let hyb_m = aggregate_by_bucket(&hyb_by_bucket);
    let lex_all = IrMetrics::from_ranks(&lex_all_ranks);
    let vec_all = IrMetrics::from_ranks(&vec_all_ranks);
    let hyb_all = IrMetrics::from_ranks(&hyb_all_ranks);
    let e2e_stats = LatencyStatsMs::from_samples_ms(e2e_latency_ms);

    print_live_ir_summary(
        &LiveIrMetricsBundle {
            lex_m: &lex_m,
            vec_m: &vec_m,
            hyb_m: &hyb_m,
            lex_all: &lex_all,
            vec_all: &vec_all,
            hyb_all: &hyb_all,
        },
        embedded_count,
        reindex_secs,
        e2e_stats,
        &diagnostics,
    );

    Ok(LiveIrReport { hyb_all })
}

async fn run_live_isolation_and_noise_audit(
    hybrid_engine: &MemoryEngine,
    corpus: &memory_corpus::SeededCorpus,
    queries: &[LabeledQuery],
) -> Result<Vec<String>> {
    let mut hard_leaks = Vec::new();
    let mut noise_observations = Vec::new();
    let mut pure_noise_hits_at_default = 0_usize;
    let default_nomic_sim =
        effective_min_similarity(DEFAULT_MIN_SIMILARITY_BPS, DEFAULT_OLLAMA_MODEL, None);
    for neg in negative_control_queries() {
        let resp = hybrid_engine
            .recall(&RecallRequest {
                project_slug: PRIMARY_PROJECT.to_string(),
                query: neg.query.to_string(),
                touched_paths: neg.touched_paths.iter().map(|s| (*s).to_string()).collect(),
                agent_id: neg.agent_id.map(ToString::to_string),
                mode: neg.mode,
                top_k_override: Some(5),
                ..RecallRequest::default()
            })
            .await?;

        let returned_slugs: HashSet<&str> = resp
            .pinned
            .iter()
            .map(|m| m.slug.as_str())
            .chain(resp.ambient.iter().map(|h| h.memory.slug.as_str()))
            .collect();

        for mem in &resp.pinned {
            if corpus.other_project_ids.contains(&mem.id)
                || corpus.hidden_ids.contains(&mem.id)
                || corpus.needs_review_ids.contains(&mem.id)
            {
                hard_leaks.push(format!("{}: pinned leak '{}'", neg.id, mem.slug));
            }
        }
        for hit in &resp.ambient {
            if corpus.other_project_ids.contains(&hit.memory.id)
                || corpus.hidden_ids.contains(&hit.memory.id)
                || corpus.needs_review_ids.contains(&hit.memory.id)
                || corpus.superseded_old_ids.contains(&hit.memory.id)
                || corpus.indexed_ids.contains(&hit.memory.id)
            {
                hard_leaks.push(format!("{}: ambient leak '{}'", neg.id, hit.memory.slug));
            }
        }
        for forbidden in &neg.forbidden_slugs {
            if returned_slugs.contains(forbidden) {
                hard_leaks.push(format!("{}: forbidden slug '{forbidden}' leaked", neg.id));
            }
        }
        if neg.kind == memory_corpus::NegativeKind::UnrelatedNoise {
            pure_noise_hits_at_default += resp.ambient.len();
        }
        if neg.require_empty_ambient && !resp.ambient.is_empty() {
            let summary: Vec<String> = resp
                .ambient
                .iter()
                .map(|h| {
                    format!(
                        "{}(cos={:.3},score={:.3})",
                        h.memory.slug,
                        h.vector_score.unwrap_or(0.0),
                        h.score
                    )
                })
                .collect();
            noise_observations.push(format!("- `{}` ({:?}): {:?}", neg.id, neg.kind, summary));
        }
    }

    println!("\n**Live Isolation & Noise Audit:**");
    println!(
        "- Hard boundary leaks (cross-project / hidden / needs_review / scope / superseded / indexed): `{}`",
        hard_leaks.len()
    );
    println!(
        "- Pure-noise false positives at calibrated default `min_similarity = {default_nomic_sim:.2}`: `{pure_noise_hits_at_default}`"
    );
    if noise_observations.is_empty() {
        println!(
            "- Ambient hits on all negative/noise controls at default `min_similarity = {default_nomic_sim:.2}`: `0`"
        );
    } else {
        println!(
            "- Ambient hits on non-noise negative controls at default `min_similarity = {default_nomic_sim:.2}` ({} queries):\n{}",
            noise_observations.len(),
            noise_observations.join("\n")
        );
    }
    ensure!(
        pure_noise_hits_at_default == 0,
        "expected 0 pure-noise false positives at calibrated nomic-embed-text default ({default_nomic_sim:.2}), got {pure_noise_hits_at_default}"
    );

    run_live_calibrated_threshold_check(hybrid_engine, queries).await?;
    Ok(hard_leaks)
}

async fn run_live_calibrated_threshold_check(
    hybrid_engine: &MemoryEngine,
    queries: &[LabeledQuery],
) -> Result<()> {
    let mut cal_ranks = Vec::new();
    for q in queries {
        let resp = hybrid_engine
            .recall(&RecallRequest {
                project_slug: PRIMARY_PROJECT.to_string(),
                query: q.query.to_string(),
                touched_paths: q.touched_paths.iter().map(|s| (*s).to_string()).collect(),
                agent_id: q.agent_id.map(ToString::to_string),
                mode: q.mode,
                top_k_override: Some(5),
                min_similarity_override: Some(0.56),
                ..RecallRequest::default()
            })
            .await?;
        let slugs: Vec<String> = resp.ambient.iter().map(|h| h.memory.slug.clone()).collect();
        cal_ranks.push(find_rank_by_slug(&slugs, q.expected_slug));
    }
    let cal_metrics = IrMetrics::from_ranks(&cal_ranks);
    let mut cal_noise_hits = 0_usize;
    for neg in negative_control_queries()
        .into_iter()
        .filter(|n| n.kind == memory_corpus::NegativeKind::UnrelatedNoise)
    {
        let resp = hybrid_engine
            .recall(&RecallRequest {
                project_slug: PRIMARY_PROJECT.to_string(),
                query: neg.query.to_string(),
                agent_id: neg.agent_id.map(ToString::to_string),
                mode: neg.mode,
                top_k_override: Some(5),
                min_similarity_override: Some(0.56),
                ..RecallRequest::default()
            })
            .await?;
        cal_noise_hits += resp.ambient.len();
    }
    println!(
        "- Calibrated `nomic-embed-text` threshold (`min_similarity = 0.56`): Hybrid R@1={:.2} / R@3={:.2} / R@5={:.2} / MRR={:.3}, pure-noise false positives=`{cal_noise_hits}`",
        cal_metrics.recall_at_1, cal_metrics.recall_at_3, cal_metrics.recall_at_5, cal_metrics.mrr,
    );
    ensure!(
        cal_noise_hits == 0,
        "expected 0 pure-noise false positives at calibrated nomic-embed-text threshold 0.56, got {cal_noise_hits}"
    );
    Ok(())
}

async fn run_live_dedup_evaluation(hybrid_engine: &MemoryEngine) -> Result<DedupMetrics> {
    let mut dedup = DedupMetrics::default();
    let mut dedup_rows = Vec::new();
    for probe in dedup_evaluation_probes() {
        let concepts: Vec<String> = probe.concepts.iter().map(|s| (*s).to_string()).collect();
        let hits = hybrid_engine
            .find_similar_memories(PRIMARY_PROJECT, probe.title, probe.body, &concepts, None)
            .await?;
        let top_desc = hits.first().map_or_else(
            || "none".to_string(),
            |h| {
                format!(
                    "{} (cos={:.3}, lex={:.2}, {})",
                    h.memory.slug,
                    h.vector_score.unwrap_or(0.0),
                    h.lexical_score.unwrap_or(0.0),
                    h.reason
                )
            },
        );
        dedup_rows.push(format!(
            "| {} | {} | {} |",
            probe.id,
            probe.expected_duplicate_slug.unwrap_or("<distinct>"),
            top_desc
        ));
        match probe.expected_duplicate_slug {
            Some(expected) => {
                if hits.iter().any(|h| h.memory.slug == expected) {
                    dedup.true_positives += 1;
                } else {
                    dedup.false_negatives += 1;
                }
            }
            None => {
                if hits.is_empty() {
                    dedup.true_negatives += 1;
                } else {
                    dedup.false_positives += 1;
                }
            }
        }
    }
    let dedup = dedup.finalize();
    println!(
        "\n### Live Ollama Dedup Precision & Recall (`find_similar_memories`)\n\
         - TP={}, FP={}, FN={}, TN={} -> **Precision = {:.3}**, **Recall = {:.3}**\n\n\
         | Probe | Expected | Top Match |\n\
         | :--- | :--- | :--- |\n{}",
        dedup.true_positives,
        dedup.false_positives,
        dedup.false_negatives,
        dedup.true_negatives,
        dedup.precision,
        dedup.recall,
        dedup_rows.join("\n")
    );
    Ok(dedup)
}

#[tokio::test]
#[ignore = "Live Ollama nomic-embed-text empirical benchmark; run with --release -- --ignored --nocapture"]
async fn benchmark_live_ollama_nomic_embed_text_empirical_quality() -> Result<()> {
    let dir = TempDirGuard::new("bridge-mem-ollama-live")?;
    let store: Arc<dyn BridgeStore> = Arc::new(SqliteStore::open_in_memory()?);
    let corpus = seed_multi_domain_corpus(&store).await?;

    let ollama_cfg = EmbeddingConfig::default();
    let ollama_provider = Arc::new(OllamaEmbeddingProvider::from_config(&ollama_cfg));
    let health = ollama_provider.health_check().await;
    ensure!(
        health.available,
        "Local Ollama ({}) with '{}' must be running for live benchmark: {:?}",
        ollama_cfg.base_url,
        ollama_cfg.model,
        health.reason
    );

    let _ = ollama_provider
        .embed_batch(&["warmup embedding probe".to_string()])
        .await?;

    let hybrid_engine = MemoryEngine::with_provider(
        Arc::clone(&store),
        ollama_cfg,
        Arc::clone(&ollama_provider) as Arc<dyn EmbeddingProvider>,
        dir.0.clone(),
    );
    let lexical_engine = MemoryEngine::with_provider(
        Arc::clone(&store),
        EmbeddingConfig::lexical_only(),
        Arc::new(LexicalFallbackProvider),
        dir.0.clone(),
    );

    let reindex_start = Instant::now();
    let primary_reindex = hybrid_engine.reindex_project(PRIMARY_PROJECT).await?;
    let primary_reindex_secs = reindex_start.elapsed().as_secs_f64();
    let other_reindex = hybrid_engine.reindex_project(OTHER_PROJECT).await?;
    ensure!(
        primary_reindex.failed == 0 && other_reindex.failed == 0,
        "Ollama reindex errors: primary={primary_reindex:?}, other={other_reindex:?}"
    );

    let all_primary = store
        .list_memories(MemoryFilter {
            project_slug: Some(PRIMARY_PROJECT.to_string()),
            ..MemoryFilter::default()
        })
        .await?;
    let queries = labeled_positive_queries();

    let ir = run_live_ir_evaluation(
        &hybrid_engine,
        &lexical_engine,
        &ollama_provider,
        &all_primary,
        &queries,
        primary_reindex.embedded,
        primary_reindex_secs,
    )
    .await?;
    let hard_leaks = run_live_isolation_and_noise_audit(&hybrid_engine, &corpus, &queries).await?;
    let dedup = run_live_dedup_evaluation(&hybrid_engine).await?;

    ensure!(
        hard_leaks.is_empty(),
        "Hard isolation/safety leaks detected in live Ollama test: {hard_leaks:?}"
    );
    ensure!(
        ir.hyb_all.recall_at_3 >= 0.85 && ir.hyb_all.mrr >= 0.80,
        "Live Ollama Hybrid R@3={:.3}, MRR={:.3} fell below targets (0.85 / 0.80)",
        ir.hyb_all.recall_at_3,
        ir.hyb_all.mrr
    );
    ensure!(
        dedup.precision >= 0.90 && dedup.recall >= 0.80,
        "Live Ollama dedup P={:.3}, R={:.3} below target",
        dedup.precision,
        dedup.recall
    );

    Ok(())
}
