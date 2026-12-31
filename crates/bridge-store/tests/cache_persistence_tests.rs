//! Integration tests for `SQLite`-backed [`bridge_core::CachePersistenceStore`] on [`SqliteStore`].

#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use bridge_core::{
    BridgeError, CachePersistenceStore, Clock, FakeClock, InMemoryCachePersistenceStore,
    MAX_CACHE_ENTRY_BYTES, PersistedCacheEntry,
};
use bridge_store::SqliteStore;
use rusqlite::Connection;
use uuid::Uuid;

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("bridge-cache-store-{label}-{}", Uuid::new_v4()));
        fs::create_dir_all(&path).expect("create temp dir");
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn mk_entry(
    namespace: &str,
    project_slug: &str,
    cache_key: &str,
    schema_version: u32,
    payload: &[u8],
    times_ms: (i64, i64, i64),
) -> PersistedCacheEntry {
    let (created_at_ms, expires_at_ms, last_accessed_at_ms) = times_ms;
    PersistedCacheEntry {
        namespace: namespace.to_string(),
        project_slug: project_slug.to_string(),
        cache_key: cache_key.to_string(),
        schema_version,
        payload_bytes: payload.to_vec(),
        created_at_ms,
        expires_at_ms,
        last_accessed_at_ms,
    }
}

#[tokio::test]
async fn schema_creates_context_cache_table_and_indexes_idempotently() {
    let dir = TempDir::new("schema");
    let db_path = dir.0.join("bridge.db");

    {
        let _store1 = SqliteStore::open(&db_path).expect("open store first time");
    }
    {
        let _store2 = SqliteStore::open(&db_path).expect("reopen store idempotently");
    }

    let conn = Connection::open(&db_path).expect("open raw sqlite connection");
    let table_exists: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'context_cache_entries'",
            [],
            |row| row.get(0),
        )
        .expect("query table");
    assert_eq!(table_exists, 1);

    for idx in ["idx_context_cache_expiry", "idx_context_cache_ns_ver_exp"] {
        let idx_exists: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = ?1",
                [idx],
                |row| row.get(0),
            )
            .expect("query index");
        assert_eq!(idx_exists, 1, "missing expected index {idx}");
    }
}

#[tokio::test]
async fn persistence_survives_sqlite_reopen_with_fake_clock_expiry() {
    let dir = TempDir::new("reopen");
    let db_path = dir.0.join("bridge.db");
    let clock = FakeClock::new(1_700_000_000_000);
    let t0 = clock.now_epoch_ms();

    let short_ttl = mk_entry(
        "memory:recall_snapshot",
        "alpha",
        "q:short",
        1,
        br#"{"hits":["m1"]}"#,
        (t0, t0 + 5_000, t0 + 200),
    );
    let long_ttl = mk_entry(
        "memory:recall_snapshot",
        "alpha",
        "q:long",
        1,
        &[0x00, 0xFF, 0x10, 0x42],
        (t0, t0 + 60_000, t0 + 100),
    );

    // First Hub instance saves entries on graceful shutdown and closes DB.
    {
        let store = SqliteStore::open(&db_path).expect("open hub db #1");
        let saved = store
            .save_entries(
                "memory:recall_snapshot",
                &[short_ttl.clone(), long_ttl.clone()],
                true,
            )
            .await
            .expect("save entries");
        assert_eq!(saved, 2);
    }

    // Advance clock past short_ttl exact expiry boundary, then reopen DB simulating Hub restart.
    clock.advance(Duration::from_secs(5));
    let t1 = clock.now_epoch_ms();
    assert_eq!(t1, t0 + 5_000);

    {
        let reopened = SqliteStore::open(&db_path).expect("reopen hub db #2");

        // At exact expiry boundary (expires_at_ms == now), short_ttl is expired and not loaded.
        let valid = reopened
            .load_valid_entries("memory:recall_snapshot", 1, t1, 100)
            .await
            .expect("load valid entries");
        assert_eq!(valid, vec![long_ttl.clone()]);

        // Pruning expired removes short_ttl only.
        let pruned = reopened.prune_expired(t1).await.expect("prune expired");
        assert_eq!(pruned, 1);

        // Second prune at same timestamp is a no-op.
        assert_eq!(reopened.prune_expired(t1).await.expect("prune again"), 0);

        // Binary payload survived SQLite BLOB round-trip byte-for-byte.
        let after_prune = reopened
            .load_valid_entries("memory:recall_snapshot", 1, t1, 100)
            .await
            .expect("load after prune");
        assert_eq!(after_prune, vec![long_ttl]);
    }
}

