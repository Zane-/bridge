//! Project Memory Engine: pluggable dense embeddings, per-project in-memory vector cache,
//! hybrid `RRF` (`k = 60`) recall & dedup, trusted default-branch `.bridge/memory/` loader,
//! optional atomic disk mirror, and background embedder worker.

pub mod budget;
pub mod embeddings;
pub mod index;
pub mod mirror;
pub mod recall;
pub mod repo_loader;
mod scoring;
pub mod worker;

#[cfg(test)]
mod tests;

pub use budget::{
    AUTO_CAPTURED_META_KEY, PINNED_BUDGET_APPROVAL_ID_META_KEY, PINNED_BUDGET_BLOCKED_META_KEY,
    PinnedBudgetAction, PinnedBudgetOutcome, REQUESTED_RECALL_META_KEY,
    ResolvePinnedBudgetResponse, StagedBudgetDecision, auto_cancel_pinned_budget_approvals,
    clear_pinned_staging_meta, enforce_pinned_budget_or_stage, evaluate_project_pinned_budget,
    mark_pinned_budget_staged_meta, reconcile_pinned_budget_decision,
    resolve_pinned_budget_overflow, stage_memory_for_budget_decision,
};

pub use embeddings::{
    DEFAULT_EMBEDDING_BATCH_SIZE, DEFAULT_EMBEDDING_DIMENSIONS, DEFAULT_EMBEDDING_PROVIDER,
    DEFAULT_EMBEDDING_TIMEOUT_MS, DEFAULT_GEMINI_API_KEY_ENV, DEFAULT_GEMINI_BASE_URL,
    DEFAULT_GEMINI_DIMENSIONS, DEFAULT_GEMINI_MODEL, DEFAULT_OLLAMA_BASE_URL, DEFAULT_OLLAMA_MODEL,
    DEFAULT_OPENAI_API_KEY_ENV, DEFAULT_OPENAI_BASE_URL, DEFAULT_OPENAI_DIMENSIONS,
    DEFAULT_OPENAI_MODEL, ENV_MEMORY_EMBEDDING_API_KEY_ENV, ENV_MEMORY_EMBEDDING_BATCH_SIZE,
    ENV_MEMORY_EMBEDDING_DIMENSIONS, ENV_MEMORY_EMBEDDING_MODEL, ENV_MEMORY_EMBEDDING_PROVIDER,
    ENV_MEMORY_EMBEDDING_TIMEOUT_MS, ENV_MEMORY_EMBEDDING_URL, EmbeddingConfig, EmbeddingHealth,
    EmbeddingProvider, EmbeddingProviderRegistry, GeminiEmbeddingProvider, LexicalFallbackProvider,
    OllamaEmbeddingProvider, OpenAiCompatEmbeddingProvider, format_memory_for_embedding,
};
pub use index::{ProjectVectorCache, ProjectVectorIndex, VectorEntry, dot_product_normalized};
pub use mirror::{
    MemoryImportOutcome, MirrorSyncSummary, export_memories_to_files, export_project_memories,
    import_project_memories, import_project_memories_with_budget, mirror_file_path,
    project_mirror_dir, remove_mirrored_memory, sync_project_mirror, write_mirrored_memory,
};
pub use recall::{
    EffectiveMemoriesResult, MemoryEngine, NOMIC_EMBED_TEXT_DEFAULT_MIN_SIMILARITY,
    PRIORITY_TIEBREAK_WEIGHT, QUERY_EMBEDDING_CACHE_DEFAULT_TTL,
    QUERY_EMBEDDING_CACHE_MAX_PER_PROJECT, QUERY_EMBEDDING_CACHE_MAX_TOTAL,
    QUERY_EMBEDDING_CACHE_NAMESPACE, QUERY_EMBEDDING_CACHE_SCHEMA_VERSION, RRF_K, RRF_WEIGHT_BM25,
    RRF_WEIGHT_TRIGGER, RRF_WEIGHT_VECTOR, RecallRequest, ReindexSummary, SIMILAR_COSINE_THRESHOLD,
    SIMILAR_LEXICAL_JACCARD_THRESHOLD, default_query_embedding_cache_config,
    effective_min_similarity, glob_matches, score_memory_triggers,
};
pub use repo_loader::{
    MAX_REPO_MEMORY_FILE_BYTES, MAX_REPO_MEMORY_FILES, RepoMemoriesOutcome, RepoMemoryCache,
    apply_repo_memory_overrides, load_trusted_repo_memories,
};
pub use worker::{
    EMBEDDER_MAX_BACKOFF, EMBEDDER_SWEEP_INTERVAL, EmbedderPassReport, run_embedder_pass,
    run_memory_embedder,
};
