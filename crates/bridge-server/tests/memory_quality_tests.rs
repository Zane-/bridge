//! Empirically-driven retrieval quality, isolation, deduplication, and CI-safe 1,000-memory
//! scale smoke tests for the Bridge Project Memory System.
//!
//! Runs in normal CI:
//! `cargo test -p bridge-server --test memory_quality_tests -- --nocapture`

mod memory_corpus;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context, Result, ensure};
use bridge_core::{
    BridgeStore, CreateProjectMemory, MemoryConfidence, MemoryEmbeddingRecord, MemoryFilter,
    MemoryRecallMode, ProjectMemory, SkillMode, UpsertProject, now_rfc3339,
};
use bridge_server::memory::{
    EmbeddingConfig, EmbeddingProvider, LexicalFallbackProvider, MemoryEngine, RecallRequest,
    VectorEntry,
};
use bridge_store::SqliteStore;
use memory_corpus::{
    DedupMetrics, EMBEDDING_DIMS, IrMetrics, LabeledQuery, NegativeKind, OTHER_PROJECT,
    PRIMARY_PROJECT, QueryBucket, SeededCorpus, TestTopicEmbeddingProvider,
    dedup_evaluation_probes, format_ir_comparison_table, labeled_positive_queries,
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

fn build_engine(
    store: &Arc<dyn BridgeStore>,
    provider: Arc<dyn EmbeddingProvider>,
    data_dir: PathBuf,
) -> MemoryEngine {
    let cfg = EmbeddingConfig {
        provider: provider.name().to_string(),
        base_url: String::new(),
        model: provider.model().to_string(),
        dimensions: provider.dimensions(),
        timeout_ms: 2_000,
        api_key_env: None,
        batch_size: 32,
    };
    MemoryEngine::with_provider(Arc::clone(store), cfg, provider, data_dir)
}

async fn setup_seeded_engines() -> Result<(
    TempDirGuard,
    Arc<dyn BridgeStore>,
    SeededCorpus,
    Arc<TestTopicEmbeddingProvider>,
    MemoryEngine,
    MemoryEngine,
)> {
    let dir = TempDirGuard::new("bridge-mem-quality")?;
    let store: Arc<dyn BridgeStore> = Arc::new(SqliteStore::open_in_memory()?);
    let corpus = seed_multi_domain_corpus(&store).await?;

    let synth = Arc::new(TestTopicEmbeddingProvider::new());
    let hybrid_engine = build_engine(
        &store,
        Arc::clone(&synth) as Arc<dyn EmbeddingProvider>,
        dir.0.clone(),
    );
    let lexical_engine = build_engine(&store, Arc::new(LexicalFallbackProvider), dir.0.clone());

    let primary_reindex = hybrid_engine.reindex_project(PRIMARY_PROJECT).await?;
    ensure!(
        primary_reindex.failed == 0,
        "primary reindex failed: {primary_reindex:?}"
    );
    let other_reindex = hybrid_engine.reindex_project(OTHER_PROJECT).await?;
    ensure!(
        other_reindex.failed == 0,
        "other project reindex failed: {other_reindex:?}"
    );

    Ok((dir, store, corpus, synth, hybrid_engine, lexical_engine))
}

fn find_rank_by_slug(slugs: &[String], expected_slug: &str) -> Option<usize> {
    slugs
        .iter()
        .position(|s| s == expected_slug)
        .map(|idx| idx + 1)
}

/// Evaluates pure vector-only cosine retrieval (no FTS5, no triggers) restricted to in-scope
/// `Ambient` memories with `cosine >= min_similarity`, returning top-5 slugs in rank order.
async fn evaluate_vector_only(
    engine: &MemoryEngine,
    provider: &dyn EmbeddingProvider,
    all_memories: &[ProjectMemory],
    q: &LabeledQuery,
    min_similarity: f64,
) -> Result<Vec<String>> {
    let query_vec = provider
        .embed_batch(&[q.query.to_string()])
        .await?
        .into_iter()
        .next()
        .context("vector provider returned empty batch")?;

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

    Ok(raw_hits
        .into_iter()
        .filter(|(_, cos)| *cos >= min_similarity)
        .filter_map(|(id, _)| id_to_slug.get(id.as_str()).map(|s| (*s).to_string()))
        .collect())
}

async fn assert_paraphrase_zero_fts_overlap(
    store: &Arc<dyn BridgeStore>,
    queries: &[LabeledQuery],
) -> Result<()> {
    for q in queries
        .iter()
        .filter(|q| q.bucket == QueryBucket::Paraphrase)
    {
        let fts_hits = store
            .search_memories_fts(
                PRIMARY_PROJECT,
                q.query,
                &[MemoryRecallMode::Ambient],
                q.agent_id,
                q.mode,
                25,
            )
            .await?;
        let target_matched_fts = fts_hits.iter().any(|(m, _)| m.slug == q.expected_slug);
        ensure!(
            !target_matched_fts,
            "paraphrase query '{}' unexpectedly matched target '{}' in FTS5 — paraphrase bucket must have zero lexical overlap",
            q.id,
            q.expected_slug
        );
    }
    Ok(())
}

struct IrRunSummary {
    lex_by_bucket: BTreeMap<QueryBucket, IrMetrics>,
    vec_by_bucket: BTreeMap<QueryBucket, IrMetrics>,
    hyb_by_bucket: BTreeMap<QueryBucket, IrMetrics>,
    lex_all: IrMetrics,
    vec_all: IrMetrics,
    hyb_all: IrMetrics,
    hybrid_misses: Vec<String>,
}

async fn run_ir_comparison(
    hybrid_engine: &MemoryEngine,
    lexical_engine: &MemoryEngine,
    provider: &dyn EmbeddingProvider,
    all_primary: &[ProjectMemory],
    queries: &[LabeledQuery],
) -> Result<IrRunSummary> {
    let mut lex_ranks_by_bucket: BTreeMap<QueryBucket, Vec<Option<usize>>> = BTreeMap::new();
    let mut vec_ranks_by_bucket: BTreeMap<QueryBucket, Vec<Option<usize>>> = BTreeMap::new();
    let mut hyb_ranks_by_bucket: BTreeMap<QueryBucket, Vec<Option<usize>>> = BTreeMap::new();
    let mut lex_ranks_all = Vec::new();
    let mut vec_ranks_all = Vec::new();
    let mut hyb_ranks_all = Vec::new();
    let mut hybrid_misses = Vec::new();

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
        ensure!(lex_resp.retrieval_mode == "lexical_fallback");
        let lex_slugs: Vec<String> = lex_resp
            .ambient
            .iter()
            .map(|h| h.memory.slug.clone())
            .collect();
        let lex_rank = find_rank_by_slug(&lex_slugs, q.expected_slug);

        let vec_slugs = evaluate_vector_only(hybrid_engine, provider, all_primary, q, 0.35).await?;
        let vec_rank = find_rank_by_slug(&vec_slugs, q.expected_slug);

        let hyb_resp = hybrid_engine.recall(&req).await?;
        ensure!(hyb_resp.retrieval_mode == "hybrid");
        ensure!(
            hyb_resp.pinned.len() == 5
                && hyb_resp
                    .pinned
                    .iter()
                    .all(|m| m.confidence != MemoryConfidence::NeedsReview),
            "pinned set invariant violated: len={}",
            hyb_resp.pinned.len()
        );
        let priorities: Vec<u8> = hyb_resp.pinned.iter().map(|m| m.priority).collect();
        ensure!(
            priorities.windows(2).all(|w| w[0] >= w[1]),
            "pinned rules out of priority order: {priorities:?}"
        );
        let hyb_slugs: Vec<String> = hyb_resp
            .ambient
            .iter()
            .map(|h| h.memory.slug.clone())
            .collect();
        let hyb_rank = find_rank_by_slug(&hyb_slugs, q.expected_slug);

        if hyb_rank.is_none_or(|r| r > 3) {
            hybrid_misses.push(format!(
                "{} ({:?}): expected '{}', got {:?} (lex={lex_rank:?}, vec={vec_rank:?})",
                q.id, q.bucket, q.expected_slug, hyb_slugs
            ));
        }

        lex_ranks_by_bucket
            .entry(q.bucket)
            .or_default()
            .push(lex_rank);
        vec_ranks_by_bucket
            .entry(q.bucket)
            .or_default()
            .push(vec_rank);
        hyb_ranks_by_bucket
            .entry(q.bucket)
            .or_default()
            .push(hyb_rank);
        lex_ranks_all.push(lex_rank);
        vec_ranks_all.push(vec_rank);
        hyb_ranks_all.push(hyb_rank);
    }

    Ok(IrRunSummary {
        lex_by_bucket: lex_ranks_by_bucket
            .iter()
            .map(|(b, r)| (*b, IrMetrics::from_ranks(r)))
            .collect(),
        vec_by_bucket: vec_ranks_by_bucket
            .iter()
            .map(|(b, r)| (*b, IrMetrics::from_ranks(r)))
            .collect(),
        hyb_by_bucket: hyb_ranks_by_bucket
            .iter()
            .map(|(b, r)| (*b, IrMetrics::from_ranks(r)))
            .collect(),
        lex_all: IrMetrics::from_ranks(&lex_ranks_all),
        vec_all: IrMetrics::from_ranks(&vec_ranks_all),
        hyb_all: IrMetrics::from_ranks(&hyb_ranks_all),
        hybrid_misses,
    })
}

