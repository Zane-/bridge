//! Milestone M1 E2E gate tests for `PersistentTtlCache<V>`, `CacheLifecycleRegistry`,
//! `MemoryEngine` persisted query-embedding cache, `GET /api/cache/stats`, and 10K-entry
//! lookup/flush/reload performance.

mod common;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use async_trait::async_trait;
use bridge_connectors::GitHubBridge;
use bridge_core::{
    AgentRole, BridgeError, BridgeResult, BridgeStore, CachePersistenceStore, CacheStats, Clock,
    CreateProjectMemory, CreateToken, FakeClock, InMemoryCachePersistenceStore,
    MAX_CACHE_ENTRY_BYTES, MemberRole, MemoryRecallMode, PersistedCacheEntry, UpsertProject,
    l2_normalize,
};
use bridge_server::cache::{
    CacheLifecycleRegistry, ManagedTtlCache, PersistentTtlCache, TtlCacheConfig, run_cache_sweeper,
};
use bridge_server::memory::{
    EmbeddingConfig, EmbeddingHealth, EmbeddingProvider, MemoryEngine,
    QUERY_EMBEDDING_CACHE_NAMESPACE, QUERY_EMBEDDING_CACHE_SCHEMA_VERSION, RecallRequest,
    default_query_embedding_cache_config,
};
use bridge_server::{
    AppState, AuthConfig, BridgeRuntimeStatus, DiscordBridgeStatus, GitHubBridgeHooks,
    GitHubBridgeStatus, build_router,
};
use bridge_store::SqliteStore;
use common::FakeCommandRunner;
use reqwest::{Client, StatusCode};
use serde_json::Value;
use tokio::net::TcpListener;
use tokio::sync::watch;
use uuid::Uuid;

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(tag: &str) -> Result<Self> {
        let dir = std::env::temp_dir().join(format!("bridge-ttl-cache-{tag}-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Counting hermetic [`EmbeddingProvider`] that records every `embed_batch` call and returns
/// deterministic orthogonal topic vectors (unnormalized on purpose so tests verify L2 normalization
/// before caching).
struct CountingEmbeddingProvider {
    model: String,
    embed_calls: Arc<AtomicUsize>,
}

impl CountingEmbeddingProvider {
    fn new(model: &str) -> (Self, Arc<AtomicUsize>) {
        let counter = Arc::new(AtomicUsize::new(0));
        (
            Self {
                model: model.to_string(),
                embed_calls: Arc::clone(&counter),
            },
            counter,
        )
    }

    fn raw_vector(text: &str) -> Vec<f32> {
        let lower = text.to_ascii_lowercase();
        let mut vec = vec![0.0_f32; 4];
        if lower.contains("signing") || lower.contains("xcode") || lower.contains("provisioning") {
            vec[0] = 3.0;
            vec[1] = 4.0; // norm = 5.0 (intentionally non-unit to test L2 normalization)
        } else if lower.contains("sqlite") || lower.contains("migration") || lower.contains("wal") {
            vec[1] = 2.0;
        } else if lower.contains("cache") || lower.contains("ttl") || lower.contains("eviction") {
            vec[2] = 2.0;
        } else {
            vec[3] = 2.0;
        }
        vec
    }
}

#[async_trait]
impl EmbeddingProvider for CountingEmbeddingProvider {
    fn name(&self) -> &'static str {
        "counting_mock"
    }

    fn model(&self) -> &str {
        &self.model
    }

    fn dimensions(&self) -> usize {
        4
    }

    async fn embed_batch(&self, texts: &[String]) -> BridgeResult<Vec<Vec<f32>>> {
        self.embed_calls.fetch_add(1, Ordering::SeqCst);
        Ok(texts.iter().map(|t| Self::raw_vector(t)).collect())
    }

    async fn health_check(&self) -> EmbeddingHealth {
        EmbeddingHealth {
            available: true,
            provider: self.name().to_string(),
            model: Some(self.model.clone()),
            dimensions: Some(4),
            reason: None,
        }
    }
}

/// Persistence fake whose calls always fail with [`BridgeError::Storage`] to verify fail-open
/// isolation in [`CacheLifecycleRegistry`].
struct FailingPersistenceStore;

#[async_trait]
impl CachePersistenceStore for FailingPersistenceStore {
    async fn load_valid_entries(
        &self,
        _namespace: &str,
        _schema_version: u32,
        _now_epoch_ms: i64,
        _limit: usize,
    ) -> BridgeResult<Vec<PersistedCacheEntry>> {
        Err(BridgeError::Storage("injected read failure".to_string()))
    }

    async fn count_schema_mismatches(
        &self,
        _namespace: &str,
        _schema_version: u32,
        _now_epoch_ms: i64,
    ) -> BridgeResult<usize> {
        Err(BridgeError::Storage("injected count failure".to_string()))
    }

    async fn prune_stale_versions(
        &self,
        _namespace: &str,
        _current_schema_version: u32,
    ) -> BridgeResult<usize> {
        Err(BridgeError::Storage("injected prune failure".to_string()))
    }

    async fn save_entries(
        &self,
        _namespace: &str,
        _entries: &[PersistedCacheEntry],
        _replace_namespace: bool,
    ) -> BridgeResult<usize> {
        Err(BridgeError::Storage("injected write failure".to_string()))
    }

    async fn prune_expired(&self, _now_epoch_ms: i64) -> BridgeResult<usize> {
        Err(BridgeError::Storage(
            "injected prune_expired failure".to_string(),
        ))
    }

    async fn invalidate_project(
        &self,
        _namespace: &str,
        _project_slug: &str,
    ) -> BridgeResult<usize> {
        Err(BridgeError::Storage(
            "injected invalidate failure".to_string(),
        ))
    }

    async fn invalidate_namespace(&self, _namespace: &str) -> BridgeResult<usize> {
        Err(BridgeError::Storage(
            "injected invalidate_namespace failure".to_string(),
        ))
    }
}

fn make_test_config(
    namespace: &str,
    max_entries_per_project: usize,
    max_total_entries: usize,
) -> TtlCacheConfig {
    TtlCacheConfig {
        namespace: namespace.to_string(),
        schema_version: 1,
        default_ttl: Duration::from_secs(60),
        max_entries_per_project,
        max_total_entries,
        max_entry_bytes: MAX_CACHE_ENTRY_BYTES,
    }
}

async fn seed_project_and_memory(
    store: &Arc<dyn BridgeStore>,
    engine: &MemoryEngine,
    slug: &str,
    title: &str,
    body: &str,
) -> Result<String> {
    let _ = store
        .upsert_project(UpsertProject {
            slug: slug.to_string(),
            name: slug.to_string(),
            repo: None,
            default_branch: Some("main".to_string()),
            goal: None,
            codepaths: None,
            conventions: None,
            discord_channel_id: None,
            discord_webhook_url: None,
        })
        .await?;
    let mem = store
        .create_memory(CreateProjectMemory {
            project_slug: slug.to_string(),
            title: title.to_string(),
            body: body.to_string(),
            recall: MemoryRecallMode::Ambient,
            author_id: "owner-admin".to_string(),
            ..CreateProjectMemory::default()
        })
        .await?;
    let embedded = engine.embed_memory_now(slug, &mem.id).await?;
    ensure!(embedded, "expected memory {} to be embedded", mem.id);
    Ok(mem.id)
}

fn assert_lru_and_project_isolation(cache: &PersistentTtlCache<String>) {
    // 1. Deterministic LRU eviction under per-project cap EVEN WHEN FakeClock does not advance!
    assert!(cache.insert("alpha", "k1".into(), "v1".into(), None));
    assert!(cache.insert("alpha", "k2".into(), "v2".into(), None));
    // Touch k1 at the exact same clock timestamp: access_seq tie-breaker makes k2 the LRU victim.
    assert_eq!(cache.get("alpha", "k1").as_deref(), Some("v1"));
    assert!(cache.insert("alpha", "k3".into(), "v3".into(), None));

    assert_eq!(
        cache.get("alpha", "k2"),
        None,
        "k2 must be deterministically evicted via access_seq tie-breaker"
    );
    assert_eq!(cache.get("alpha", "k1").as_deref(), Some("v1"));
    assert_eq!(cache.get("alpha", "k3").as_deref(), Some("v3"));
    assert_eq!(cache.stats().evictions, 1);

    // 2. Strict project isolation + global capacity cap (max_total_entries = 3).
    assert!(cache.insert("beta", "k1".into(), "beta-v1".into(), None));
    assert_eq!(cache.get("alpha", "k1").as_deref(), Some("v1"));
    assert_eq!(cache.get("beta", "k1").as_deref(), Some("beta-v1"));
    assert_eq!(
        cache.get("beta", "k3"),
        None,
        "beta must never see alpha:k3"
    );

    // Touch alpha:k1 and beta:k1 so alpha:k3 is globally least recently accessed.
    assert_eq!(cache.get("alpha", "k1").as_deref(), Some("v1"));
    assert_eq!(cache.get("beta", "k1").as_deref(), Some("beta-v1"));
    assert!(cache.insert("gamma", "g1".into(), "gamma-v1".into(), None));
    assert_eq!(cache.len(), 3);
    assert_eq!(
        cache.get("alpha", "k3"),
        None,
        "alpha:k3 must be globally evicted when max_total_entries=3 is exceeded"
    );
    assert_eq!(cache.get("gamma", "g1").as_deref(), Some("gamma-v1"));
}

#[tokio::test]
async fn ttl_cache_contract_fake_clock_lru_isolation_epochs_and_sweep() {
    let clock = Arc::new(FakeClock::new(1_700_000_000_000));
    let persistence = Arc::new(InMemoryCachePersistenceStore::new());
    let mut cfg = make_test_config("unit.contract", 2, 3);
    cfg.max_entry_bytes = 64;
    let cache = PersistentTtlCache::<String>::new(
        cfg,
        Arc::clone(&clock) as Arc<dyn Clock>,
        Arc::clone(&persistence) as Arc<dyn CachePersistenceStore>,
    );

    // Zero TTL and oversized payloads are cleanly skipped without panics or leaks.
    assert!(!cache.insert("alpha", "zero-ttl".into(), "v".into(), Some(Duration::ZERO)));
    assert!(!cache.insert(
        "alpha",
        "too-big".into(),
        "x".repeat(128),
        Some(Duration::from_secs(10)),
    ));
    assert_eq!(cache.len(), 0);

    assert_lru_and_project_isolation(&cache);

    // 3. TTL hit/expiry boundary semantics (`expires_at_ms > now` is live, `<= now` is expired).
    cache.invalidate_all();
    assert!(cache.insert(
        "alpha",
        "short".into(),
        "ephemeral".into(),
        Some(Duration::from_secs(10)),
    ));
    assert!(cache.insert(
        "alpha",
        "long".into(),
        "durable".into(),
        Some(Duration::from_secs(120)),
    ));
    clock.advance_ms(9_999);
    assert_eq!(cache.get("alpha", "short").as_deref(), Some("ephemeral"));
    clock.advance_ms(1); // exactly at expires_at_ms -> expired!
    let expired_before = cache.stats().expired_evictions;
    assert_eq!(cache.get("alpha", "short"), None);
    assert_eq!(cache.stats().expired_evictions, expired_before + 1);
    assert_eq!(cache.get("alpha", "long").as_deref(), Some("durable"));

    // 4. Concurrent epoch race rejection: begin_load + invalidate_project -> commit_loaded = false.
    let token_a = cache.begin_load("alpha");
    let token_b = cache.begin_load("beta");
    cache.invalidate_project("alpha");
    assert!(
        !cache.commit_loaded(&token_a, "alpha", "stale".into(), "old-val".into(), None),
        "stale in-flight load for invalidated project must be rejected"
    );
    assert_eq!(cache.get("alpha", "stale"), None);
    // Unrelated project beta's epoch did not advance, so its token still commits!
    assert!(
        cache.commit_loaded(&token_b, "beta", "fresh".into(), "beta-fresh".into(), None),
        "project invalidation must not reject unrelated project's epoch token"
    );
    assert_eq!(cache.get("beta", "fresh").as_deref(), Some("beta-fresh"));

    // Global invalidation rejects all outstanding tokens.
    let token_global = cache.begin_load("beta");
    cache.invalidate_all();
    assert!(
        !cache.commit_loaded(&token_global, "beta", "stale2".into(), "old".into(), None),
        "invalidate_all must reject outstanding epoch tokens"
    );

    // 5. sweep_expired removes all expired entries and prunes empty partitions.
    assert!(cache.insert(
        "alpha",
        "exp1".into(),
        "1".into(),
        Some(Duration::from_secs(5)),
    ));
    assert!(cache.insert(
        "beta",
        "exp2".into(),
        "2".into(),
        Some(Duration::from_secs(5)),
    ));
    assert!(cache.insert(
        "beta",
        "keep".into(),
        "3".into(),
        Some(Duration::from_secs(60)),
    ));
    clock.advance_secs(10);
    let swept = cache.sweep_expired();
    assert_eq!(swept, 2);
    assert_eq!(cache.len(), 1);
    assert_eq!(cache.get("beta", "keep").as_deref(), Some("3"));
    assert!(cache.remove("beta", "keep"));
    assert!(cache.is_empty());
}

fn mock_embedding_config() -> EmbeddingConfig {
    EmbeddingConfig {
        provider: "counting_mock".to_string(),
        base_url: String::new(),
        model: "mock-embed-v1".to_string(),
        dimensions: 4,
        timeout_ms: 2_500,
        api_key_env: None,
        batch_size: 16,
    }
}

async fn populate_hub_1_and_flush(
    db_path: &std::path::Path,
    data_dir: &std::path::Path,
    clock: &Arc<FakeClock>,
    query_a: &str,
    query_b: &str,
    secret_token: &str,
) -> Result<usize> {
    let sqlite = Arc::new(SqliteStore::open(db_path)?);
    let store_dyn: Arc<dyn BridgeStore> = Arc::clone(&sqlite) as Arc<dyn BridgeStore>;
    let persistence: Arc<dyn CachePersistenceStore> =
        Arc::clone(&sqlite) as Arc<dyn CachePersistenceStore>;

    let (provider, embed_calls) = CountingEmbeddingProvider::new("mock-embed-v1");
    let engine = Arc::new(
        MemoryEngine::with_provider(
            Arc::clone(&store_dyn),
            mock_embedding_config(),
            Arc::new(provider),
            data_dir.to_path_buf(),
        )
        .with_cache_persistence(
            Arc::clone(clock) as Arc<dyn Clock>,
            Arc::clone(&persistence),
        ),
    );

    let registry_1 = Arc::new(CacheLifecycleRegistry::new());
    assert!(registry_1.register(engine.query_embedding_cache()));
    let warm_1 = registry_1.warm_all().await;
    assert_eq!(warm_1.len(), 1);
    assert_eq!(warm_1[0].reloaded, 0);

    let _ = seed_project_and_memory(
        &store_dyn,
        &engine,
        "proj-a",
        "iOS Provisioning Guide",
        "Isolate Xcode signing and provisioning profile derivedData paths.",
    )
    .await?;
    let _ = seed_project_and_memory(
        &store_dyn,
        &engine,
        "proj-b",
        "SQLite WAL Checkpoints",
        "Run SQLite WAL migration checkpoints safely before backups.",
    )
    .await?;

    // Reset counter after initial memory embedding so we count only query embeddings.
    embed_calls.store(0, Ordering::SeqCst);

    // Cold miss on Project A -> 1 embed call.
    let alpha_cold = engine
        .recall(&RecallRequest {
            project_slug: "proj-a".to_string(),
            query: query_a.to_string(),
            ..RecallRequest::default()
        })
        .await?;
    assert_eq!(alpha_cold.retrieval_mode, "hybrid");
    assert_eq!(embed_calls.load(Ordering::SeqCst), 1);

    // Warm RAM hit on Project A -> 0 additional embed calls!
    let alpha_warm = engine
        .recall(&RecallRequest {
            project_slug: "proj-a".to_string(),
            query: query_a.to_string(),
            ..RecallRequest::default()
        })
        .await?;
    assert_eq!(alpha_warm.retrieval_mode, "hybrid");
    assert_eq!(embed_calls.load(Ordering::SeqCst), 1);
    assert_eq!(engine.query_embedding_cache().stats().hits, 1);

    // Cold miss on Project B -> 1 embed call (total 2).
    let beta_cold = engine
        .recall(&RecallRequest {
            project_slug: "proj-b".to_string(),
            query: query_b.to_string(),
            ..RecallRequest::default()
        })
        .await?;
    assert_eq!(beta_cold.retrieval_mode, "hybrid");
    assert_eq!(embed_calls.load(Ordering::SeqCst), 2);

    // Insert a short-TTL entry (30s) alongside the 24h long-TTL query embeddings.
    assert!(engine.query_embedding_cache().insert(
        "proj-a",
        "short-lived-probe-key".to_string(),
        l2_normalize(&[1.0, 0.0, 0.0, 0.0]),
        Some(Duration::from_secs(30)),
    ));

    // Graceful shutdown flush -> atomically persists all 3 live RAM entries to SQLite.
    let flush_reports = registry_1.flush_all().await;
    assert_eq!(flush_reports.len(), 1);
    assert_eq!(flush_reports[0].namespace, QUERY_EMBEDDING_CACHE_NAMESPACE);
    assert_eq!(flush_reports[0].saved, 3);

    verify_persisted_rows_secret_free_and_seed_faults(
        persistence.as_ref(),
        clock.now_epoch_ms(),
        secret_token,
    )
    .await?;

    Ok(embed_calls.load(Ordering::SeqCst))
}

async fn verify_persisted_rows_secret_free_and_seed_faults(
    persistence: &dyn CachePersistenceStore,
    now_ms: i64,
    secret_token: &str,
) -> Result<()> {
    let persisted_rows = persistence
        .load_valid_entries(
            QUERY_EMBEDDING_CACHE_NAMESPACE,
            QUERY_EMBEDDING_CACHE_SCHEMA_VERSION,
            now_ms,
            100,
        )
        .await?;
    assert_eq!(persisted_rows.len(), 3);
    for row in &persisted_rows {
        assert!(
            !row.cache_key.contains("Xcode") && !row.cache_key.contains(secret_token),
            "cache_key must never contain raw query text or secrets"
        );
        let payload_text = String::from_utf8_lossy(&row.payload_bytes);
        assert!(
            !payload_text.contains("Xcode")
                && !payload_text.contains("SQLite")
                && !payload_text.contains(secret_token),
            "persisted payload_bytes must never contain raw query text or secrets"
        );
        let vec: Vec<f32> = serde_json::from_slice(&row.payload_bytes)
            .context("persisted embedding payload must deserialize as Vec<f32>")?;
        let norm: f32 = vec.iter().map(|v| v * v).sum::<f32>().sqrt();
        assert!(
            (norm - 1.0).abs() < 1e-4,
            "persisted query vector must be L2-normalized, got norm={norm}"
        );
    }

    // Seed one schema-mismatched entry AND one corrupt blob entry in SQLite to simulate a
    // schema upgrade + disk corruption before Hub #2 boots.
    let injected = vec![
        PersistedCacheEntry {
            namespace: QUERY_EMBEDDING_CACHE_NAMESPACE.to_string(),
            project_slug: "proj-a".to_string(),
            cache_key: "stale-schema-entry".to_string(),
            schema_version: QUERY_EMBEDDING_CACHE_SCHEMA_VERSION + 1,
            payload_bytes: serde_json::to_vec(&vec![1.0_f32, 0.0, 0.0, 0.0])?,
            created_at_ms: now_ms,
            expires_at_ms: now_ms + 3_600_000,
            last_accessed_at_ms: now_ms,
        },
        PersistedCacheEntry {
            namespace: QUERY_EMBEDDING_CACHE_NAMESPACE.to_string(),
            project_slug: "proj-a".to_string(),
            cache_key: "corrupt-blob-entry".to_string(),
            schema_version: QUERY_EMBEDDING_CACHE_SCHEMA_VERSION,
            payload_bytes: b"{not-valid-f32-vec-json!!!".to_vec(),
            created_at_ms: now_ms,
            expires_at_ms: now_ms + 3_600_000,
            last_accessed_at_ms: now_ms,
        },
    ];
    let _ = persistence
        .save_entries(QUERY_EMBEDDING_CACHE_NAMESPACE, &injected, false)
        .await?;
    Ok(())
}

async fn mint_owner_token(store: &dyn BridgeStore, id: &str, role: AgentRole) -> Result<String> {
    Ok(store
        .create_token(CreateToken {
            name: id.to_string(),
            agent_id: id.to_string(),
            role,
            model: None,
        })
        .await?
        .plaintext)
}

async fn assert_cache_stats_http_rbac(
    store: Arc<dyn BridgeStore>,
    engine: Arc<MemoryEngine>,
    registry: Arc<CacheLifecycleRegistry>,
) -> Result<()> {
    let gh_runner = Arc::new(FakeCommandRunner::new(Vec::new()));
    let gh_bridge = Arc::new(GitHubBridge::new(Arc::clone(&store), gh_runner));
    let bridges = BridgeRuntimeStatus::new(
        GitHubBridgeStatus::default(),
        DiscordBridgeStatus::default(),
    );
    let hooks = Arc::new(
        GitHubBridgeHooks::new(Arc::clone(&store), gh_bridge, None, bridges.clone())
            .with_memory_engine(Arc::clone(&engine)),
    );

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let base_url = format!("http://{}", listener.local_addr()?);
    let app_state = AppState::new(
        Arc::clone(&store),
        hooks,
        AuthConfig::fail_closed(),
        bridges,
        base_url.clone(),
    )
    .with_memory_engine(engine)
    .with_cache_registry(registry);

    let router = build_router(app_state);
    let server_handle = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    let owner_admin = mint_owner_token(store.as_ref(), "owner-admin", AgentRole::Admin).await?;
    let owner_agent = mint_owner_token(store.as_ref(), "owner-agent", AgentRole::Agent).await?;

    let member = store.create_member("Collaborator").await?;
    store
        .set_project_membership(&member.id, "proj-a", MemberRole::Admin)
        .await?;
    let member_token = store
        .create_member_token(
            &member.id,
            CreateToken {
                name: "collab-admin".to_string(),
                agent_id: "collab-admin".to_string(),
                role: AgentRole::Agent,
                model: None,
            },
        )
        .await?
        .plaintext;

    let client = Client::builder().build()?;
    let stats_url = format!("{base_url}/api/cache/stats");

    assert_eq!(
        client.get(&stats_url).send().await?.status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        client
            .get(&stats_url)
            .bearer_auth(&owner_agent)
            .send()
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        client
            .get(&stats_url)
            .bearer_auth(&member_token)
            .send()
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );

    let admin_resp = client
        .get(&stats_url)
        .bearer_auth(&owner_admin)
        .send()
        .await?;
    assert_eq!(admin_resp.status(), StatusCode::OK);
    let body: Value = admin_resp.json().await?;
    let caches: Vec<CacheStats> = serde_json::from_value(body["caches"].clone())?;
    assert_eq!(caches.len(), 1);
    let metrics = &caches[0];
    assert_eq!(metrics.namespace, QUERY_EMBEDDING_CACHE_NAMESPACE);
    assert_eq!(metrics.schema_version, QUERY_EMBEDDING_CACHE_SCHEMA_VERSION);
    assert_eq!(metrics.live_entries, 3); // proj-a:query_a, proj-b:query_b, proj-b:query_a
    assert!(metrics.estimated_bytes > 0);
    assert_eq!(metrics.hits, 2);
    assert_eq!(metrics.misses, 1);
    assert_eq!(metrics.reloaded_on_startup, 2);
    assert_eq!(metrics.pruned_on_startup, 1);
    assert!(metrics.last_reload_ms.is_some());

    server_handle.abort();
    Ok(())
}

#[tokio::test]
async fn sqlite_hub_restart_lifecycle_memory_engine_and_stats_rbac_e2e() -> Result<()> {
    let dir = TempDirGuard::new("restart-e2e")?;
    let db_path = dir.path().join("hub.sqlite");
    let data_dir = dir.path().join("data");
    std::fs::create_dir_all(&data_dir)?;

    let clock = Arc::new(FakeClock::new(1_700_000_000_000));
    let secret_token = "ghp_0123456789abcdef0123456789abcdef0123";
    let query_a = format!("How do we fix Xcode signing provisioning with {secret_token}?");
    let query_b = "How should SQLite WAL migration checkpoints run?";

    // HUB #1: Populate MemoryEngine query-embedding cache + flush on graceful shutdown, then drop.
    let embed_calls_hub1 =
        populate_hub_1_and_flush(&db_path, &data_dir, &clock, &query_a, query_b, secret_token)
            .await?;
    assert_eq!(embed_calls_hub1, 2);

    // Advance FakeClock 60s: expires the 30s short-TTL entry while keeping 24h entries live.
    clock.advance_secs(60);

    // HUB #2: Cold reopen of the SAME SQLite file -> warm_all -> 0 embed calls!
    let sqlite_2 = Arc::new(SqliteStore::open(&db_path)?);
    let store_dyn_2: Arc<dyn BridgeStore> = Arc::clone(&sqlite_2) as Arc<dyn BridgeStore>;
    let persistence_2: Arc<dyn CachePersistenceStore> =
        Arc::clone(&sqlite_2) as Arc<dyn CachePersistenceStore>;

    let (provider_2, embed_calls_2) = CountingEmbeddingProvider::new("mock-embed-v1");
    let engine_2 = Arc::new(
        MemoryEngine::with_provider(
            Arc::clone(&store_dyn_2),
            mock_embedding_config(),
            Arc::new(provider_2),
            data_dir,
        )
        .with_cache_persistence(
            Arc::clone(&clock) as Arc<dyn Clock>,
            Arc::clone(&persistence_2),
        ),
    );
    let registry_2 = Arc::new(CacheLifecycleRegistry::new());
    assert!(registry_2.register(engine_2.query_embedding_cache()));

    let warm_reports = registry_2.warm_all().await;
    assert_eq!(warm_reports.len(), 1);
    let report = &warm_reports[0];
    assert_eq!(report.namespace, QUERY_EMBEDDING_CACHE_NAMESPACE);
    assert_eq!(report.reloaded, 2);
    assert_eq!(report.pruned_expired, 1);
    assert_eq!(report.discarded_schema_mismatch, 1);
    assert_eq!(report.discarded_corrupt, 1);

    // Same recall queries on Hub #2 MUST hit reloaded RAM cache with ZERO calls to provider_2!
    let alpha_restarted = engine_2
        .recall(&RecallRequest {
            project_slug: "proj-a".to_string(),
            query: query_a.clone(),
            ..RecallRequest::default()
        })
        .await?;
    assert_eq!(alpha_restarted.retrieval_mode, "hybrid");
    assert_ne!(alpha_restarted.ambient.len(), 0);

    let beta_restarted = engine_2
        .recall(&RecallRequest {
            project_slug: "proj-b".to_string(),
            query: query_b.to_string(),
            ..RecallRequest::default()
        })
        .await?;
    assert_eq!(beta_restarted.retrieval_mode, "hybrid");
    assert_ne!(beta_restarted.ambient.len(), 0);
    assert_eq!(
        embed_calls_2.load(Ordering::SeqCst),
        0,
        "Hub #2 must serve recalled queries from reloaded RAM cache with 0 embed calls"
    );

    // Cross-project isolation check: running query_a under proj-b MUST NOT hit proj-a's cache!
    let _ = engine_2
        .recall(&RecallRequest {
            project_slug: "proj-b".to_string(),
            query: query_a,
            ..RecallRequest::default()
        })
        .await?;
    assert_eq!(
        embed_calls_2.load(Ordering::SeqCst),
        1,
        "Project B must never see Project A's cached query embedding"
    );

    assert_cache_stats_http_rbac(store_dyn_2, engine_2, registry_2).await
}

#[tokio::test]
async fn registry_duplicate_rejection_fail_open_and_sweeper_lifecycle() -> Result<()> {
    let clock = Arc::new(FakeClock::new(1_700_000_000_000));
    let good_store = Arc::new(InMemoryCachePersistenceStore::new());
    let bad_store: Arc<dyn CachePersistenceStore> = Arc::new(FailingPersistenceStore);

    let healthy = Arc::new(PersistentTtlCache::<String>::new(
        make_test_config("cache.healthy", 16, 64),
        Arc::clone(&clock) as Arc<dyn Clock>,
        Arc::clone(&good_store) as Arc<dyn CachePersistenceStore>,
    ));
    let duplicate = Arc::new(PersistentTtlCache::<String>::new(
        make_test_config("cache.healthy", 16, 64),
        Arc::clone(&clock) as Arc<dyn Clock>,
        Arc::clone(&good_store) as Arc<dyn CachePersistenceStore>,
    ));
    let broken = Arc::new(PersistentTtlCache::<String>::new(
        make_test_config("cache.broken", 16, 64),
        Arc::clone(&clock) as Arc<dyn Clock>,
        bad_store,
    ));

    let registry = Arc::new(CacheLifecycleRegistry::new());
    assert!(registry.register(Arc::clone(&broken) as Arc<dyn ManagedTtlCache>));
    assert!(registry.register(Arc::clone(&healthy) as Arc<dyn ManagedTtlCache>));
    assert!(
        !registry.register(duplicate),
        "duplicate namespace registration must be rejected"
    );
    assert_eq!(registry.len(), 2);

    // Populate healthy cache and verify warm_all / flush_all fail-open around broken cache.
    assert!(healthy.insert(
        "proj-a",
        "k1".into(),
        "v1".into(),
        Some(Duration::from_secs(5)),
    ));
    let flushed = registry.flush_all().await;
    assert_eq!(flushed.len(), 1);
    assert_eq!(flushed[0].namespace, "cache.healthy");
    assert_eq!(flushed[0].saved, 1);

    // Fresh entry inserted after startup must not be clobbered by warm_from_store.
    assert!(healthy.insert(
        "proj-a",
        "k1".into(),
        "v2-fresher".into(),
        Some(Duration::from_secs(5)),
    ));
    let warmed = registry.warm_all().await;
    assert_eq!(warmed.len(), 1);
    assert_eq!(warmed[0].namespace, "cache.healthy");
    assert_eq!(
        healthy.get("proj-a", "k1").as_deref(),
        Some("v2-fresher"),
        "warm_from_store must never clobber fresher RAM entries"
    );

    // invalidate_project_persisted removes both RAM and backing store rows.
    let deleted = healthy.invalidate_project_persisted("proj-a").await?;
    assert_eq!(deleted, 1);
    assert_eq!(healthy.len(), 0);
    assert!(good_store.is_empty());

    // Background sweeper removes expired entries on tick and stops cleanly on shutdown.
    assert!(healthy.insert(
        "proj-a",
        "sweep-me".into(),
        "bye".into(),
        Some(Duration::from_secs(2)),
    ));
    clock.advance_secs(5);
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let sweeper = tokio::spawn(run_cache_sweeper(
        Arc::clone(&registry),
        shutdown_rx,
        Duration::from_millis(15),
    ));

    let deadline = Instant::now() + Duration::from_secs(2);
    while !healthy.is_empty() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(healthy.len(), 0, "sweeper must evict expired RAM entries");

    let _ = shutdown_tx.send(true);
    tokio::time::timeout(Duration::from_secs(2), sweeper).await??;
    Ok(())
}

#[tokio::test]
async fn lexical_only_provider_bypasses_query_embedding_cache() -> Result<()> {
    let dir = TempDirGuard::new("lexical-bypass")?;
    let store: Arc<dyn BridgeStore> = Arc::new(SqliteStore::open_in_memory()?);
    let clock = Arc::new(FakeClock::new(1_700_000_000_000));
    let persistence = Arc::new(InMemoryCachePersistenceStore::new());
    let engine = MemoryEngine::new(
        Arc::clone(&store),
        EmbeddingConfig::lexical_only(),
        dir.path().to_path_buf(),
    )
    .with_cache_persistence(clock, persistence);

    let _ = store
        .upsert_project(UpsertProject {
            slug: "lex".to_string(),
            name: "Lex".to_string(),
            repo: None,
            default_branch: Some("main".to_string()),
            goal: None,
            codepaths: None,
            conventions: None,
            discord_channel_id: None,
            discord_webhook_url: None,
        })
        .await?;
    let _ = store
        .create_memory(CreateProjectMemory {
            project_slug: "lex".to_string(),
            title: "Build Policy".to_string(),
            body: "Always run workspace fmt and clippy.".to_string(),
            recall: MemoryRecallMode::Ambient,
            author_id: "owner".to_string(),
            ..CreateProjectMemory::default()
        })
        .await?;

    let resp = engine
        .recall(&RecallRequest {
            project_slug: "lex".to_string(),
            query: "workspace clippy policy".to_string(),
            ..RecallRequest::default()
        })
        .await?;
    assert_eq!(resp.retrieval_mode, "lexical_fallback");
    let stats = engine.query_embedding_cache().stats();
    assert_eq!(stats.hits, 0);
    assert_eq!(stats.misses, 0);
    assert_eq!(stats.live_entries, 0);
    Ok(())
}

#[tokio::test]
async fn ttl_cache_10k_entry_lookup_and_sqlite_flush_reload_benchmark() -> Result<()> {
    let dir = TempDirGuard::new("bench-10k")?;
    let db_path = dir.path().join("bench.sqlite");
    let clock = Arc::new(FakeClock::new(1_700_000_000_000));

    let total_entries = 10_000_usize;
    let projects = 20_usize;
    let per_project = total_entries / projects;

    let mut cfg = default_query_embedding_cache_config();
    cfg.namespace = "bench.query_embeddings".to_string();
    cfg.max_entries_per_project = per_project;
    cfg.max_total_entries = total_entries;

    let sqlite_1 = Arc::new(SqliteStore::open(&db_path)?);
    let cache_1 = PersistentTtlCache::<Vec<f32>>::new(
        cfg.clone(),
        Arc::clone(&clock) as Arc<dyn Clock>,
        Arc::clone(&sqlite_1) as Arc<dyn CachePersistenceStore>,
    );

    // Populate 10,000 entries across 20 projects (500/project).
    let mut keys: Vec<(String, String)> = Vec::with_capacity(total_entries);
    for p in 0..projects {
        let slug = format!("proj-{p:02}");
        for k in 0..per_project {
            let key = format!("sha256-entry-{p:02}-{k:04}");
            #[allow(clippy::cast_precision_loss)]
            let v = vec![(p as f32 + 1.0) * 0.01, (k as f32 + 1.0) * 0.001, 0.5, 0.25];
            assert!(cache_1.insert(&slug, key.clone(), v, None));
            keys.push((slug.clone(), key));
        }
    }
    assert_eq!(cache_1.len(), total_entries);

    // Benchmark 10,000 warm RAM lookups -> assert average lookup < 50 µs.
    let lookup_start = Instant::now();
    let mut checksum = 0.0_f64;
    for (slug, key) in &keys {
        let got = cache_1
            .get(slug, key)
            .context("expected warm cache hit in 10k benchmark")?;
        checksum += f64::from(got[0]);
    }
    let lookup_elapsed = lookup_start.elapsed();
    assert!(checksum > 0.0);
    #[allow(clippy::cast_precision_loss)]
    let avg_lookup_us = lookup_elapsed.as_secs_f64() * 1_000_000.0 / (total_entries as f64);
    assert!(
        avg_lookup_us < 50.0,
        "average warm RAM lookup {avg_lookup_us:.2} µs exceeded 50 µs budget (total {lookup_elapsed:?})",
    );

    // Benchmark graceful shutdown flush of all 10,000 entries into SQLite.
    let flush_start = Instant::now();
    let flush_report = cache_1.flush_to_store().await?;
    let flush_elapsed = flush_start.elapsed();
    assert_eq!(flush_report.saved, total_entries);
    assert!(
        flush_elapsed < Duration::from_secs(10),
        "10k SQLite flush took too long: {flush_elapsed:?}"
    );
    drop(cache_1);
    drop(sqlite_1);

    // Reopen fresh SQLite connection and benchmark startup reload of all 10,000 entries.
    let sqlite_2 = Arc::new(SqliteStore::open(&db_path)?);
    let cache_2 = PersistentTtlCache::<Vec<f32>>::new(
        cfg,
        Arc::clone(&clock) as Arc<dyn Clock>,
        Arc::clone(&sqlite_2) as Arc<dyn CachePersistenceStore>,
    );
    let reload_start = Instant::now();
    let reload_report = cache_2.warm_from_store().await?;
    let reload_elapsed = reload_start.elapsed();
    assert_eq!(reload_report.reloaded, total_entries);
    assert_eq!(reload_report.discarded_corrupt, 0);
    assert_eq!(reload_report.discarded_schema_mismatch, 0);
    assert_eq!(cache_2.len(), total_entries);
    assert!(
        reload_elapsed < Duration::from_secs(10),
        "10k SQLite reload took too long: {reload_elapsed:?}"
    );

    // Spot-check reloaded entries across projects.
    assert!(cache_2.get("proj-00", "sha256-entry-00-0000").is_some());
    assert!(cache_2.get("proj-19", "sha256-entry-19-0499").is_some());
    assert!(cache_2.get("proj-00", "sha256-entry-19-0499").is_none());

    eprintln!(
        "[m1-bench-10k] entries={total_entries} warm_lookup_avg={avg_lookup_us:.2}us \
         warm_lookup_total_ms={} sqlite_flush_ms={} sqlite_reload_ms={}",
        lookup_elapsed.as_millis(),
        flush_elapsed.as_millis(),
        reload_elapsed.as_millis(),
    );
    Ok(())
}