#[tokio::test]
async fn replace_namespace_rejects_invalid_batches_atomically() {
    let store = SqliteStore::open_in_memory().expect("open store");
    let now = 50_000;

    let old_1 = mk_entry("ns:a", "alpha", "k1", 1, b"v1", (1_000, 100_000, 2_000));
    let old_2 = mk_entry("ns:a", "alpha", "k2", 1, b"v2", (1_000, 100_000, 3_000));
    store
        .save_entries("ns:a", &[old_1.clone(), old_2.clone()], false)
        .await
        .expect("seed ns:a");

    // Failed save with replace_namespace=true (wrong namespace on 2nd item) must NOT wipe ns:a.
    let bad_ns_batch = [
        mk_entry("ns:a", "alpha", "k3", 1, b"v3", (2_000, 100_000, 5_000)),
        mk_entry("ns:b", "alpha", "k_bad", 1, b"bad", (2_000, 100_000, 5_000)),
    ];
    assert!(matches!(
        store.save_entries("ns:a", &bad_ns_batch, true).await,
        Err(BridgeError::InvalidInput(_))
    ));

    // Failed save with oversized payload must also preserve existing ns:a rows atomically.
    let oversized_batch = [PersistedCacheEntry {
        payload_bytes: vec![0x7Au8; MAX_CACHE_ENTRY_BYTES + 1],
        ..old_1.clone()
    }];
    assert!(matches!(
        store.save_entries("ns:a", &oversized_batch, true).await,
        Err(BridgeError::InvalidInput(_))
    ));

    let still_intact = store
        .load_valid_entries("ns:a", 1, now, 10)
        .await
        .expect("ns:a intact after rejected saves");
    assert_eq!(still_intact, vec![old_2, old_1]);
}

#[tokio::test]
async fn replace_namespace_swaps_and_clears_without_key_resurrection() {
    let dir = TempDir::new("replace-atomic");
    let db_path = dir.0.join("bridge.db");
    let store = SqliteStore::open(&db_path).expect("open store");
    let now = 50_000;

    let old_1 = mk_entry("ns:a", "alpha", "k1", 1, b"v1", (1_000, 100_000, 2_000));
    let old_2 = mk_entry("ns:a", "alpha", "k2", 1, b"v2", (1_000, 100_000, 3_000));
    let sibling_ns = mk_entry("ns:b", "alpha", "k1", 1, b"b1", (1_000, 100_000, 4_000));

    store
        .save_entries("ns:a", &[old_1.clone(), old_2], false)
        .await
        .expect("seed ns:a");
    store
        .save_entries("ns:b", std::slice::from_ref(&sibling_ns), false)
        .await
        .expect("seed ns:b");

    // Non-replacing save upserts k2 and adds k3 while keeping k1.
    let updated_k2 = mk_entry("ns:a", "alpha", "k2", 1, b"v2-new", (2_000, 100_000, 6_000));
    let added_k3 = mk_entry("ns:a", "alpha", "k3", 1, b"v3", (2_000, 100_000, 5_000));
    store
        .save_entries("ns:a", &[updated_k2.clone(), added_k3.clone()], false)
        .await
        .expect("upsert without replace");
    let merged = store
        .load_valid_entries("ns:a", 1, now, 10)
        .await
        .expect("merged load");
    assert_eq!(merged, vec![updated_k2, added_k3.clone(), old_1]);

    // Replacing save keeps ONLY added_k3 in ns:a (k1 and k2 do not resurrect), leaving ns:b intact.
    assert_eq!(
        store
            .save_entries("ns:a", std::slice::from_ref(&added_k3), true)
            .await
            .expect("replace ns:a"),
        1
    );
    drop(store);

    let reopened = SqliteStore::open(&db_path).expect("reopen after replace");
    assert_eq!(
        reopened
            .load_valid_entries("ns:a", 1, now, 10)
            .await
            .expect("reload ns:a"),
        vec![added_k3]
    );
    assert_eq!(
        reopened
            .load_valid_entries("ns:b", 1, now, 10)
            .await
            .expect("reload ns:b"),
        vec![sibling_ns.clone()]
    );

    // Replacing with an empty slice clears ns:a completely while leaving ns:b untouched.
    assert_eq!(
        reopened
            .save_entries("ns:a", &[], true)
            .await
            .expect("clear ns:a via empty replace"),
        0
    );
    assert_eq!(
        reopened
            .load_valid_entries("ns:a", 1, now, 10)
            .await
            .expect("ns:a empty"),
        Vec::<PersistedCacheEntry>::new()
    );
    assert_eq!(
        reopened
            .load_valid_entries("ns:b", 1, now, 10)
            .await
            .expect("ns:b untouched"),
        vec![sibling_ns]
    );
}