#[tokio::test]
async fn empirical_hybrid_rrf_outperforms_lexical_and_vector_only() -> Result<()> {
    let (_dir, store, corpus, synth, hybrid_engine, lexical_engine) =
        setup_seeded_engines().await?;

    ensure!(
        corpus.total_primary >= 40,
        "expected >= 40 curated memories in primary project, got {}",
        corpus.total_primary
    );
    for old_id in &corpus.superseded_old_ids {
        let fetched = store
            .get_memory(old_id)
            .await?
            .context("superseded memory missing")?;
        ensure!(
            fetched.recall == MemoryRecallMode::Hidden,
            "superseded memory '{}' must be auto-demoted to hidden, got {:?}",
            fetched.slug,
            fetched.recall
        );
    }

    let queries = labeled_positive_queries();
    ensure!(queries.len() >= 30, "expected >= 30 positive queries");
    assert_paraphrase_zero_fts_overlap(&store, &queries).await?;

    let all_primary = store
        .list_memories(MemoryFilter {
            project_slug: Some(PRIMARY_PROJECT.to_string()),
            ..MemoryFilter::default()
        })
        .await?;

    let summary = run_ir_comparison(
        &hybrid_engine,
        &lexical_engine,
        synth.as_ref(),
        &all_primary,
        &queries,
    )
    .await?;

    let table = format_ir_comparison_table(
        "Synthetic 768-dim Empirical Retrieval Quality (54 primary + 5 isolated memories, 34 positive queries)",
        &summary.lex_by_bucket,
        &summary.vec_by_bucket,
        &summary.hyb_by_bucket,
        &summary.lex_all,
        &summary.vec_all,
        &summary.hyb_all,
    );
    println!("{table}");
    if !summary.hybrid_misses.is_empty() {
        println!(
            "Hybrid misses/rank>3:\n{}",
            summary.hybrid_misses.join("\n")
        );
    }

    ensure!(
        summary.hyb_all.recall_at_3 >= 0.90 && summary.hyb_all.recall_at_1 >= 0.85,
        "Hybrid R@1={:.3}, R@3={:.3} below target",
        summary.hyb_all.recall_at_1,
        summary.hyb_all.recall_at_3
    );
    ensure!(
        summary.hyb_all.mrr > summary.lex_all.mrr && summary.hyb_all.mrr > summary.vec_all.mrr,
        "Hybrid MRR ({:.3}) must strictly exceed Lexical ({:.3}) and Vector ({:.3})",
        summary.hyb_all.mrr,
        summary.lex_all.mrr,
        summary.vec_all.mrr
    );
    ensure!(
        summary.hyb_all.recall_at_3 > summary.lex_all.recall_at_3
            && summary.hyb_all.recall_at_3 > summary.vec_all.recall_at_3,
        "Hybrid R@3 ({:.3}) must strictly exceed Lexical ({:.3}) and Vector ({:.3})",
        summary.hyb_all.recall_at_3,
        summary.lex_all.recall_at_3,
        summary.vec_all.recall_at_3
    );

    ensure!(
        summary.hyb_by_bucket[&QueryBucket::Paraphrase].recall_at_3 >= 0.90
            && summary.lex_by_bucket[&QueryBucket::Paraphrase].recall_at_3 <= 0.10,
        "Paraphrase complementarity failed"
    );
    ensure!(
        summary.hyb_by_bucket[&QueryBucket::ExactSymbol].recall_at_3 >= 0.90
            && summary.vec_by_bucket[&QueryBucket::ExactSymbol].recall_at_3 <= 0.10,
        "Exact-symbol complementarity failed"
    );
    ensure!(
        summary.hyb_by_bucket[&QueryBucket::FilePathTrigger].recall_at_3 >= 0.90
            && summary.vec_by_bucket[&QueryBucket::FilePathTrigger].recall_at_3 <= 0.10,
        "File-path trigger complementarity failed"
    );

    Ok(())
}

