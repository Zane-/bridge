//! Background memory embedder worker.
//!
//! Wakes immediately on [`MemoryEngine::embed_notify`] or every 30 seconds, queries stale
//! non-hidden memories per project, computes dense vectors in batches, persists them via
//! [`bridge_core::BridgeStore::upsert_memory_embedding`], and updates [`crate::memory::ProjectVectorCache`]
//! in-place. Applies bounded exponential backoff when an embedding provider is temporarily offline.

use std::sync::Arc;
use std::time::Duration;

use bridge_core::{BridgeResult, MemoryEmbeddingRecord, now_rfc3339};
use tokio::sync::watch;
use tracing::{debug, warn};

use crate::memory::embeddings::format_memory_for_embedding;
use crate::memory::index::VectorEntry;
use crate::memory::recall::MemoryEngine;

/// Default periodic sweep interval when healthy (`30s`).
pub const EMBEDDER_SWEEP_INTERVAL: Duration = Duration::from_secs(30);
/// Upper bound on backoff interval when the embedding backend is offline (`5m`).
pub const EMBEDDER_MAX_BACKOFF: Duration = Duration::from_secs(300);
/// Maximum batches processed per project during a single sweep pass so one project cannot starve others.
const MAX_BATCHES_PER_PROJECT_PASS: usize = 8;

/// Summary of one [`run_embedder_pass`] sweep across all projects.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EmbedderPassReport {
    /// Total memories embedded and cached during this pass.
    pub embedded: usize,
    /// Number of projects whose embedding provider returned an error during this pass.
    pub provider_errors: usize,
    /// `true` when at least one project still had more stale memories beyond the per-pass batch cap.
    pub more_remaining: bool,
}

/// Runs one incremental embedding pass across all known projects.
///
/// # Errors
/// Returns a storage error if listing projects fails. Per-project embedding backend errors are
/// counted in [`EmbedderPassReport::provider_errors`] without aborting other projects.
pub async fn run_embedder_pass(engine: &MemoryEngine) -> BridgeResult<EmbedderPassReport> {
    let projects = engine.store().list_projects().await?;
    let batch_size = engine.default_config().effective_batch_size();
    let mut report = EmbedderPassReport::default();

    for project in projects {
        let slug = project.slug.trim().to_ascii_lowercase();
        embed_project_stale_memories(engine, &slug, batch_size, &mut report).await;
    }

    Ok(report)
}

async fn embed_project_stale_memories(
    engine: &MemoryEngine,
    slug: &str,
    batch_size: usize,
    report: &mut EmbedderPassReport,
) {
    let settings = match engine.store().get_memory_settings(slug).await {
        Ok(s) => s,
        Err(err) => {
            warn!(
                project = %slug,
                error = %err,
                "memory embedder failed to read project memory settings"
            );
            return;
        }
    };
    let provider = engine.resolve_provider(&settings);
    if provider.is_lexical_only() {
        return;
    }

    for batch_idx in 0..MAX_BATCHES_PER_PROJECT_PASS {
        let stale = match engine
            .store()
            .list_stale_memories_for_embedding(slug, provider.name(), provider.model(), batch_size)
            .await
        {
            Ok(items) => items,
            Err(err) => {
                warn!(
                    project = %slug,
                    error = %err,
                    "memory embedder failed to query stale memories"
                );
                return;
            }
        };
        if stale.is_empty() {
            return;
        }

        let fetched = stale.len();
        let texts: Vec<String> = stale.iter().map(format_memory_for_embedding).collect();
        let vectors = match provider.embed_batch(&texts).await {
            Ok(vecs) if vecs.len() == fetched => vecs,
            Ok(vecs) => {
                warn!(
                    project = %slug,
                    provider = %provider.name(),
                    expected = fetched,
                    got = vecs.len(),
                    "memory embedder received mismatched vector count; backing off"
                );
                report.provider_errors += 1;
                return;
            }
            Err(err) => {
                debug!(
                    project = %slug,
                    provider = %provider.name(),
                    error = %err,
                    "memory embedder provider unavailable; will retry with backoff"
                );
                report.provider_errors += 1;
                return;
            }
        };

        let now = now_rfc3339();
        for (memory, vector) in stale.into_iter().zip(vectors) {
            let record = MemoryEmbeddingRecord {
                memory_id: memory.id,
                project_slug: slug.to_string(),
                provider: provider.name().to_string(),
                model: provider.model().to_string(),
                dims: vector.len(),
                content_hash: memory.content_hash,
                vector,
                updated_at: now.clone(),
            };
            match engine.store().upsert_memory_embedding(record.clone()).await {
                Ok(()) => {
                    engine
                        .vector_cache()
                        .upsert(slug, VectorEntry::from_record(record));
                    report.embedded += 1;
                }
                Err(err) => {
                    warn!(
                        project = %slug,
                        error = %err,
                        "memory embedder failed to persist embedding record"
                    );
                }
            }
        }

        if fetched < batch_size {
            return;
        }
        if batch_idx + 1 == MAX_BATCHES_PER_PROJECT_PASS {
            report.more_remaining = true;
        }
    }
}

/// Runs the background project-memory embedder loop until `shutdown_rx` signals `true` (or its
/// sender is dropped).
pub async fn run_memory_embedder(
    engine: Arc<MemoryEngine>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let mut backoff = EMBEDDER_SWEEP_INTERVAL;
    let notify = Arc::clone(engine.embed_notify());

    loop {
        if *shutdown_rx.borrow() {
            break;
        }

        match run_embedder_pass(&engine).await {
            Ok(report) => {
                if report.provider_errors > 0 && report.embedded == 0 {
                    backoff = backoff.saturating_mul(2).min(EMBEDDER_MAX_BACKOFF);
                } else {
                    backoff = EMBEDDER_SWEEP_INTERVAL;
                }
                if report.more_remaining && report.provider_errors == 0 {
                    tokio::task::yield_now().await;
                    continue;
                }
            }
            Err(err) => {
                warn!(error = %err, "memory embedder sweep failed; will retry");
                backoff = backoff.saturating_mul(2).min(EMBEDDER_MAX_BACKOFF);
            }
        }

        tokio::select! {
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    break;
                }
            }
            () = notify.notified() => {
                backoff = EMBEDDER_SWEEP_INTERVAL;
            }
            () = tokio::time::sleep(backoff) => {}
        }
    }
}