#[tokio::test]
async fn schema_mismatch_counting_and_stale_version_pruning_are_namespace_scoped() {
    let store = SqliteStore::open_in_memory().expect("open in-memory store");
    let now = 10_000;

    let v1_live = mk_entry("ns:a", "alpha", "k_v1", 1, b"old", (1_000, 30_000, 2_000));
    let v1_expired = mk_entry("ns:a", "alpha", "k_v1_e", 1, b"exp", (1_000, 9_000, 2_000));
    let v2_live = mk_entry("ns:a", "alpha", "k_v2", 2, b"cur", (3_000, 30_000, 4_000));
    let v3_live = mk_entry("ns:a", "beta", "k_v3", 3, b"fut", (3_500, 30_000, 4_500));
    let other_ns = mk_entry("ns:b", "alpha", "k_v1", 1, b"oth", (1_000, 30_000, 5_000));

    store
        .save_entries(
            "ns:a",
            &[v1_live, v1_expired, v2_live.clone(), v3_live],
            false,
        )
        .await
        .expect("seed ns:a");
    store
        .save_entries("ns:b", std::slice::from_ref(&other_ns), false)
        .await
        .expect("seed ns:b");

    // Live mismatches for schema_version=2 in ns:a: k_v1 (live) + k_v3 (live) => 2 (k_v1_e expired).
    assert_eq!(
        store
            .count_schema_mismatches("ns:a", 2, now)
            .await
            .expect("count mismatches ns:a"),
        2
    );
    assert_eq!(
        store
            .count_schema_mismatches("ns:b", 1, now)
            .await
            .expect("count mismatches ns:b v1"),
        0
    );
    assert_eq!(
        store
            .count_schema_mismatches("ns:b", 2, now)
            .await
            .expect("count mismatches ns:b v2"),
        1
    );

    // Pruning stale versions for ns:a @ v2 removes 3 rows and leaves ns:b untouched.
    assert_eq!(
        store
            .prune_stale_versions("ns:a", 2)
            .await
            .expect("prune stale ns:a"),
        3
    );
    assert_eq!(
        store
            .count_schema_mismatches("ns:a", 2, now)
            .await
            .expect("mismatches zero after prune"),
        0
    );
    assert_eq!(
        store
            .load_valid_entries("ns:a", 2, now, 10)
            .await
            .expect("ns:a v2 intact"),
        vec![v2_live]
    );
    assert_eq!(
        store
            .load_valid_entries("ns:b", 1, now, 10)
            .await
            .expect("ns:b v1 untouched"),
        vec![other_ns]
    );
}