async fn assert_negative_query_zero_leaks(
    mode_label: &str,
    engine: &MemoryEngine,
    corpus: &SeededCorpus,
    neg: &memory_corpus::NegativeQuery,
) -> Result<()> {
    let resp = engine
        .recall(&RecallRequest {
            project_slug: PRIMARY_PROJECT.to_string(),
            query: neg.query.to_string(),
            touched_paths: neg.touched_paths.iter().map(|s| (*s).to_string()).collect(),
            agent_id: neg.agent_id.map(ToString::to_string),
            mode: neg.mode,
            top_k_override: Some(10),
            ..RecallRequest::default()
        })
        .await?;

    for mem in &resp.pinned {
        ensure!(
            mem.project_slug == PRIMARY_PROJECT
                && !corpus.other_project_ids.contains(&mem.id)
                && !corpus.needs_review_ids.contains(&mem.id)
                && !corpus.hidden_ids.contains(&mem.id),
            "[{mode_label}] pinned boundary leak on '{}': {}",
            neg.id,
            mem.slug
        );
    }

    for hit in &resp.ambient {
        ensure!(
            hit.memory.project_slug == PRIMARY_PROJECT
                && !corpus.other_project_ids.contains(&hit.memory.id)
                && !corpus.hidden_ids.contains(&hit.memory.id)
                && !corpus.needs_review_ids.contains(&hit.memory.id)
                && !corpus.superseded_old_ids.contains(&hit.memory.id)
                && !corpus.indexed_ids.contains(&hit.memory.id),
            "[{mode_label}] ambient boundary leak on '{}': {}",
            neg.id,
            hit.memory.slug
        );
    }

    let returned_slugs: HashSet<&str> = resp
        .pinned
        .iter()
        .map(|m| m.slug.as_str())
        .chain(resp.ambient.iter().map(|h| h.memory.slug.as_str()))
        .collect();
    for forbidden in &neg.forbidden_slugs {
        ensure!(
            !returned_slugs.contains(forbidden),
            "[{mode_label}] forbidden memory '{forbidden}' leaked on '{}' ({:?})",
            neg.id,
            neg.kind
        );
    }

    if neg.require_empty_ambient {
        ensure!(
            resp.ambient.is_empty(),
            "[{mode_label}] expected 0 ambient hits on '{}' ({:?}), got: {:?}",
            neg.id,
            neg.kind,
            resp.ambient
                .iter()
                .map(|h| format!("{} (score={:.3}, {})", h.memory.slug, h.score, h.reason))
                .collect::<Vec<_>>()
        );
    }

    if neg.kind == NegativeKind::IndexedNotAutoInjected {
        ensure!(
            resp.indexed_concepts
                .iter()
                .any(|c| c == "disaster-recovery"),
            "[{mode_label}] indexed concept 'disaster-recovery' missing from [MEMORY INDEX]"
        );
    }
    Ok(())
}

#[tokio::test]
async fn zero_leakage_across_projects_hidden_needs_review_scopes_superseded_and_noise() -> Result<()>
{
    let (_dir, _store, corpus, _synth, hybrid_engine, lexical_engine) =
        setup_seeded_engines().await?;

    let negatives = negative_control_queries();
    for (mode_label, engine) in [("hybrid", &hybrid_engine), ("lexical", &lexical_engine)] {
        for neg in &negatives {
            assert_negative_query_zero_leaks(mode_label, engine, &corpus, neg).await?;
        }
    }

    // Positive controls for agent scope, mode scope, and explicit indexed search
    let ios_scoped = hybrid_engine
        .recall(&RecallRequest {
            project_slug: PRIMARY_PROJECT.to_string(),
            query: "IOS_NOTARY_KEYCHAIN_PROFILE".to_string(),
            agent_id: Some("ios-builder".to_string()),
            mode: Some(SkillMode::Build),
            ..RecallRequest::default()
        })
        .await?;
    ensure!(
        ios_scoped
            .ambient
            .iter()
            .any(|h| h.memory.slug == "ios-builder-signing-profile"),
        "matching agent 'ios-builder' should recall its scoped memory"
    );

    let mode_scoped = hybrid_engine
        .recall(&RecallRequest {
            project_slug: PRIMARY_PROJECT.to_string(),
            query: "CODEGEN_INCREMENTAL_STAMP".to_string(),
            agent_id: Some("rust-worker".to_string()),
            mode: Some(SkillMode::Build),
            ..RecallRequest::default()
        })
        .await?;
    ensure!(
        mode_scoped
            .ambient
            .iter()
            .any(|h| h.memory.slug == "build-mode-codegen-cache"),
        "matching mode SkillMode::Build should recall its scoped memory"
    );

    let explicit_indexed = hybrid_engine
        .search_memories(
            PRIMARY_PROJECT,
            "INDEXED_DR_PLAYBOOK_V2",
            &[],
            &[],
            &[MemoryRecallMode::Indexed],
            Some("rust-worker"),
            Some(SkillMode::Build),
            5,
            None,
        )
        .await?;
    ensure!(
        explicit_indexed
            .iter()
            .any(|h| h.memory.slug == "disaster-recovery-runbook"),
        "explicit search_memories should find indexed runbook"
    );

    Ok(())
}