#[tokio::test]
async fn invalidate_project_and_namespace_enforce_strict_isolation() {
    let store = SqliteStore::open_in_memory().expect("open store");
    let now = 1_000;

    let a_alpha_1 = mk_entry("ns:a", "alpha", "k1", 1, b"1", (100, 9_000, 500));
    let a_alpha_2 = mk_entry("ns:a", "alpha", "k2", 1, b"2", (100, 9_000, 600));
    let a_beta_1 = mk_entry("ns:a", "beta", "k1", 1, b"3", (100, 9_000, 700));
    let b_alpha_1 = mk_entry("ns:b", "alpha", "k1", 1, b"4", (100, 9_000, 800));
    let b_beta_1 = mk_entry("ns:b", "beta", "k1", 1, b"5", (100, 9_000, 900));

    store
        .save_entries("ns:a", &[a_alpha_1, a_alpha_2, a_beta_1.clone()], false)
        .await
        .expect("seed ns:a");
    store
        .save_entries("ns:b", &[b_alpha_1.clone(), b_beta_1.clone()], false)
        .await
        .expect("seed ns:b");

    // Invalidate (ns:a, alpha) -> deletes 2 rows; (ns:a, beta) and all of ns:b stay intact.
    assert_eq!(
        store
            .invalidate_project("ns:a", "alpha")
            .await
            .expect("invalidate alpha in ns:a"),
        2
    );
    assert_eq!(
        store
            .load_valid_entries("ns:a", 1, now, 10)
            .await
            .expect("ns:a after project invalidate"),
        vec![a_beta_1]
    );
    assert_eq!(
        store
            .load_valid_entries("ns:b", 1, now, 10)
            .await
            .expect("ns:b after ns:a project invalidate"),
        vec![b_beta_1.clone(), b_alpha_1.clone()]
    );

    // Invalidate non-existent project is a no-op returning 0.
    assert_eq!(
        store
            .invalidate_project("ns:a", "gamma")
            .await
            .expect("invalidate missing project"),
        0
    );

    // Invalidate ns:a removes remaining beta entry in ns:a without touching ns:b.
    assert_eq!(
        store
            .invalidate_namespace("ns:a")
            .await
            .expect("invalidate ns:a"),
        1
    );
    assert_eq!(
        store
            .load_valid_entries("ns:a", 1, now, 10)
            .await
            .expect("ns:a empty"),
        Vec::<PersistedCacheEntry>::new()
    );
    assert_eq!(
        store
            .load_valid_entries("ns:b", 1, now, 10)
            .await
            .expect("ns:b still intact"),
        vec![b_beta_1, b_alpha_1]
    );
}

#[tokio::test]
async fn limit_and_lru_ordering_match_in_memory_store_exactly() {
    let sqlite = SqliteStore::open_in_memory().expect("open sqlite store");
    let memory = InMemoryCachePersistenceStore::new();
    let now = 10_000;

    // Deliberately exercise last_accessed_at_ms ties broken by created_at_ms DESC,
    // then (project_slug ASC, cache_key ASC).
    let entries = vec![
        mk_entry(
            "ns:lru",
            "alpha",
            "k_old_access",
            1,
            b"1",
            (5_000, 90_000, 1_000),
        ),
        mk_entry("ns:lru", "beta", "k_tie_b", 1, b"2", (4_000, 90_000, 8_000)),
        mk_entry(
            "ns:lru",
            "alpha",
            "k_tie_a",
            1,
            b"3",
            (4_000, 90_000, 8_000),
        ),
        mk_entry(
            "ns:lru",
            "gamma",
            "k_newer_created",
            1,
            b"4",
            (6_000, 90_000, 8_000),
        ),
        mk_entry(
            "ns:lru",
            "alpha",
            "k_hottest",
            1,
            b"5",
            (2_000, 90_000, 9_500),
        ),
        mk_entry(
            "ns:lru",
            "alpha",
            "k_expired",
            1,
            b"6",
            (9_000, 10_000, 9_999),
        ),
    ];

    sqlite
        .save_entries("ns:lru", &entries, true)
        .await
        .expect("sqlite save");
    memory
        .save_entries("ns:lru", &entries, true)
        .await
        .expect("memory save");

    let expected_keys = [
        "k_hottest",
        "k_newer_created",
        "k_tie_a",
        "k_tie_b",
        "k_old_access",
    ];

    for limit in [0usize, 1, 2, 3, 5, 100] {
        let sqlite_res = sqlite
            .load_valid_entries("ns:lru", 1, now, limit)
            .await
            .expect("sqlite load");
        let memory_res = memory
            .load_valid_entries("ns:lru", 1, now, limit)
            .await
            .expect("memory load");
        assert_eq!(sqlite_res, memory_res, "parity mismatch at limit={limit}");

        let got_keys: Vec<&str> = sqlite_res.iter().map(|e| e.cache_key.as_str()).collect();
        assert_eq!(got_keys, expected_keys[..limit.min(expected_keys.len())]);
    }
}

#[tokio::test]
async fn batch_save_and_load_2000_entries_performs_fast_and_preserves_order() {
    let dir = TempDir::new("perf-2k");
    let db_path = dir.0.join("bridge.db");
    let now = 1_700_000_000_000_i64;
    let count = 2_000usize;

    let mut batch = Vec::with_capacity(count);
    for i in 0..count {
        let idx = i64::try_from(i).expect("idx fits i64");
        let project = format!("project-{:02}", i % 10);
        let key = format!("embed:nomic:{i:05}");
        // 512-byte realistic serialized payload per entry (~1 MiB total batch).
        let mut payload = vec![u8::try_from(i % 251).expect("mod fits u8"); 512];
        payload[..8].copy_from_slice(&idx.to_le_bytes());

        batch.push(PersistedCacheEntry {
            namespace: "memory:query_embeddings".to_string(),
            project_slug: project,
            cache_key: key,
            schema_version: 1,
            payload_bytes: payload,
            created_at_ms: now - 10_000 + idx,
            expires_at_ms: now + 3_600_000,
            last_accessed_at_ms: now - 5_000 + idx,
        });
    }

    let save_elapsed = {
        let store = SqliteStore::open(&db_path).expect("open perf db");
        let start = Instant::now();
        let saved = store
            .save_entries("memory:query_embeddings", &batch, true)
            .await
            .expect("batch save 2000");
        let elapsed = start.elapsed();
        assert_eq!(saved, count);
        elapsed
    };

    let (loaded, load_elapsed) = {
        let reopened = SqliteStore::open(&db_path).expect("reopen perf db");
        let start = Instant::now();
        let loaded = reopened
            .load_valid_entries("memory:query_embeddings", 1, now, count)
            .await
            .expect("batch load 2000");
        let elapsed = start.elapsed();
        (loaded, elapsed)
    };

    assert_eq!(loaded.len(), count);
    // Most recently accessed (i = 1999) comes first, oldest (i = 0) comes last.
    assert_eq!(loaded[0].cache_key, "embed:nomic:01999");
    assert_eq!(loaded[count - 1].cache_key, "embed:nomic:00000");
    assert_eq!(loaded[0].payload_bytes.len(), 512);
    assert_eq!(
        i64::from_le_bytes(loaded[0].payload_bytes[..8].try_into().expect("8 bytes")),
        1_999
    );

    // Even in debug builds, transactional 2,000-row save and indexed reload should finish well under 5s.
    assert!(
        save_elapsed < Duration::from_secs(5),
        "2000-entry save took too long: {save_elapsed:?}"
    );
    assert!(
        load_elapsed < Duration::from_secs(5),
        "2000-entry load took too long: {load_elapsed:?}"
    );
}