async fn evaluate_dedup_suite(
    engine: &MemoryEngine,
    lexical_only_subset: bool,
) -> Result<DedupMetrics> {
    let probes = dedup_evaluation_probes();
    let mut metrics = DedupMetrics::default();

    for probe in probes {
        if lexical_only_subset
            && probe.expected_duplicate_slug.is_some()
            && !probe.lexical_detectable
        {
            continue;
        }
        let concepts: Vec<String> = probe.concepts.iter().map(|s| (*s).to_string()).collect();
        let hits = engine
            .find_similar_memories(PRIMARY_PROJECT, probe.title, probe.body, &concepts, None)
            .await?;

        match probe.expected_duplicate_slug {
            Some(expected_slug) => {
                if hits.iter().any(|h| h.memory.slug == expected_slug) {
                    metrics.true_positives += 1;
                } else {
                    metrics.false_negatives += 1;
                    metrics.details.push(format!(
                        "FN {} (expected '{expected_slug}', got {:?})",
                        probe.id,
                        hits.iter()
                            .map(|h| format!("{} ({})", h.memory.slug, h.reason))
                            .collect::<Vec<_>>()
                    ));
                }
            }
            None => {
                if hits.is_empty() {
                    metrics.true_negatives += 1;
                } else {
                    metrics.false_positives += 1;
                    metrics.details.push(format!(
                        "FP {} (expected none, got {:?})",
                        probe.id,
                        hits.iter()
                            .map(|h| format!("{} ({})", h.memory.slug, h.reason))
                            .collect::<Vec<_>>()
                    ));
                }
            }
        }
    }

    Ok(metrics.finalize())
}

#[tokio::test]
async fn dedup_precision_and_recall_hybrid_and_lexical_fallback() -> Result<()> {
    let (_dir, _store, _corpus, _synth, hybrid_engine, lexical_engine) =
        setup_seeded_engines().await?;

    let hybrid_dedup = evaluate_dedup_suite(&hybrid_engine, false).await?;
    let lexical_dedup = evaluate_dedup_suite(&lexical_engine, true).await?;

    println!(
        "\n### Dedup Precision & Recall (Synthetic 768-dim & Lexical Fallback)\n\
         | Mode | TP | FP | FN | TN | Precision | Recall |\n\
         | :--- | ---: | ---: | ---: | ---: | ---: | ---: |\n\
         | Hybrid (Cosine >= 0.88 + Jaccard/Title) | {} | {} | {} | {} | {:.3} | {:.3} |\n\
         | Lexical Fallback (Jaccard >= 0.55 / Title) | {} | {} | {} | {} | {:.3} | {:.3} |",
        hybrid_dedup.true_positives,
        hybrid_dedup.false_positives,
        hybrid_dedup.false_negatives,
        hybrid_dedup.true_negatives,
        hybrid_dedup.precision,
        hybrid_dedup.recall,
        lexical_dedup.true_positives,
        lexical_dedup.false_positives,
        lexical_dedup.false_negatives,
        lexical_dedup.true_negatives,
        lexical_dedup.precision,
        lexical_dedup.recall,
    );

    ensure!(
        hybrid_dedup.precision >= 0.90 && hybrid_dedup.recall >= 0.90,
        "Hybrid dedup fell below 0.90 bar (P={:.3}, R={:.3}): {:?}",
        hybrid_dedup.precision,
        hybrid_dedup.recall,
        hybrid_dedup.details
    );
    ensure!(
        lexical_dedup.precision >= 0.90 && lexical_dedup.recall >= 0.90,
        "Lexical fallback dedup fell below 0.90 bar (P={:.3}, R={:.3}): {:?}",
        lexical_dedup.precision,
        lexical_dedup.recall,
        lexical_dedup.details
    );

    Ok(())
}

/// Fast CI-safe 1,000-memory scale smoke test verifying cache footprint, needle recall, and
/// sub-threshold latency even under unoptimized CI debug builds.
#[tokio::test]
async fn scale_smoke_1000_memories_ci_safe() -> Result<()> {
    let dir = TempDirGuard::new("bridge-mem-scale-1k")?;
    let store: Arc<dyn BridgeStore> = Arc::new(SqliteStore::open_in_memory()?);
    let slug = "scale-smoke-1k";
    store
        .upsert_project(UpsertProject {
            slug: slug.to_string(),
            name: "Scale Smoke 1k".to_string(),
            repo: None,
            default_branch: Some("main".to_string()),
            goal: None,
            codepaths: None,
            conventions: None,
            discord_channel_id: None,
            discord_webhook_url: None,
        })
        .await?;

    let synth = Arc::new(TestTopicEmbeddingProvider::new());
    let engine = build_engine(
        &store,
        Arc::clone(&synth) as Arc<dyn EmbeddingProvider>,
        dir.0.clone(),
    );

    let now = now_rfc3339();
    let needle_title = "Needle SQLite Busy Snapshot Recovery";
    let needle_body = "Always use BEGIN IMMEDIATE transactions to avoid NEEDLE_SQLITE_BUSY_9001 lock upgrades under concurrent WAL readers.";
    let needle = store
        .create_memory(CreateProjectMemory {
            project_slug: slug.to_string(),
            slug: Some("needle-sqlite-busy-9001".to_string()),
            title: needle_title.to_string(),
            body: needle_body.to_string(),
            recall: MemoryRecallMode::Ambient,
            kind: "gotcha".to_string(),
            concepts: vec!["sqlite".to_string(), "transactions".to_string()],
            triggers: vec![
                "crates/storage/src/tx/**".to_string(),
                "NEEDLE_SQLITE_BUSY_9001".to_string(),
            ],
            priority: 80,
            author_id: "alice".to_string(),
            ..CreateProjectMemory::default()
        })
        .await?;
    let needle_vec = synth.embed_text(&format!("{needle_title}\n{needle_body}"));
    store
        .upsert_memory_embedding(MemoryEmbeddingRecord {
            memory_id: needle.id.clone(),
            project_slug: slug.to_string(),
            provider: synth.name().to_string(),
            model: synth.model().to_string(),
            dims: EMBEDDING_DIMS,
            content_hash: needle.content_hash.clone(),
            vector: needle_vec.clone(),
            updated_at: now.clone(),
        })
        .await?;

    // Populate 999 additional memories (10 pinned, 90 indexed, 899 ambient) with 768-dim vectors
    for i in 1..1_000_usize {
        let recall = if i <= 10 {
            MemoryRecallMode::Pinned
        } else if i <= 100 {
            MemoryRecallMode::Indexed
        } else {
            MemoryRecallMode::Ambient
        };
        let domain_idx = i % 8;
        let mem = store
            .create_memory(CreateProjectMemory {
                project_slug: slug.to_string(),
                slug: Some(format!("bulk-mem-{i:04}")),
                title: format!("Engineering Guideline #{i:04} for Domain {domain_idx}"),
                body: format!(
                    "Synthetic operational guideline #{i} covering subsystem {domain_idx}, batch pipeline hygiene, and deterministic testing rule REF_{i:04}."
                ),
                recall,
                kind: "decision".to_string(),
                concepts: vec![format!("domain-{domain_idx}"), format!("topic-{}", i % 32)],
                triggers: if i % 5 == 0 {
                    vec![format!("crates/mod-{domain_idx}/src/file_{i:04}.rs")]
                } else {
                    Vec::new()
                },
                priority: u8::try_from(20 + (i % 60)).unwrap_or(50),
                author_id: "alice".to_string(),
                ..CreateProjectMemory::default()
            })
            .await?;

        let vec = seeded_subspace_vector(0x5000 + u64::try_from(i).unwrap_or(0), 640, 768);
        store
            .upsert_memory_embedding(MemoryEmbeddingRecord {
                memory_id: mem.id.clone(),
                project_slug: slug.to_string(),
                provider: synth.name().to_string(),
                model: synth.model().to_string(),
                dims: EMBEDDING_DIMS,
                content_hash: mem.content_hash.clone(),
                vector: vec.clone(),
                updated_at: now.clone(),
            })
            .await?;
        engine.vector_cache().upsert(
            slug,
            VectorEntry {
                memory_id: mem.id,
                provider: synth.name().to_string(),
                model: synth.model().to_string(),
                dims: EMBEDDING_DIMS,
                content_hash: mem.content_hash,
                vector: vec,
            },
        );
    }

    // Reload cleanly from SQLite so cache hydration is exercised end-to-end
    engine.vector_cache().invalidate_project(slug);
    let hydrate_start = Instant::now();
    engine
        .vector_cache()
        .ensure_loaded(store.as_ref(), slug)
        .await?;
    let hydrate_ms = hydrate_start.elapsed().as_secs_f64() * 1_000.0;
    ensure!(engine.vector_cache().len_for_project(slug) == 1_000);

    let ram_bytes = engine.vector_cache().estimated_memory_bytes(slug);
    let ram_mib = usize_to_f64(ram_bytes) / (1024.0 * 1024.0);
    ensure!(
        ram_mib < 4.5,
        "1,000-memory 768-dim vector cache exceeded 4.5 MiB: {ram_mib:.2} MiB"
    );

    // Measure warm cosine search + full MemoryEngine::recall
    let cos_start = Instant::now();
    let cos_hits = engine
        .vector_cache()
        .search_cosine(slug, &needle_vec, synth.model(), 10);
    let cos_ms = cos_start.elapsed().as_secs_f64() * 1_000.0;
    ensure!(
        cos_hits.first().is_some_and(|(id, _)| id == &needle.id),
        "expected needle at cosine rank #1"
    );

    let recall_start = Instant::now();
    let resp = engine
        .recall(&RecallRequest {
            project_slug: slug.to_string(),
            query: "concurrent WAL readers hitting NEEDLE_SQLITE_BUSY_9001".to_string(),
            touched_paths: vec!["crates/storage/src/tx/writer.rs".to_string()],
            agent_id: Some("rust-worker".to_string()),
            mode: Some(SkillMode::Build),
            ..RecallRequest::default()
        })
        .await?;
    let recall_ms = recall_start.elapsed().as_secs_f64() * 1_000.0;

    println!(
        "\n### 1,000-Memory CI Scale Smoke\n\
         - Cache hydrate: `{hydrate_ms:.2} ms` (`1000` vectors, `{ram_mib:.2} MiB`)\n\
         - Cosine top-10: `{cos_ms:.3} ms`\n\
         - Full hybrid recall: `{recall_ms:.2} ms` (top hit: `{}`)",
        resp.ambient
            .first()
            .map_or("<none>", |h| h.memory.slug.as_str())
    );

    ensure!(
        resp.ambient
            .first()
            .is_some_and(|h| h.memory.id == needle.id),
        "expected needle at hybrid recall rank #1, got {:?}",
        resp.ambient
            .iter()
            .map(|h| &h.memory.slug)
            .collect::<Vec<_>>()
    );

    // Tight release bound; generous debug bound so unoptimized CI never flakes.
    #[cfg(not(debug_assertions))]
    let max_recall_ms = 50.0_f64;
    #[cfg(debug_assertions)]
    let max_recall_ms = 1_500.0_f64;

    ensure!(
        recall_ms < max_recall_ms,
        "1,000-memory recall took {recall_ms:.2} ms (bound: {max_recall_ms:.1} ms)"
    );

    Ok(())
}
