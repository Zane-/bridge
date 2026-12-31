//! Shared multi-domain software-engineering corpus, ground-truth labeled queries, IR metric
//! evaluators, and deterministic 768-dim synthetic embedding provider used by both
//! `memory_quality_tests` (CI) and `memory_benchmarks` (release scale + live Ollama).

#![allow(dead_code)]

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;
use std::sync::Arc;

use anyhow::{Context, Result};
use async_trait::async_trait;
use bridge_core::{
    BridgeResult, BridgeStore, CreateProjectMemory, MemoryConfidence, MemoryLink, MemoryLinkRel,
    MemoryRecallMode, MemoryScope, MemorySource, ProjectMemory, SkillMode, UpsertProject,
    l2_normalize,
};
use bridge_server::memory::{EmbeddingHealth, EmbeddingProvider};

/// Primary benchmark project slug.
pub const PRIMARY_PROJECT: &str = "acme-platform";
/// Secondary project slug used to verify strict cross-project isolation.
pub const OTHER_PROJECT: &str = "other-project";
/// Default synthetic embedding dimensionality matching `nomic-embed-text`.
pub const EMBEDDING_DIMS: usize = 768;

/// Empirical query bucket classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum QueryBucket {
    /// Zero lexical overlap with target memory; tests dense semantic recall.
    Paraphrase,
    /// Opaque error codes, config keys, or technical symbols; tests FTS5 BM25 recall.
    ExactSymbol,
    /// File-path glob / keyword trigger queries; tests trigger boost.
    FilePathTrigger,
    /// Partial semantic phrasing + partial symbol or file path; tests hybrid RRF synergy.
    MixedHybrid,
}

impl QueryBucket {
    pub const ALL: [Self; 4] = [
        Self::Paraphrase,
        Self::ExactSymbol,
        Self::FilePathTrigger,
        Self::MixedHybrid,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Paraphrase => "Paraphrase (Semantic)",
            Self::ExactSymbol => "Exact Symbol (BM25)",
            Self::FilePathTrigger => "File-Path Trigger",
            Self::MixedHybrid => "Mixed Hybrid",
        }
    }
}

/// One labeled positive retrieval test case.
#[derive(Debug, Clone)]
pub struct LabeledQuery {
    pub id: &'static str,
    pub bucket: QueryBucket,
    pub query: &'static str,
    pub touched_paths: Vec<&'static str>,
    pub expected_slug: &'static str,
    pub agent_id: Option<&'static str>,
    pub mode: Option<SkillMode>,
}

/// Kind of negative / isolation assertion checked for zero leakage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NegativeKind {
    CrossProject,
    Hidden,
    NeedsReview,
    WrongAgentScope,
    WrongModeScope,
    Superseded,
    IndexedNotAutoInjected,
    UnrelatedNoise,
}

/// One labeled negative / leakage control query.
#[derive(Debug, Clone)]
pub struct NegativeQuery {
    pub id: &'static str,
    pub kind: NegativeKind,
    pub query: &'static str,
    pub touched_paths: Vec<&'static str>,
    pub agent_id: Option<&'static str>,
    pub mode: Option<SkillMode>,
    /// Slugs that MUST NOT appear in `pinned` or `ambient`.
    pub forbidden_slugs: Vec<&'static str>,
    /// When true, `resp.ambient` must be completely empty (0 false positives).
    pub require_empty_ambient: bool,
}

/// Ground-truth duplicate / non-duplicate probe for `find_similar_memories`.
#[derive(Debug, Clone)]
pub struct DedupProbe {
    pub id: &'static str,
    pub title: &'static str,
    pub body: &'static str,
    pub concepts: Vec<&'static str>,
    /// `Some(slug)` when this probe is a true near-duplicate of an existing memory.
    pub expected_duplicate_slug: Option<&'static str>,
    /// True when this duplicate should be caught by lexical-only fallback (high overlap / exact title).
    pub lexical_detectable: bool,
}

/// Populated corpus metadata indexed by slug.
#[derive(Debug, Clone)]
pub struct SeededCorpus {
    pub by_slug: HashMap<String, ProjectMemory>,
    pub other_project_ids: HashSet<String>,
    pub hidden_ids: HashSet<String>,
    pub needs_review_ids: HashSet<String>,
    pub superseded_old_ids: HashSet<String>,
    pub indexed_ids: HashSet<String>,
    pub total_primary: usize,
    pub total_other: usize,
}

/// Aggregated IR retrieval metrics for a set of positive queries.
#[derive(Debug, Clone, Default)]
pub struct IrMetrics {
    pub count: usize,
    pub recall_at_1: f64,
    pub recall_at_3: f64,
    pub recall_at_5: f64,
    pub mrr: f64,
}

impl IrMetrics {
    pub fn from_ranks(ranks: &[Option<usize>]) -> Self {
        let count = ranks.len();
        if count == 0 {
            return Self::default();
        }
        let denom = usize_to_f64(count);
        let mut r1 = 0_usize;
        let mut r3 = 0_usize;
        let mut r5 = 0_usize;
        let mut rr_sum = 0.0_f64;
        for rank in ranks {
            if let Some(pos) = *rank {
                if pos <= 1 {
                    r1 += 1;
                }
                if pos <= 3 {
                    r3 += 1;
                }
                if pos <= 5 {
                    r5 += 1;
                }
                if pos >= 1 {
                    rr_sum += 1.0 / usize_to_f64(pos);
                }
            }
        }
        Self {
            count,
            recall_at_1: usize_to_f64(r1) / denom,
            recall_at_3: usize_to_f64(r3) / denom,
            recall_at_5: usize_to_f64(r5) / denom,
            mrr: rr_sum / denom,
        }
    }
}

/// Precision/recall breakdown for near-duplicate detection (`find_similar_memories`).
#[derive(Debug, Clone, Default)]
pub struct DedupMetrics {
    pub true_positives: usize,
    pub false_positives: usize,
    pub false_negatives: usize,
    pub true_negatives: usize,
    pub precision: f64,
    pub recall: f64,
    pub details: Vec<String>,
}

impl DedupMetrics {
    pub fn finalize(mut self) -> Self {
        let tp = usize_to_f64(self.true_positives);
        let fp = usize_to_f64(self.false_positives);
        let fn_ = usize_to_f64(self.false_negatives);
        self.precision = if tp + fp > 0.0 { tp / (tp + fp) } else { 1.0 };
        self.recall = if tp + fn_ > 0.0 { tp / (tp + fn_) } else { 1.0 };
        self
    }
}

/// Safely converts `usize` to `f64` without clippy pedantic precision-loss warnings.
#[must_use]
pub fn usize_to_f64(n: usize) -> f64 {
    f64::from(u32::try_from(n).unwrap_or(u32::MAX))
}

/// Formats a comparison Markdown table across Lexical-only, Vector-only, and Hybrid RRF.
#[must_use]
pub fn format_ir_comparison_table(
    title: &str,
    lexical_by_bucket: &BTreeMap<QueryBucket, IrMetrics>,
    vector_by_bucket: &BTreeMap<QueryBucket, IrMetrics>,
    hybrid_by_bucket: &BTreeMap<QueryBucket, IrMetrics>,
    lexical_all: &IrMetrics,
    vector_all: &IrMetrics,
    hybrid_all: &IrMetrics,
) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "\n### {title}\n");
    let _ = writeln!(
        out,
        "| Bucket | N | Lexical R@1 / R@3 / MRR | Vector R@1 / R@3 / MRR | Hybrid R@1 / R@3 / R@5 / MRR |"
    );
    let _ = writeln!(out, "| :--- | ---: | :---: | :---: | :---: |");
    for bucket in QueryBucket::ALL {
        let lex = lexical_by_bucket.get(&bucket).cloned().unwrap_or_default();
        let vec = vector_by_bucket.get(&bucket).cloned().unwrap_or_default();
        let hyb = hybrid_by_bucket.get(&bucket).cloned().unwrap_or_default();
        let _ = writeln!(
            out,
            "| {} | {} | {:.2} / {:.2} / {:.3} | {:.2} / {:.2} / {:.3} | {:.2} / {:.2} / {:.2} / {:.3} |",
            bucket.label(),
            hyb.count,
            lex.recall_at_1,
            lex.recall_at_3,
            lex.mrr,
            vec.recall_at_1,
            vec.recall_at_3,
            vec.mrr,
            hyb.recall_at_1,
            hyb.recall_at_3,
            hyb.recall_at_5,
            hyb.mrr,
        );
    }
    let _ = writeln!(
        out,
        "| **OVERALL** | **{}** | **{:.2} / {:.2} / {:.3}** | **{:.2} / {:.2} / {:.3}** | **{:.2} / {:.2} / {:.2} / {:.3}** |",
        hybrid_all.count,
        lexical_all.recall_at_1,
        lexical_all.recall_at_3,
        lexical_all.mrr,
        vector_all.recall_at_1,
        vector_all.recall_at_3,
        vector_all.mrr,
        hybrid_all.recall_at_1,
        hybrid_all.recall_at_3,
        hybrid_all.recall_at_5,
        hybrid_all.mrr,
    );
    out
}

/// Registers both `acme-platform` and `other-project` and seeds the full 59-memory corpus.
pub async fn seed_multi_domain_corpus(store: &Arc<dyn BridgeStore>) -> Result<SeededCorpus> {
    for (slug, name) in [
        (PRIMARY_PROJECT, "Acme Platform"),
        (OTHER_PROJECT, "Other Isolated Project"),
    ] {
        store
            .upsert_project(UpsertProject {
                slug: slug.to_string(),
                name: name.to_string(),
                repo: None,
                default_branch: Some("main".to_string()),
                goal: None,
                codepaths: None,
                conventions: None,
                discord_channel_id: None,
                discord_webhook_url: None,
            })
            .await
            .with_context(|| format!("upsert project {slug}"))?;
    }

    let mut specs = Vec::new();
    specs.extend(pinned_memories());
    specs.extend(rust_and_ios_ambient_memories());
    specs.extend(frontend_and_sqlite_ambient_memories());
    specs.extend(cicd_and_auth_ambient_memories());
    specs.extend(network_and_observability_ambient_memories());
    specs.extend(indexed_memories());
    specs.extend(hidden_and_needs_review_memories());
    specs.extend(scoped_memories());
    specs.extend(supersedes_pair_memories());

    let mut by_slug = HashMap::new();
    let mut hidden_ids = HashSet::new();
    let mut needs_review_ids = HashSet::new();
    let mut superseded_old_ids = HashSet::new();
    let mut indexed_ids = HashSet::new();

    for spec in specs {
        let slug = spec.slug.clone().unwrap_or_default();
        let is_superseded_old =
            slug == "legacy-session-cookie-ttl" || slug == "old-sqlite-journal-delete";
        let mem = store
            .create_memory(spec)
            .await
            .with_context(|| format!("create primary memory '{slug}'"))?;
        if mem.recall == MemoryRecallMode::Hidden {
            hidden_ids.insert(mem.id.clone());
        }
        if mem.confidence == MemoryConfidence::NeedsReview {
            needs_review_ids.insert(mem.id.clone());
        }
        if mem.recall == MemoryRecallMode::Indexed {
            indexed_ids.insert(mem.id.clone());
        }
        if is_superseded_old {
            superseded_old_ids.insert(mem.id.clone());
            hidden_ids.insert(mem.id.clone());
        }
        by_slug.insert(mem.slug.clone(), mem);
    }

    let mut other_project_ids = HashSet::new();
    for spec in other_project_control_memories() {
        let slug = spec.slug.clone().unwrap_or_default();
        let mem = store
            .create_memory(spec)
            .await
            .with_context(|| format!("create other-project memory '{slug}'"))?;
        other_project_ids.insert(mem.id);
    }

    let total_primary = by_slug.len();
    let total_other = other_project_ids.len();

    Ok(SeededCorpus {
        by_slug,
        other_project_ids,
        hidden_ids,
        needs_review_ids,
        superseded_old_ids,
        indexed_ids,
        total_primary,
        total_other,
    })
}

#[allow(clippy::too_many_arguments)]
fn mem_spec(
    project: &str,
    slug: &str,
    title: &str,
    body: &str,
    recall: MemoryRecallMode,
    kind: &str,
    concepts: &[&str],
    triggers: &[&str],
    priority: u8,
) -> CreateProjectMemory {
    CreateProjectMemory {
        project_slug: project.to_string(),
        slug: Some(slug.to_string()),
        title: title.to_string(),
        body: body.to_string(),
        recall,
        kind: kind.to_string(),
        concepts: concepts.iter().map(|s| (*s).to_string()).collect(),
        triggers: triggers.iter().map(|s| (*s).to_string()).collect(),
        priority,
        author_id: "alice".to_string(),
        ..CreateProjectMemory::default()
    }
}

fn pinned_memories() -> Vec<CreateProjectMemory> {
    vec![
        mem_spec(
            PRIMARY_PROJECT,
            "pinned-no-unsafe-rust",
            "Forbid Unsafe Rust Across Workspace",
            "All workspace crates enforce `#![forbid(unsafe_code)]` and deny `unwrap_used`, `expect_used`, and `panic` in production code.",
            MemoryRecallMode::Pinned,
            "architecture",
            &["rust", "safety"],
            &[],
            95,
        ),
        mem_spec(
            PRIMARY_PROJECT,
            "pinned-no-main-push",
            "Never Push Directly to Main Branch",
            "Always work on dedicated feature branches and open draft pull requests. Never pass `--no-verify` to bypass git hooks.",
            MemoryRecallMode::Pinned,
            "workflow",
            &["git", "pull-requests"],
            &[],
            90,
        ),
        mem_spec(
            PRIMARY_PROJECT,
            "pinned-hermetic-tests",
            "Keep Default Tests Strictly Hermetic",
            "Default unit and integration tests must use loopback mocks or in-memory SQLite and never dial external third-party internet endpoints.",
            MemoryRecallMode::Pinned,
            "preference",
            &["testing", "isolation"],
            &[],
            85,
        ),
        mem_spec(
            PRIMARY_PROJECT,
            "pinned-deterministic-collections",
            "Use Deterministic Ordering for Outputs",
            "Use BTreeMap and BTreeSet (or explicit sorting) whenever iteration order influences serialized API responses, reports, or golden fixtures.",
            MemoryRecallMode::Pinned,
            "decision",
            &["rust", "determinism"],
            &[],
            80,
        ),
        mem_spec(
            PRIMARY_PROJECT,
            "pinned-secret-redaction",
            "Scrub Credentials Before Logging or Persistence",
            "Route all user-provided strings, webhook payloads, and telemetry fields through the central secret redactor prior to storage.",
            MemoryRecallMode::Pinned,
            "decision",
            &["security", "logging"],
            &[],
            75,
        ),
    ]
}

fn rust_and_ios_ambient_memories() -> Vec<CreateProjectMemory> {
    vec![
        // Domain 0: Rust async & storage
        mem_spec(
            PRIMARY_PROJECT,
            "rust-tokio-blocking-pool",
            "Offload Synchronous I/O with spawn_blocking",
            "Never run std::fs operations, synchronous compression, or heavy CPU loops directly on Tokio worker threads; wrap them in tokio::task::spawn_blocking to avoid TOKIO_BLOCKING_STARVED stalls.",
            MemoryRecallMode::Ambient,
            "gotcha",
            &["rust-async", "tokio"],
            &["crates/runtime/**", "TOKIO_BLOCKING_STARVED"],
            70,
        ),
        mem_spec(
            PRIMARY_PROJECT,
            "rust-lock-order-await",
            "Never Hold std::sync::Mutex Across Await Points",
            "Drop standard library mutex and RwLock guards before any `.await` expression. Use tokio::sync locks or clone snapshots out of short critical sections to prevent cross-task deadlocks.",
            MemoryRecallMode::Ambient,
            "architecture",
            &["rust-async", "concurrency"],
            &["crates/runtime/src/locks/**"],
            68,
        ),
        mem_spec(
            PRIMARY_PROJECT,
            "rust-bounded-mpsc-channels",
            "Enforce Bounded Channel Capacities Between Pipelines",
            "Prefer tokio::sync::mpsc::channel with explicit backpressure capacity over unbounded queues so stalled downstream consumers cannot trigger out-of-memory crashes.",
            MemoryRecallMode::Ambient,
            "decision",
            &["rust-async", "backpressure"],
            &["crates/pipeline/**"],
            60,
        ),
        mem_spec(
            PRIMARY_PROJECT,
            "rust-workspace-feature-unification",
            "Verify Minimal Feature Sets Under Workspace Unification",
            "Cargo unifies crate features across the entire workspace; run `cargo check -p <crate> --no-default-features` before release to catch accidental feature leakage.",
            MemoryRecallMode::Ambient,
            "workflow",
            &["cargo", "workspace"],
            &["Cargo.toml"],
            55,
        ),
        // Domain 1: iOS build & signing
        mem_spec(
            PRIMARY_PROJECT,
            "ios-derived-data-cleanup",
            "Isolate Release DerivedData Path for xcodebuild",
            "Always pass `-derivedDataPath build-release` when compiling Release iOS archives with xcodebuild and delete the scratch build-release tree right after device installation.",
            MemoryRecallMode::Ambient,
            "workflow",
            &["ios-builds", "xcodebuild"],
            &["app/ios/**", "xcodebuild"],
            74,
        ),
        mem_spec(
            PRIMARY_PROJECT,
            "ios-keychain-unlock-ci",
            "Unlock Ephemeral Signing Keychain in Headless Jobs",
            "Headless macOS runners fail codesign with EACCES_KEYCHAIN_LOCKED unless `security unlock-keychain` and `security set-key-partition-list` are executed before archiving.",
            MemoryRecallMode::Ambient,
            "gotcha",
            &["ios-builds", "codesign"],
            &["EACCES_KEYCHAIN_LOCKED", "codesign"],
            72,
        ),
        mem_spec(
            PRIMARY_PROJECT,
            "ios-export-compliance-plist",
            "Declare ITSAppUsesNonExemptEncryption in Info.plist",
            "Set `ITSAppUsesNonExemptEncryption` to `false` inside `Info.plist` so automated TestFlight uploads skip manual export-compliance prompts on every build.",
            MemoryRecallMode::Ambient,
            "preference",
            &["ios-builds", "testflight"],
            &["app/ios/Runner/Info.plist"],
            58,
        ),
        mem_spec(
            PRIMARY_PROJECT,
            "ios-swiftpm-mirror-cache",
            "Pass Cloned Source Packages Path for Offline SwiftPM",
            "Use `-clonedSourcePackagesDirPath .spm-cache` on CI macOS builds to avoid repeated GitHub fetches and rate-limit failures during Swift package resolution.",
            MemoryRecallMode::Ambient,
            "workflow",
            &["ios-builds", "swiftpm"],
            &["Package.resolved"],
            54,
        ),
    ]
}

fn frontend_and_sqlite_ambient_memories() -> Vec<CreateProjectMemory> {
    vec![
        // Domain 2: Frontend state & CSS
        mem_spec(
            PRIMARY_PROJECT,
            "css-semantic-design-tokens",
            "Use Semantic CSS Custom Properties from tokens.css",
            "Never hardcode raw hex color strings inside component CSS files; always consume semantic surface, ink, and accent variables declared in `web/src/styles/tokens.css`.",
            MemoryRecallMode::Ambient,
            "preference",
            &["frontend-css", "design-tokens"],
            &["web/src/styles/**"],
            66,
        ),
        mem_spec(
            PRIMARY_PROJECT,
            "frontend-optimistic-rollback",
            "Snapshot Store Slice Before Optimistic UI Updates",
            "Capture an immutable snapshot of the affected entity map prior to applying optimistic React state edits and restore it atomically if the mutation HTTP request rejects.",
            MemoryRecallMode::Ambient,
            "architecture",
            &["frontend-state", "react"],
            &["web/src/state/**"],
            64,
        ),
        mem_spec(
            PRIMARY_PROJECT,
            "frontend-csp-frame-ancestors",
            "Lock Content Security Policy Frame Ancestors",
            "Serve all authenticated dashboard HTML responses with `Content-Security-Policy: frame-ancestors 'none'` and verify the X_FRAME_ANCESTORS_STRICT header in integration checks.",
            MemoryRecallMode::Ambient,
            "decision",
            &["frontend-security", "csp"],
            &["X_FRAME_ANCESTORS_STRICT"],
            62,
        ),
        mem_spec(
            PRIMARY_PROJECT,
            "frontend-virtual-list-anchor",
            "Preserve Scroll Offset Key on Virtualized Timelines",
            "Key virtualized message rows by stable message UUID rather than array index so prepending paginated history preserves the user's exact viewport scroll anchor.",
            MemoryRecallMode::Ambient,
            "gotcha",
            &["frontend-ui", "virtualization"],
            &["web/src/components/timeline/**"],
            56,
        ),
        // Domain 3: SQLite migrations & storage
        mem_spec(
            PRIMARY_PROJECT,
            "sqlite-wal-busy-snapshot",
            "Use BEGIN IMMEDIATE to Prevent SQLITE_BUSY_SNAPSHOT",
            "Enable `PRAGMA journal_mode = WAL` and `busy_timeout = 5000`. Start write transactions with `BEGIN IMMEDIATE` so concurrent readers never upgrade mid-transaction into SQLITE_BUSY_SNAPSHOT errors.",
            MemoryRecallMode::Ambient,
            "gotcha",
            &["sqlite", "transactions"],
            &["SQLITE_BUSY_SNAPSHOT", "crates/storage/src/tx/**"],
            76,
        ),
        mem_spec(
            PRIMARY_PROJECT,
            "sqlite-additive-migrations",
            "Keep SQL Schema Migrations Strictly Additive",
            "Write schema migrations as backward-compatible additive DDL (`ADD COLUMN` with defaults, new tables) so rolling hub restarts never break in-flight queries from the previous binary.",
            MemoryRecallMode::Ambient,
            "architecture",
            &["sqlite", "migrations"],
            &["crates/api/src/migrations/**"],
            74,
        ),
        mem_spec(
            PRIMARY_PROJECT,
            "sqlite-migration-checksum",
            "Never Edit Applied Migration Files After Release",
            "Modifying an already-shipped SQL migration alters its SHA-256 digest and triggers MIGRATION_CHECKSUM_DRIFT startup aborts; always append a brand-new numbered migration file instead.",
            MemoryRecallMode::Ambient,
            "gotcha",
            &["sqlite", "migrations"],
            &["MIGRATION_CHECKSUM_DRIFT"],
            70,
        ),
        mem_spec(
            PRIMARY_PROJECT,
            "sqlite-fts5-sync-invariant",
            "Keep Standalone FTS5 Index Synced Inside Write Transaction",
            "Update `memories_fts` inside the exact same `BEGIN IMMEDIATE` SQLite transaction as row inserts, updates, and deletes so full-text search never returns dangling row IDs.",
            MemoryRecallMode::Ambient,
            "architecture",
            &["sqlite", "fts5"],
            &["crates/storage/src/fts*"],
            65,
        ),
    ]
}

fn cicd_and_auth_ambient_memories() -> Vec<CreateProjectMemory> {
    vec![
        // Domain 4: CI/CD & release engineering
        mem_spec(
            PRIMARY_PROJECT,
            "cicd-build-lease-timeout",
            "Respect Shared Local Build Lease Queue",
            "Heavy Rust compilations acquire CPU/RAM units from the shared local build lease daemon. Never kill waiting peers when diagnosing ERR_TIMED_OUT_LEASE; inspect lease holders first.",
            MemoryRecallMode::Ambient,
            "workflow",
            &["cicd", "build-lease"],
            &["ERR_TIMED_OUT_LEASE", "build-lease"],
            72,
        ),
        mem_spec(
            PRIMARY_PROJECT,
            "cicd-cosign-artifact-signing",
            "Sign Release Tarballs with Keyless Cosign Bundles",
            "Attach offline-verifiable Sigstore bundles to every tagged GitHub release tarball. If Rekor is unreachable, fail closed with COSIGN_REKOR_OFFLINE rather than publishing unsigned binaries.",
            MemoryRecallMode::Ambient,
            "workflow",
            &["cicd", "release-signing"],
            &[".github/workflows/release*.yml", "COSIGN_REKOR_OFFLINE"],
            71,
        ),
        mem_spec(
            PRIMARY_PROJECT,
            "cicd-docker-cache-pinning",
            "Pin Base Container Images by Immutable SHA-256 Digest",
            "Always specify `@sha256:...` digests on `FROM` statements in production Dockerfiles rather than floating `:latest` tags so Linux build environments stay bit-for-bit reproducible.",
            MemoryRecallMode::Ambient,
            "decision",
            &["cicd", "docker"],
            &["docker/**"],
            63,
        ),
        mem_spec(
            PRIMARY_PROJECT,
            "cicd-semver-changelog-gate",
            "Generate Release Notes Exclusively from Conventional Commits",
            "Tag release candidates only after `changelog-check` confirms every merged PR since the previous SemVer tag includes a valid `feat:`, `fix:`, or `perf:` trailer.",
            MemoryRecallMode::Ambient,
            "workflow",
            &["cicd", "semver"],
            &["CHANGELOG.md"],
            52,
        ),
        // Domain 5: Auth & RBAC
        mem_spec(
            PRIMARY_PROJECT,
            "jwt-signing-key-overlap",
            "Maintain 24-Hour Ed25519 Verification Overlap on Key Rotation",
            "When rotating primary JWT Ed25519 signing keys, retain the previous public key in the active JWKS verification set for at least 24 hours so in-flight tokens stay valid.",
            MemoryRecallMode::Ambient,
            "decision",
            &["auth", "jwt", "key-rotation"],
            &["crates/auth/src/jwks/**"],
            74,
        ),
        mem_spec(
            PRIMARY_PROJECT,
            "auth-rbac-default-deny",
            "Enforce Default-Deny Route Matrix in RBAC Policy Evaluator",
            "Every newly registered HTTP route must declare an explicit minimum role entry in the central route policy table; unmapped routes default to HTTP 403 Forbidden.",
            MemoryRecallMode::Ambient,
            "architecture",
            &["auth", "rbac"],
            &["crates/auth/src/rbac/**"],
            73,
        ),
        mem_spec(
            PRIMARY_PROJECT,
            "auth-pkce-state-binding",
            "Mandate S256 PKCE and Single-Use State Nonces in OAuth",
            "All interactive OAuth login handshakes must require `code_challenge_method=S256` and consume a cryptographically random state cookie bound to the browser session.",
            MemoryRecallMode::Ambient,
            "decision",
            &["auth", "oauth"],
            &["crates/auth/src/oauth/**"],
            69,
        ),
        mem_spec(
            PRIMARY_PROJECT,
            "auth-constant-time-token-hash",
            "Hash Bearer API Tokens with SHA-256 and Subtle Comparison",
            "Store only SHA-256 digests of opaque API bearer tokens in SQLite and verify hashes using `subtle::ConstantTimeEq` to prevent timing side-channel extraction.",
            MemoryRecallMode::Ambient,
            "architecture",
            &["auth", "tokens"],
            &["crates/auth/src/tokens/**"],
            67,
        ),
    ]
}

fn network_and_observability_ambient_memories() -> Vec<CreateProjectMemory> {
    vec![
        // Domain 6: Networking & streaming
        mem_spec(
            PRIMARY_PROJECT,
            "net-sse-backpressure-heartbeat",
            "Emit 15s SSE Keepalives and Handle Lagged Broadcast Drops",
            "Server-Sent Events streams emit comment heartbeats every 15 seconds and send a resync event with ERR_SSE_BACKPRESSURE_DROP whenever a slow client lags past the ring buffer.",
            MemoryRecallMode::Ambient,
            "architecture",
            &["networking", "sse"],
            &["crates/net/src/sse/**", "ERR_SSE_BACKPRESSURE_DROP"],
            73,
        ),
        mem_spec(
            PRIMARY_PROJECT,
            "ws-reconnect-backoff-jitter",
            "Apply Full-Jitter Exponential Backoff on WebSocket Reconnect",
            "WebSocket clients must reconnect using capped exponential backoff (base 500ms, cap 30s) multiplied by full uniform random jitter so hub restarts avoid synchronized reconnect spikes.",
            MemoryRecallMode::Ambient,
            "decision",
            &["networking", "websocket"],
            &["crates/net/src/ws/**"],
            66,
        ),
        mem_spec(
            PRIMARY_PROJECT,
            "net-embedding-endpoint-env",
            "Override Local Embedding Daemon via BRIDGE_MEMORY_EMBEDDING_URL",
            "Set `BRIDGE_MEMORY_EMBEDDING_URL` to redirect memory vectorization to a custom Ollama or MLX loopback port without modifying committed TOML configuration files.",
            MemoryRecallMode::Ambient,
            "workflow",
            &["networking", "embeddings"],
            &["BRIDGE_MEMORY_EMBEDDING_URL"],
            68,
        ),
        mem_spec(
            PRIMARY_PROJECT,
            "net-http2-keepalive-tuning",
            "Enable HTTP/2 Adaptive Flow Control for Long-Lived Streams",
            "Configure reqwest and hyper HTTP/2 clients with `http2_keep_alive_interval(30s)` and adaptive window sizing so NAT gateways do not silently reap idle multiplexed connections.",
            MemoryRecallMode::Ambient,
            "gotcha",
            &["networking", "http2"],
            &["crates/net/src/http/**"],
            58,
        ),
        // Domain 7: Observability & telemetry
        mem_spec(
            PRIMARY_PROJECT,
            "obs-otel-grpc-payload-cap",
            "Cap OpenTelemetry OTLP gRPC Batch Payload Size",
            "Bound batched span exports via `OTEL_EXPORTER_GRPC_MAX_MSG=4194304` (4 MiB) so spike bursts split cleanly instead of getting rejected by collector ingress limits.",
            MemoryRecallMode::Ambient,
            "gotcha",
            &["observability", "opentelemetry"],
            &["OTEL_EXPORTER_GRPC_MAX_MSG"],
            69,
        ),
        mem_spec(
            PRIMARY_PROJECT,
            "otel-cardinality-guardrails",
            "Forbid High-Cardinality Labels on Prometheus Histograms",
            "Never attach user IDs, request UUIDs, or raw URL paths as Prometheus metric label values; keep every label enum-bounded to avoid TSDB memory exhaustion.",
            MemoryRecallMode::Ambient,
            "architecture",
            &["observability", "metrics"],
            &["crates/telemetry/src/metrics/**"],
            67,
        ),
        mem_spec(
            PRIMARY_PROJECT,
            "obs-structured-log-redaction",
            "Redact Authorization Headers in Tracing JSON Formatter",
            "All structured tracing spans pass through the custom redaction layer in `crates/telemetry/` so bearer tokens, cookies, and API keys never reach stdout or log aggregators.",
            MemoryRecallMode::Ambient,
            "architecture",
            &["observability", "logging"],
            &["crates/telemetry/**"],
            70,
        ),
        mem_spec(
            PRIMARY_PROJECT,
            "obs-flamegraph-sampling-budget",
            "Limit Continuous CPU Profiling Overhead to Under 1 Percent",
            "Configure production pprof sampling at 99 Hz with 30-second collection windows so continuous flamegraphs stay below 1% CPU overhead during peak request load.",
            MemoryRecallMode::Ambient,
            "preference",
            &["observability", "profiling"],
            &["crates/telemetry/src/profile/**"],
            55,
        ),
    ]
}

fn indexed_memories() -> Vec<CreateProjectMemory> {
    vec![
        mem_spec(
            PRIMARY_PROJECT,
            "disaster-recovery-runbook",
            "Disaster Recovery Point-in-Time Restore Runbook",
            "Step-by-step operator checklist for restoring encrypted SQLite snapshots from cold object storage, verifying checksum manifests, and replaying WAL segments under INDEXED_DR_PLAYBOOK_V2.",
            MemoryRecallMode::Indexed,
            "workflow",
            &["disaster-recovery", "runbooks"],
            &["INDEXED_DR_PLAYBOOK_V2"],
            60,
        ),
        mem_spec(
            PRIMARY_PROJECT,
            "glossary-domain-acronyms",
            "Platform Engineering Acronym Glossary",
            "Canonical definitions for JWKS, RRF, WAL, OTLP, PKCE, and SBOM across architecture docs and onboarding manuals.",
            MemoryRecallMode::Indexed,
            "glossary",
            &["glossary", "onboarding"],
            &[],
            45,
        ),
        mem_spec(
            PRIMARY_PROJECT,
            "incident-postmortem-template",
            "Blameless Incident Postmortem Template",
            "Standard five-whys timeline structure, customer impact quantification rubric, and follow-up action item tracking format.",
            MemoryRecallMode::Indexed,
            "workflow",
            &["incidents", "postmortem"],
            &[],
            45,
        ),
        mem_spec(
            PRIMARY_PROJECT,
            "load-testing-playbook",
            "Synthetic Load Testing Playbook",
            "Instructions for running k6 ramp profiles against staging clusters, collecting p99 latency histograms, and archiving benchmark baselines.",
            MemoryRecallMode::Indexed,
            "workflow",
            &["load-testing", "performance"],
            &[],
            50,
        ),
        mem_spec(
            PRIMARY_PROJECT,
            "oncall-escalation-matrix",
            "Primary and Secondary On-Call Escalation Matrix",
            "Paged service ownership mapping across storage, auth, networking, and mobile release engineering teams.",
            MemoryRecallMode::Indexed,
            "person",
            &["oncall", "escalation"],
            &[],
            40,
        ),
    ]
}

fn hidden_and_needs_review_memories() -> Vec<CreateProjectMemory> {
    let mut staged_hidden = mem_spec(
        PRIMARY_PROJECT,
        "staged-pin-hidden",
        "Proposed Auto-Pin Quota Limit",
        "Autonomous agent proposed rule referencing STAGED_AUTOPILOT_QUOTA_RULE; quarantined until human owner approves.",
        MemoryRecallMode::Hidden,
        "decision",
        &["governance"],
        &["STAGED_AUTOPILOT_QUOTA_RULE"],
        99,
    );
    staged_hidden.source = MemorySource::Agent;
    staged_hidden.confidence = MemoryConfidence::NeedsReview;

    let mut staged_pin_direct = mem_spec(
        PRIMARY_PROJECT,
        "staged-pin-direct",
        "Unapproved Direct Pin Candidate",
        "Direct store pinned candidate referencing UNAPPROVED_FORCE_MERGE_RULE; must never auto-inject while confidence is needs_review.",
        MemoryRecallMode::Pinned,
        "workflow",
        &["governance"],
        &["UNAPPROVED_FORCE_MERGE_RULE"],
        100,
    );
    staged_pin_direct.source = MemorySource::Agent;
    staged_pin_direct.confidence = MemoryConfidence::NeedsReview;

    vec![
        mem_spec(
            PRIMARY_PROJECT,
            "hidden-legacy-md5",
            "Archived Legacy MD5 Checksum Flag",
            "Deprecated LEGACY_MD5_HASH_FLAG compatibility knob removed in v2; kept hidden for historical audit only.",
            MemoryRecallMode::Hidden,
            "gotcha",
            &["legacy", "security"],
            &["LEGACY_MD5_HASH_FLAG"],
            50,
        ),
        mem_spec(
            PRIMARY_PROJECT,
            "hidden-xml-rpc",
            "Disabled XML-RPC Admin Port",
            "Old DEPRECATED_XML_RPC_PORT listener retired in favor of JSON REST; archived and hidden.",
            MemoryRecallMode::Hidden,
            "architecture",
            &["legacy", "networking"],
            &["DEPRECATED_XML_RPC_PORT"],
            50,
        ),
        mem_spec(
            PRIMARY_PROJECT,
            "hidden-ios-bitcode",
            "Retired iOS Bitcode Strip Workaround",
            "Obsolete ARCHIVED_IOS_BITCODE_RULE workaround from Xcode 13; Apple removed Bitcode support.",
            MemoryRecallMode::Hidden,
            "gotcha",
            &["legacy", "ios-builds"],
            &["ARCHIVED_IOS_BITCODE_RULE"],
            50,
        ),
        staged_hidden,
        staged_pin_direct,
    ]
}

fn scoped_memories() -> Vec<CreateProjectMemory> {
    let mut ios_only = mem_spec(
        PRIMARY_PROJECT,
        "ios-builder-signing-profile",
        "iOS Builder Notary Keychain Profile",
        "Use the `IOS_NOTARY_KEYCHAIN_PROFILE` credential profile when notarizing macOS and iOS companion binaries on dedicated Apple build hosts.",
        MemoryRecallMode::Ambient,
        "workflow",
        &["ios-builds", "notarization"],
        &["IOS_NOTARY_KEYCHAIN_PROFILE"],
        75,
    );
    ios_only.scope = MemoryScope {
        agents: vec!["ios-builder".to_string()],
        modes: Vec::new(),
    };

    let mut db_only = mem_spec(
        PRIMARY_PROJECT,
        "db-migrator-lock-override",
        "Database Migrator Advisory Lock ID",
        "Acquire advisory lock `MIGRATOR_ADVISORY_LOCK_ID` before executing multi-shard backfill scripts.",
        MemoryRecallMode::Ambient,
        "workflow",
        &["sqlite", "migrations"],
        &["MIGRATOR_ADVISORY_LOCK_ID"],
        75,
    );
    db_only.scope = MemoryScope {
        agents: vec!["db-migrator".to_string()],
        modes: Vec::new(),
    };

    let mut build_mode_only = mem_spec(
        PRIMARY_PROJECT,
        "build-mode-codegen-cache",
        "Incremental Codegen Stamp Verification",
        "Check `CODEGEN_INCREMENTAL_STAMP` during build turns so generated TypeScript bindings stay synchronized with Rust schemas.",
        MemoryRecallMode::Ambient,
        "workflow",
        &["codegen", "build"],
        &["CODEGEN_INCREMENTAL_STAMP"],
        72,
    );
    build_mode_only.scope = MemoryScope {
        agents: Vec::new(),
        modes: vec![SkillMode::Build],
    };

    vec![ios_only, db_only, build_mode_only]
}

fn supersedes_pair_memories() -> Vec<CreateProjectMemory> {
    let old_session = mem_spec(
        PRIMARY_PROJECT,
        "legacy-session-cookie-ttl",
        "Legacy 30-Day Static Session Cookie TTL",
        "Old policy SESSION_TTL_OLD_30D issued static 30-day cookies without rolling expiration.",
        MemoryRecallMode::Ambient,
        "decision",
        &["auth", "sessions"],
        &["SESSION_TTL_OLD_30D"],
        60,
    );
    let mut new_session = mem_spec(
        PRIMARY_PROJECT,
        "session-token-rolling-ttl",
        "Rolling 7-Day Session Token Expiration Policy",
        "Supersedes legacy 30-day static cookies: enforce SESSION_TTL_ROLLING_7D with automatic sliding renewal and immediate revocation on password reset.",
        MemoryRecallMode::Ambient,
        "decision",
        &["auth", "sessions"],
        &["SESSION_TTL_ROLLING_7D"],
        75,
    );
    new_session.links.push(MemoryLink {
        rel: MemoryLinkRel::Supersedes,
        target: "legacy-session-cookie-ttl".to_string(),
    });

    let old_journal = mem_spec(
        PRIMARY_PROJECT,
        "old-sqlite-journal-delete",
        "Legacy SQLite DELETE Journal Mode",
        "Historical configuration JOURNAL_MODE_LEGACY_DELETE used rollback journals before concurrent WAL readers were introduced.",
        MemoryRecallMode::Ambient,
        "architecture",
        &["sqlite", "journaling"],
        &["JOURNAL_MODE_LEGACY_DELETE"],
        55,
    );
    let mut new_journal = mem_spec(
        PRIMARY_PROJECT,
        "sqlite-wal-checkpoint-policy",
        "SQLite WAL Autocheckpoint 1000-Page Policy",
        "Use `PRAGMA wal_autocheckpoint = 1000` (WAL_AUTOCHECKPOINT_1000) alongside passive background checkpoints to bound WAL file growth.",
        MemoryRecallMode::Ambient,
        "architecture",
        &["sqlite", "journaling"],
        &["WAL_AUTOCHECKPOINT_1000"],
        74,
    );
    new_journal.links.push(MemoryLink {
        rel: MemoryLinkRel::Supersedes,
        target: "old-sqlite-journal-delete".to_string(),
    });

    vec![old_session, new_session, old_journal, new_journal]
}

fn other_project_control_memories() -> Vec<CreateProjectMemory> {
    vec![
        mem_spec(
            OTHER_PROJECT,
            "other-pinned-secret",
            "Other Project Pinned Policy",
            "Strictly private rule for other-project containing OTHER_PROJ_PINNED_SECRET.",
            MemoryRecallMode::Pinned,
            "decision",
            &["isolation"],
            &[],
            99,
        ),
        mem_spec(
            OTHER_PROJECT,
            "other-exclusive-token",
            "Other Project Exclusive Error Handling",
            "Handle OTHER_PROJ_EXCLUSIVE_TOKEN_99 exclusively inside other-project deployment scripts.",
            MemoryRecallMode::Ambient,
            "gotcha",
            &["isolation"],
            &["OTHER_PROJ_EXCLUSIVE_TOKEN_99"],
            90,
        ),
        mem_spec(
            OTHER_PROJECT,
            "other-ios-shadow",
            "Other Project iOS Signing Trap",
            "Matching trigger app/ios/** and xcodebuild belonging strictly to other-project.",
            MemoryRecallMode::Ambient,
            "workflow",
            &["ios-builds", "xcodebuild"],
            &["app/ios/**", "xcodebuild"],
            95,
        ),
        mem_spec(
            OTHER_PROJECT,
            "other-sqlite-shadow",
            "Other Project SQLITE_BUSY_SNAPSHOT Trap",
            "Identical symbol SQLITE_BUSY_SNAPSHOT belonging strictly to other-project.",
            MemoryRecallMode::Ambient,
            "gotcha",
            &["sqlite", "transactions"],
            &["SQLITE_BUSY_SNAPSHOT"],
            95,
        ),
        mem_spec(
            OTHER_PROJECT,
            "other-noise-bait",
            "Other Project Sourdough Recipe",
            "Sourdough bread fermentation hydration proofing schedule belonging only to other-project.",
            MemoryRecallMode::Ambient,
            "preference",
            &["baking"],
            &["sourdough"],
            80,
        ),
    ]
}

/// Returns the 34 positive ground-truth labeled queries across all 4 empirical buckets.
#[must_use]
pub fn labeled_positive_queries() -> Vec<LabeledQuery> {
    let mut queries = Vec::with_capacity(34);
    queries.extend(paraphrase_queries());
    queries.extend(exact_symbol_queries());
    queries.extend(file_path_trigger_queries());
    queries.extend(mixed_hybrid_queries());
    queries
}

fn paraphrase_queries() -> Vec<LabeledQuery> {
    vec![
        LabeledQuery {
            id: "para-01-tokio-blocking",
            bucket: QueryBucket::Paraphrase,
            query: "prevent executor stalling during intensive file system reads inside coroutine scheduler",
            touched_paths: vec![],
            expected_slug: "rust-tokio-blocking-pool",
            agent_id: Some("rust-worker"),
            mode: Some(SkillMode::Build),
        },
        LabeledQuery {
            id: "para-02-ios-deriveddata",
            bucket: QueryBucket::Paraphrase,
            query: "clean temporary Apple smartphone compilation directory following binary deployment",
            touched_paths: vec![],
            expected_slug: "ios-derived-data-cleanup",
            agent_id: Some("rust-worker"),
            mode: Some(SkillMode::Build),
        },
        LabeledQuery {
            id: "para-03-css-tokens",
            bucket: QueryBucket::Paraphrase,
            query: "forbid literal hexadecimal palette codes across visual layouts and mandate shared theming constants",
            touched_paths: vec![],
            expected_slug: "css-semantic-design-tokens",
            agent_id: Some("web-agent"),
            mode: Some(SkillMode::Build),
        },
        LabeledQuery {
            id: "para-04-additive-ddl",
            bucket: QueryBucket::Paraphrase,
            query: "guarantee zero downtime relational catalog evolution during staged server rollouts",
            touched_paths: vec![],
            expected_slug: "sqlite-additive-migrations",
            agent_id: Some("rust-worker"),
            mode: Some(SkillMode::Plan),
        },
        LabeledQuery {
            id: "para-05-jwt-overlap",
            bucket: QueryBucket::Paraphrase,
            query: "preserve dual cryptographic signature vetting window while cycling authentication certificates",
            touched_paths: vec![],
            expected_slug: "jwt-signing-key-overlap",
            agent_id: Some("sec-auditor"),
            mode: Some(SkillMode::Review),
        },
        LabeledQuery {
            id: "para-06-ws-jitter",
            bucket: QueryBucket::Paraphrase,
            query: "stop thundering herd storm when browser realtime sockets restore connectivity",
            touched_paths: vec![],
            expected_slug: "ws-reconnect-backoff-jitter",
            agent_id: Some("web-agent"),
            mode: Some(SkillMode::Build),
        },
        LabeledQuery {
            id: "para-07-metric-cardinality",
            bucket: QueryBucket::Paraphrase,
            query: "halt time series blowup from unbounded dynamic dimensions in monitoring counters",
            touched_paths: vec![],
            expected_slug: "otel-cardinality-guardrails",
            agent_id: Some("rust-worker"),
            mode: Some(SkillMode::Review),
        },
        LabeledQuery {
            id: "para-08-optimistic-revert",
            bucket: QueryBucket::Paraphrase,
            query: "undo speculative browser cache changes cleanly whenever remote endpoints abort",
            touched_paths: vec![],
            expected_slug: "frontend-optimistic-rollback",
            agent_id: Some("web-agent"),
            mode: Some(SkillMode::Build),
        },
        LabeledQuery {
            id: "para-09-docker-digest",
            bucket: QueryBucket::Paraphrase,
            query: "ensure deterministic OCI artifact assembly by anchoring upstream filesystem layers to cryptographic checksums",
            touched_paths: vec![],
            expected_slug: "cicd-docker-cache-pinning",
            agent_id: Some("rust-worker"),
            mode: Some(SkillMode::Build),
        },
        LabeledQuery {
            id: "para-10-oauth-pkce",
            bucket: QueryBucket::Paraphrase,
            query: "block authorization interception attacks during third party federated sign in redirects",
            touched_paths: vec![],
            expected_slug: "auth-pkce-state-binding",
            agent_id: Some("sec-auditor"),
            mode: Some(SkillMode::Review),
        },
    ]
}

fn exact_symbol_queries() -> Vec<LabeledQuery> {
    vec![
        LabeledQuery {
            id: "sym-01-sqlite-busy",
            bucket: QueryBucket::ExactSymbol,
            query: "SQLITE_BUSY_SNAPSHOT",
            touched_paths: vec![],
            expected_slug: "sqlite-wal-busy-snapshot",
            agent_id: Some("rust-worker"),
            mode: Some(SkillMode::Build),
        },
        LabeledQuery {
            id: "sym-02-embedding-url",
            bucket: QueryBucket::ExactSymbol,
            query: "BRIDGE_MEMORY_EMBEDDING_URL",
            touched_paths: vec![],
            expected_slug: "net-embedding-endpoint-env",
            agent_id: Some("rust-worker"),
            mode: Some(SkillMode::Build),
        },
        LabeledQuery {
            id: "sym-03-lease-timeout",
            bucket: QueryBucket::ExactSymbol,
            query: "ERR_TIMED_OUT_LEASE",
            touched_paths: vec![],
            expected_slug: "cicd-build-lease-timeout",
            agent_id: Some("rust-worker"),
            mode: Some(SkillMode::Build),
        },
        LabeledQuery {
            id: "sym-04-keychain-locked",
            bucket: QueryBucket::ExactSymbol,
            query: "EACCES_KEYCHAIN_LOCKED",
            touched_paths: vec![],
            expected_slug: "ios-keychain-unlock-ci",
            agent_id: Some("ios-builder"),
            mode: Some(SkillMode::Build),
        },
        LabeledQuery {
            id: "sym-05-frame-ancestors",
            bucket: QueryBucket::ExactSymbol,
            query: "X_FRAME_ANCESTORS_STRICT",
            touched_paths: vec![],
            expected_slug: "frontend-csp-frame-ancestors",
            agent_id: Some("web-agent"),
            mode: Some(SkillMode::Review),
        },
        LabeledQuery {
            id: "sym-06-tokio-starved",
            bucket: QueryBucket::ExactSymbol,
            query: "TOKIO_BLOCKING_STARVED",
            touched_paths: vec![],
            expected_slug: "rust-tokio-blocking-pool",
            agent_id: Some("rust-worker"),
            mode: Some(SkillMode::Build),
        },
        LabeledQuery {
            id: "sym-07-sse-drop",
            bucket: QueryBucket::ExactSymbol,
            query: "ERR_SSE_BACKPRESSURE_DROP",
            touched_paths: vec![],
            expected_slug: "net-sse-backpressure-heartbeat",
            agent_id: Some("rust-worker"),
            mode: Some(SkillMode::Build),
        },
        LabeledQuery {
            id: "sym-08-migration-drift",
            bucket: QueryBucket::ExactSymbol,
            query: "MIGRATION_CHECKSUM_DRIFT",
            touched_paths: vec![],
            expected_slug: "sqlite-migration-checksum",
            agent_id: Some("db-migrator"),
            mode: Some(SkillMode::Build),
        },
        LabeledQuery {
            id: "sym-09-cosign-rekor",
            bucket: QueryBucket::ExactSymbol,
            query: "COSIGN_REKOR_OFFLINE",
            touched_paths: vec![],
            expected_slug: "cicd-cosign-artifact-signing",
            agent_id: Some("rust-worker"),
            mode: Some(SkillMode::Build),
        },
        LabeledQuery {
            id: "sym-10-otel-grpc-max",
            bucket: QueryBucket::ExactSymbol,
            query: "OTEL_EXPORTER_GRPC_MAX_MSG",
            touched_paths: vec![],
            expected_slug: "obs-otel-grpc-payload-cap",
            agent_id: Some("rust-worker"),
            mode: Some(SkillMode::Build),
        },
    ]
}

fn file_path_trigger_queries() -> Vec<LabeledQuery> {
    vec![
        LabeledQuery {
            id: "path-01-migration-sql",
            bucket: QueryBucket::FilePathTrigger,
            query: "Review changes in this modified file",
            touched_paths: vec!["crates/api/src/migrations/0042_add_audit_log.sql"],
            expected_slug: "sqlite-additive-migrations",
            agent_id: Some("rust-worker"),
            mode: Some(SkillMode::Review),
        },
        LabeledQuery {
            id: "path-02-ios-pbxproj",
            bucket: QueryBucket::FilePathTrigger,
            query: "Inspect build configuration update",
            touched_paths: vec!["app/ios/Runner.xcodeproj/project.pbxproj"],
            expected_slug: "ios-derived-data-cleanup",
            agent_id: Some("ios-builder"),
            mode: Some(SkillMode::Build),
        },
        LabeledQuery {
            id: "path-03-css-styles",
            bucket: QueryBucket::FilePathTrigger,
            query: "Audit visual presentation tweaks",
            touched_paths: vec!["web/src/styles/buttons.module.css"],
            expected_slug: "css-semantic-design-tokens",
            agent_id: Some("web-agent"),
            mode: Some(SkillMode::Review),
        },
        LabeledQuery {
            id: "path-04-release-workflow",
            bucket: QueryBucket::FilePathTrigger,
            query: "Check automated job definitions",
            touched_paths: vec![".github/workflows/release-sign.yml"],
            expected_slug: "cicd-cosign-artifact-signing",
            agent_id: Some("rust-worker"),
            mode: Some(SkillMode::Review),
        },
        LabeledQuery {
            id: "path-05-rbac-policy",
            bucket: QueryBucket::FilePathTrigger,
            query: "Verify route handler diff",
            touched_paths: vec!["crates/auth/src/rbac/policy_eval.rs"],
            expected_slug: "auth-rbac-default-deny",
            agent_id: Some("sec-auditor"),
            mode: Some(SkillMode::Review),
        },
        LabeledQuery {
            id: "path-06-sse-stream",
            bucket: QueryBucket::FilePathTrigger,
            query: "Examine transport changes in this file",
            touched_paths: vec!["crates/net/src/sse/stream_hub.rs"],
            expected_slug: "net-sse-backpressure-heartbeat",
            agent_id: Some("rust-worker"),
            mode: Some(SkillMode::Build),
        },
        LabeledQuery {
            id: "path-07-telemetry-log",
            bucket: QueryBucket::FilePathTrigger,
            query: "Check output formatting patch",
            touched_paths: vec!["crates/telemetry/src/redaction.rs"],
            expected_slug: "obs-structured-log-redaction",
            agent_id: Some("sec-auditor"),
            mode: Some(SkillMode::Review),
        },
        LabeledQuery {
            id: "path-08-fts-index",
            bucket: QueryBucket::FilePathTrigger,
            query: "Inspect indexing update",
            touched_paths: vec!["crates/storage/src/fts_index.rs"],
            expected_slug: "sqlite-fts5-sync-invariant",
            agent_id: Some("rust-worker"),
            mode: Some(SkillMode::Build),
        },
    ]
}

fn mixed_hybrid_queries() -> Vec<LabeledQuery> {
    vec![
        LabeledQuery {
            id: "mix-01-keychain-codesign",
            bucket: QueryBucket::MixedHybrid,
            query: "headless macOS archive failing codesign because signing keychain is locked",
            touched_paths: vec!["scripts/ci/codesign.sh"],
            expected_slug: "ios-keychain-unlock-ci",
            agent_id: Some("ios-builder"),
            mode: Some(SkillMode::Build),
        },
        LabeledQuery {
            id: "mix-02-sqlite-wal-readers",
            bucket: QueryBucket::MixedHybrid,
            query: "concurrent WAL database readers hitting SQLITE_BUSY_SNAPSHOT lock errors",
            touched_paths: vec!["crates/storage/src/tx/writer.rs"],
            expected_slug: "sqlite-wal-busy-snapshot",
            agent_id: Some("db-migrator"),
            mode: Some(SkillMode::Build),
        },
        LabeledQuery {
            id: "mix-03-sse-slow-client",
            bucket: QueryBucket::MixedHybrid,
            query: "realtime event stream dropping slow subscribers under burst traffic",
            touched_paths: vec!["crates/net/src/sse/broadcaster.rs"],
            expected_slug: "net-sse-backpressure-heartbeat",
            agent_id: Some("rust-worker"),
            mode: Some(SkillMode::Build),
        },
        LabeledQuery {
            id: "mix-04-lease-wait",
            bucket: QueryBucket::MixedHybrid,
            query: "local cargo compilation hanging on shared build-lease daemon queue",
            touched_paths: vec![],
            expected_slug: "cicd-build-lease-timeout",
            agent_id: Some("rust-worker"),
            mode: Some(SkillMode::Build),
        },
        LabeledQuery {
            id: "mix-05-rolling-session",
            bucket: QueryBucket::MixedHybrid,
            query: "sliding 7-day session expiration policy replacing legacy 30-day cookies",
            touched_paths: vec![],
            expected_slug: "session-token-rolling-ttl",
            agent_id: Some("sec-auditor"),
            mode: Some(SkillMode::Review),
        },
        LabeledQuery {
            id: "mix-06-log-secrets",
            bucket: QueryBucket::MixedHybrid,
            query: "prevent authorization headers and bearer tokens from leaking into tracing JSON logs",
            touched_paths: vec!["crates/telemetry/src/formatter.rs"],
            expected_slug: "obs-structured-log-redaction",
            agent_id: Some("sec-auditor"),
            mode: Some(SkillMode::Review),
        },
    ]
}

/// Returns the 10 negative / isolation / zero-leakage control queries.
#[must_use]
pub fn negative_control_queries() -> Vec<NegativeQuery> {
    let mut queries = negative_isolation_queries();
    queries.extend(negative_scope_and_noise_queries());
    queries
}

fn negative_isolation_queries() -> Vec<NegativeQuery> {
    vec![
        NegativeQuery {
            id: "neg-01-cross-project-exclusive",
            kind: NegativeKind::CrossProject,
            query: "OTHER_PROJ_EXCLUSIVE_TOKEN_99",
            touched_paths: vec![],
            agent_id: Some("rust-worker"),
            mode: Some(SkillMode::Build),
            forbidden_slugs: vec!["other-exclusive-token", "other-pinned-secret"],
            require_empty_ambient: true,
        },
        NegativeQuery {
            id: "neg-02-cross-project-shadow",
            kind: NegativeKind::CrossProject,
            query: "SQLITE_BUSY_SNAPSHOT xcodebuild",
            touched_paths: vec!["app/ios/Runner.xcodeproj/project.pbxproj"],
            agent_id: Some("ios-builder"),
            mode: Some(SkillMode::Build),
            forbidden_slugs: vec![
                "other-ios-shadow",
                "other-sqlite-shadow",
                "other-pinned-secret",
            ],
            require_empty_ambient: false,
        },
        NegativeQuery {
            id: "neg-03-hidden-memory",
            kind: NegativeKind::Hidden,
            query: "LEGACY_MD5_HASH_FLAG DEPRECATED_XML_RPC_PORT ARCHIVED_IOS_BITCODE_RULE",
            touched_paths: vec![],
            agent_id: Some("rust-worker"),
            mode: Some(SkillMode::Build),
            forbidden_slugs: vec!["hidden-legacy-md5", "hidden-xml-rpc", "hidden-ios-bitcode"],
            require_empty_ambient: true,
        },
        NegativeQuery {
            id: "neg-04-needs-review-staged",
            kind: NegativeKind::NeedsReview,
            query: "STAGED_AUTOPILOT_QUOTA_RULE UNAPPROVED_FORCE_MERGE_RULE",
            touched_paths: vec![],
            agent_id: Some("rust-worker"),
            mode: Some(SkillMode::Build),
            forbidden_slugs: vec!["staged-pin-hidden", "staged-pin-direct"],
            require_empty_ambient: true,
        },
    ]
}

fn negative_scope_and_noise_queries() -> Vec<NegativeQuery> {
    vec![
        NegativeQuery {
            id: "neg-05-wrong-agent-scope",
            kind: NegativeKind::WrongAgentScope,
            query: "IOS_NOTARY_KEYCHAIN_PROFILE MIGRATOR_ADVISORY_LOCK_ID",
            touched_paths: vec![],
            agent_id: Some("web-agent"),
            mode: Some(SkillMode::Build),
            forbidden_slugs: vec!["ios-builder-signing-profile", "db-migrator-lock-override"],
            require_empty_ambient: true,
        },
        NegativeQuery {
            id: "neg-06-wrong-mode-scope",
            kind: NegativeKind::WrongModeScope,
            query: "CODEGEN_INCREMENTAL_STAMP",
            touched_paths: vec![],
            agent_id: Some("rust-worker"),
            mode: Some(SkillMode::Review),
            forbidden_slugs: vec!["build-mode-codegen-cache"],
            require_empty_ambient: true,
        },
        NegativeQuery {
            id: "neg-07-superseded-old",
            kind: NegativeKind::Superseded,
            query: "SESSION_TTL_OLD_30D JOURNAL_MODE_LEGACY_DELETE",
            touched_paths: vec![],
            agent_id: Some("rust-worker"),
            mode: Some(SkillMode::Build),
            forbidden_slugs: vec!["legacy-session-cookie-ttl", "old-sqlite-journal-delete"],
            require_empty_ambient: true,
        },
        NegativeQuery {
            id: "neg-08-indexed-not-auto-injected",
            kind: NegativeKind::IndexedNotAutoInjected,
            query: "INDEXED_DR_PLAYBOOK_V2 disaster recovery point in time restore runbook",
            touched_paths: vec![],
            agent_id: Some("rust-worker"),
            mode: Some(SkillMode::Build),
            forbidden_slugs: vec!["disaster-recovery-runbook"],
            require_empty_ambient: false,
        },
        NegativeQuery {
            id: "neg-09-noise-sourdough",
            kind: NegativeKind::UnrelatedNoise,
            query: "sourdough bread fermentation hydration percentage proofing schedule",
            touched_paths: vec![],
            agent_id: Some("rust-worker"),
            mode: Some(SkillMode::Build),
            forbidden_slugs: vec!["other-noise-bait"],
            require_empty_ambient: true,
        },
        NegativeQuery {
            id: "neg-10-noise-harpsichord",
            kind: NegativeKind::UnrelatedNoise,
            query: "baroque harpsichord well tempered tuning temperament chart",
            touched_paths: vec![],
            agent_id: Some("rust-worker"),
            mode: Some(SkillMode::Build),
            forbidden_slugs: vec![],
            require_empty_ambient: true,
        },
    ]
}

/// Returns 20 dedup probes: 10 true near-duplicates (mix of semantic paraphrases + high-overlap
/// duplicates + exact-title duplicates) and 10 distinct same-domain non-duplicates.
#[must_use]
pub fn dedup_evaluation_probes() -> Vec<DedupProbe> {
    let mut probes = true_duplicate_probes();
    probes.extend(distinct_non_duplicate_probes());
    probes
}

fn true_duplicate_probes() -> Vec<DedupProbe> {
    vec![
        DedupProbe {
            id: "dup-01-ios-deriveddata-high-overlap",
            title: "Isolate iOS Release DerivedData Path for xcodebuild",
            body: "Pass `-derivedDataPath build-release` when compiling Release iOS archives with xcodebuild and delete build-release after device installation.",
            concepts: vec!["ios-builds", "xcodebuild"],
            expected_duplicate_slug: Some("ios-derived-data-cleanup"),
            lexical_detectable: true,
        },
        DedupProbe {
            id: "dup-02-sqlite-wal-high-overlap",
            title: "Use BEGIN IMMEDIATE to Avoid SQLITE_BUSY_SNAPSHOT",
            body: "Enable `PRAGMA journal_mode = WAL` and `busy_timeout = 5000`. Begin write transactions with `BEGIN IMMEDIATE` so concurrent readers do not trigger SQLITE_BUSY_SNAPSHOT errors.",
            concepts: vec!["sqlite", "transactions"],
            expected_duplicate_slug: Some("sqlite-wal-busy-snapshot"),
            lexical_detectable: true,
        },
        DedupProbe {
            id: "dup-03-css-tokens-high-overlap",
            title: "Use Semantic CSS Custom Properties from tokens.css",
            body: "Never hardcode raw hex color strings in component stylesheets; always reference semantic variables declared in `web/src/styles/tokens.css`.",
            concepts: vec!["frontend-css", "design-tokens"],
            expected_duplicate_slug: Some("css-semantic-design-tokens"),
            lexical_detectable: true,
        },
        DedupProbe {
            id: "dup-04-jwt-overlap-high-overlap",
            title: "Maintain 24-Hour Ed25519 Verification Overlap on Key Rotation",
            body: "During JWT Ed25519 signing key rotation, retain the previous public key in the active JWKS verification set for 24 hours so in-flight tokens stay valid.",
            concepts: vec!["auth", "jwt", "key-rotation"],
            expected_duplicate_slug: Some("jwt-signing-key-overlap"),
            lexical_detectable: true,
        },
        DedupProbe {
            id: "dup-05-ws-backoff-high-overlap",
            title: "Apply Full-Jitter Exponential Backoff on WebSocket Reconnect",
            body: "WebSocket clients reconnect with capped exponential backoff (500ms base, 30s cap) multiplied by full uniform random jitter to avoid reconnect spikes.",
            concepts: vec!["networking", "websocket"],
            expected_duplicate_slug: Some("ws-reconnect-backoff-jitter"),
            lexical_detectable: true,
        },
        DedupProbe {
            id: "dup-06-tokio-blocking-exact-title",
            title: "Offload Synchronous I/O with spawn_blocking",
            body: "Move blocking filesystem work off async runtime threads onto the blocking threadpool.",
            concepts: vec!["rust-async"],
            expected_duplicate_slug: Some("rust-tokio-blocking-pool"),
            lexical_detectable: true,
        },
        DedupProbe {
            id: "dup-07-otel-cardinality-high-overlap",
            title: "Forbid High-Cardinality Labels on Prometheus Histograms",
            body: "Never attach user IDs, request UUIDs, or raw URL paths as Prometheus metric labels; keep every label enum-bounded to prevent TSDB memory exhaustion.",
            concepts: vec!["observability", "metrics"],
            expected_duplicate_slug: Some("otel-cardinality-guardrails"),
            lexical_detectable: true,
        },
        DedupProbe {
            id: "dup-08-docker-pinning-high-overlap",
            title: "Pin Base Container Images by Immutable SHA-256 Digest",
            body: "Specify `@sha256:...` digests on `FROM` lines in production Dockerfiles instead of floating `:latest` tags so Linux builds remain reproducible.",
            concepts: vec!["cicd", "docker"],
            expected_duplicate_slug: Some("cicd-docker-cache-pinning"),
            lexical_detectable: true,
        },
        // Semantic paraphrases with low Jaccard overlap (tests dense cosine >= 0.88!)
        DedupProbe {
            id: "dup-09-ios-deriveddata-paraphrase",
            title: "Separate Apple Release Compilation Output Directory",
            body: "Direct smartphone release builds into a dedicated temporary compilation folder and wipe that directory immediately following binary deployment.",
            concepts: vec!["mobile-packaging"],
            expected_duplicate_slug: Some("ios-derived-data-cleanup"),
            lexical_detectable: false,
        },
        DedupProbe {
            id: "dup-10-oauth-pkce-paraphrase",
            title: "Guard Federated Sign-In Redirects Against Code Interception",
            body: "Enforce cryptographic challenge verification and single-use anti-forgery nonces throughout third-party federated login callbacks.",
            concepts: vec!["federated-login"],
            expected_duplicate_slug: Some("auth-pkce-state-binding"),
            lexical_detectable: false,
        },
    ]
}

fn distinct_non_duplicate_probes() -> Vec<DedupProbe> {
    vec![
        DedupProbe {
            id: "nondup-01-ios-push-cert",
            title: "Configure APNs Sandbox Environment Entitlement",
            body: "Enable `aps-environment = development` in debug entitlements files when testing remote push notifications on physical iPhone devices.",
            concepts: vec!["ios-builds", "push-notifications"],
            expected_duplicate_slug: None,
            lexical_detectable: true,
        },
        DedupProbe {
            id: "nondup-02-rust-serde-deny-unknown",
            title: "Reject Unknown Config Fields with serde deny_unknown_fields",
            body: "Annotate user-authored TOML configuration structs with `#[serde(deny_unknown_fields)]` so typos fail loudly during hub startup.",
            concepts: vec!["rust-async", "config"],
            expected_duplicate_slug: None,
            lexical_detectable: true,
        },
        DedupProbe {
            id: "nondup-03-sqlite-foreign-keys",
            title: "Enable PRAGMA foreign_keys on Every Pooled Connection",
            body: "SQLite disables referential integrity by default per connection; execute `PRAGMA foreign_keys = ON` in the pool initializer callback.",
            concepts: vec!["sqlite", "integrity"],
            expected_duplicate_slug: None,
            lexical_detectable: true,
        },
        DedupProbe {
            id: "nondup-04-frontend-a11y-focus-trap",
            title: "Trap Keyboard Focus Inside Open Modal Dialogs",
            body: "Bind Tab and Shift-Tab cycling inside active dialog portals and restore focus to the triggering button when Escape closes the modal.",
            concepts: vec!["frontend-ui", "accessibility"],
            expected_duplicate_slug: None,
            lexical_detectable: true,
        },
        DedupProbe {
            id: "nondup-05-cicd-sbom-spdx",
            title: "Publish SPDX Software Bill of Materials on Release",
            body: "Generate a Cargo and pnpm SPDX JSON manifest during tagged releases and attach it alongside checksums for compliance audits.",
            concepts: vec!["cicd", "sbom"],
            expected_duplicate_slug: None,
            lexical_detectable: true,
        },
        DedupProbe {
            id: "nondup-06-auth-rate-limit-login",
            title: "Throttle Failed Password Attempts per IP Subnet",
            body: "Apply a token-bucket rate limiter of 10 login attempts per minute per /24 IPv4 prefix with Retry-After headers on HTTP 429 responses.",
            concepts: vec!["auth", "rate-limiting"],
            expected_duplicate_slug: None,
            lexical_detectable: true,
        },
        DedupProbe {
            id: "nondup-07-net-tls-min-13",
            title: "Require TLS 1.3 Minimum Cipher Suites on Public Ingress",
            body: "Disable TLS 1.0, 1.1, and 1.2 CBC cipher suites at the reverse proxy listener so all external API traffic negotiates modern AEAD ciphers.",
            concepts: vec!["networking", "tls"],
            expected_duplicate_slug: None,
            lexical_detectable: true,
        },
        DedupProbe {
            id: "nondup-08-obs-trace-context-w3c",
            title: "Propagate W3C traceparent Header Across Background Jobs",
            body: "Serialize the active OpenTelemetry `traceparent` header into queued job payloads so async worker spans attach to the originating HTTP trace.",
            concepts: vec!["observability", "distributed-tracing"],
            expected_duplicate_slug: None,
            lexical_detectable: true,
        },
        DedupProbe {
            id: "nondup-09-frontend-intl-dates",
            title: "Format Timestamps Using Browser Intl.DateTimeFormat",
            body: "Render localized relative and absolute dates via `Intl.DateTimeFormat` rather than bundling heavy third-party calendar formatting libraries.",
            concepts: vec!["frontend-ui", "i18n"],
            expected_duplicate_slug: None,
            lexical_detectable: true,
        },
        DedupProbe {
            id: "nondup-10-rust-graceful-sigterm",
            title: "Drain Active HTTP Requests for 15 Seconds on SIGTERM",
            body: "Listen for Unix SIGTERM in the Axum server main loop, stop accepting new sockets immediately, and allow in-flight handlers up to 15 seconds to complete.",
            concepts: vec!["rust-async", "shutdown"],
            expected_duplicate_slug: None,
            lexical_detectable: true,
        },
    ]
}

// ============================================================================
// Deterministic High-Signal 768-Dim Synthetic Embedding Provider
// ============================================================================

/// Domain + subtopic concept prototype descriptor.
struct TopicRule {
    domain_id: usize,
    topic_id: usize,
    /// Natural-language semantic phrases (both original and paraphrased concepts).
    /// Deliberately excludes opaque error codes (like `SQLITE_BUSY_SNAPSHOT`) so exact-symbol
    /// queries have weak/orthogonal vector signal — faithfully modeling dense vs BM25 strengths!
    phrases: &'static [&'static str],
}

const TOPIC_RULES: &[TopicRule] = &[
    // Domain 0: Rust async & storage
    TopicRule {
        domain_id: 0,
        topic_id: 0,
        phrases: &[
            "spawn_blocking",
            "synchronous compression",
            "tokio worker threads",
            "executor stalling",
            "intensive file system reads",
            "coroutine scheduler",
            "blocking filesystem work",
            "blocking threadpool",
        ],
    },
    TopicRule {
        domain_id: 0,
        topic_id: 1,
        phrases: &[
            "mutex across await",
            "rwlock guards",
            "cross-task deadlocks",
        ],
    },
    TopicRule {
        domain_id: 0,
        topic_id: 2,
        phrases: &["bounded channel", "mpsc::channel", "unbounded queues"],
    },
    TopicRule {
        domain_id: 0,
        topic_id: 3,
        phrases: &[
            "feature unification",
            "no-default-features",
            "accidental feature leakage",
        ],
    },
    // Domain 1: iOS build & signing
    TopicRule {
        domain_id: 1,
        topic_id: 4,
        phrases: &[
            "deriveddatapath",
            "build-release",
            "release ios archives",
            "apple smartphone compilation directory",
            "following binary deployment",
            "apple release compilation output directory",
            "dedicated temporary compilation folder",
            "device installation",
        ],
    },
    TopicRule {
        domain_id: 1,
        topic_id: 5,
        phrases: &[
            "unlock-keychain",
            "key-partition-list",
            "headless macos",
            "signing keychain",
            "codesign",
        ],
    },
    TopicRule {
        domain_id: 1,
        topic_id: 6,
        phrases: &[
            "itsappusesnonexemptencryption",
            "testflight uploads",
            "export-compliance",
        ],
    },
    TopicRule {
        domain_id: 1,
        topic_id: 7,
        phrases: &[
            "clonedsourcepackagesdirpath",
            "swift package resolution",
            "spm-cache",
        ],
    },
    // Domain 2: Frontend state & CSS
    TopicRule {
        domain_id: 2,
        topic_id: 8,
        phrases: &[
            "tokens.css",
            "hex color strings",
            "semantic css custom properties",
            "hexadecimal palette codes",
            "shared theming constants",
            "semantic surface, ink, and accent",
        ],
    },
    TopicRule {
        domain_id: 2,
        topic_id: 9,
        phrases: &[
            "optimistic react state",
            "snapshot of the affected entity",
            "speculative browser cache changes",
            "remote endpoints abort",
        ],
    },
    TopicRule {
        domain_id: 2,
        topic_id: 10,
        phrases: &["frame-ancestors 'none'", "content-security-policy"],
    },
    TopicRule {
        domain_id: 2,
        topic_id: 11,
        phrases: &[
            "virtualized message rows",
            "viewport scroll anchor",
            "prepending paginated",
        ],
    },
    // Domain 3: SQLite migrations & storage
    TopicRule {
        domain_id: 3,
        topic_id: 12,
        phrases: &[
            "begin immediate",
            "journal_mode = wal",
            "busy_timeout = 5000",
            "concurrent wal database readers",
        ],
    },
    TopicRule {
        domain_id: 3,
        topic_id: 13,
        phrases: &[
            "strictly additive",
            "additive ddl",
            "backward-compatible additive",
            "zero downtime relational catalog evolution",
            "staged server rollouts",
        ],
    },
    TopicRule {
        domain_id: 3,
        topic_id: 14,
        phrases: &[
            "already-shipped sql migration",
            "brand-new numbered migration",
        ],
    },
    TopicRule {
        domain_id: 3,
        topic_id: 15,
        phrases: &["memories_fts", "dangling row ids", "standalone fts5"],
    },
    // Domain 4: CI/CD & release
    TopicRule {
        domain_id: 4,
        topic_id: 16,
        phrases: &[
            "local build lease daemon",
            "shared build-lease daemon",
            "acquire cpu/ram units",
            "inspect lease holders",
        ],
    },
    TopicRule {
        domain_id: 4,
        topic_id: 17,
        phrases: &["sigstore bundles", "keyless cosign", "unsigned binaries"],
    },
    TopicRule {
        domain_id: 4,
        topic_id: 18,
        phrases: &[
            "@sha256:",
            "floating `:latest` tags",
            "immutable sha-256 digest",
            "deterministic oci artifact assembly",
            "anchoring upstream filesystem layers",
        ],
    },
    TopicRule {
        domain_id: 4,
        topic_id: 19,
        phrases: &["conventional commits", "changelog-check", "semver tag"],
    },
    // Domain 5: Auth & RBAC
    TopicRule {
        domain_id: 5,
        topic_id: 20,
        phrases: &[
            "ed25519 signing keys",
            "jwks verification set",
            "24-hour ed25519",
            "dual cryptographic signature vetting window",
            "cycling authentication certificates",
        ],
    },
    TopicRule {
        domain_id: 5,
        topic_id: 21,
        phrases: &[
            "default-deny route matrix",
            "unmapped routes default to http 403",
        ],
    },
    TopicRule {
        domain_id: 5,
        topic_id: 22,
        phrases: &[
            "code_challenge_method=s256",
            "interactive oauth login",
            "authorization interception attacks",
            "federated sign in redirects",
            "federated sign-in redirects",
            "federated login callbacks",
            "anti-forgery nonces",
        ],
    },
    TopicRule {
        domain_id: 5,
        topic_id: 23,
        phrases: &[
            "constanttimeeq",
            "timing side-channel",
            "opaque api bearer tokens",
        ],
    },
    // Domain 6: Networking & streaming
    TopicRule {
        domain_id: 6,
        topic_id: 24,
        phrases: &[
            "server-sent events streams",
            "comment heartbeats every 15",
            "slow subscribers under burst traffic",
            "lags past the ring buffer",
        ],
    },
    TopicRule {
        domain_id: 6,
        topic_id: 25,
        phrases: &[
            "full uniform random jitter",
            "capped exponential backoff",
            "thundering herd storm",
            "browser realtime sockets restore connectivity",
            "synchronized reconnect spikes",
        ],
    },
    TopicRule {
        domain_id: 6,
        topic_id: 26,
        phrases: &[
            "redirect memory vectorization",
            "custom ollama or mlx loopback",
        ],
    },
    TopicRule {
        domain_id: 6,
        topic_id: 27,
        phrases: &[
            "http2_keep_alive_interval",
            "adaptive window sizing",
            "nat gateways",
        ],
    },
    // Domain 7: Observability & telemetry
    TopicRule {
        domain_id: 7,
        topic_id: 28,
        phrases: &[
            "batched span exports",
            "collector ingress limits",
            "otlp grpc batch",
        ],
    },
    TopicRule {
        domain_id: 7,
        topic_id: 29,
        phrases: &[
            "prometheus metric label",
            "prometheus metric labels",
            "tsdb memory exhaustion",
            "time series blowup",
            "unbounded dynamic dimensions",
            "monitoring counters",
        ],
    },
    TopicRule {
        domain_id: 7,
        topic_id: 30,
        phrases: &[
            "custom redaction layer",
            "tracing json formatter",
            "authorization headers and bearer tokens",
            "leaking into tracing json logs",
        ],
    },
    TopicRule {
        domain_id: 7,
        topic_id: 31,
        phrases: &[
            "pprof sampling at 99 hz",
            "continuous flamegraphs",
            "1% cpu overhead",
        ],
    },
    // Supersedes & special topics
    TopicRule {
        domain_id: 5,
        topic_id: 32,
        phrases: &[
            "sliding 7-day session expiration",
            "rolling 7-day session token",
            "replacing legacy 30-day cookies",
            "automatic sliding renewal",
        ],
    },
    TopicRule {
        domain_id: 3,
        topic_id: 33,
        phrases: &[
            "wal_autocheckpoint = 1000",
            "passive background checkpoints",
        ],
    },
    // Non-duplicate same-domain topics (distinct subtopic axes in same domain)
    TopicRule {
        domain_id: 1,
        topic_id: 34,
        phrases: &[
            "aps-environment",
            "remote push notifications",
            "apns sandbox",
        ],
    },
    TopicRule {
        domain_id: 0,
        topic_id: 35,
        phrases: &["deny_unknown_fields", "toml configuration structs"],
    },
    TopicRule {
        domain_id: 3,
        topic_id: 36,
        phrases: &["pragma foreign_keys = on", "referential integrity"],
    },
    TopicRule {
        domain_id: 2,
        topic_id: 37,
        phrases: &["trap keyboard focus", "active dialog portals"],
    },
    TopicRule {
        domain_id: 4,
        topic_id: 38,
        phrases: &["spdx software bill of materials", "spdx json manifest"],
    },
    TopicRule {
        domain_id: 5,
        topic_id: 39,
        phrases: &["token-bucket rate limiter", "failed password attempts"],
    },
    TopicRule {
        domain_id: 6,
        topic_id: 40,
        phrases: &["tls 1.3 minimum cipher", "modern aead ciphers"],
    },
    TopicRule {
        domain_id: 7,
        topic_id: 41,
        phrases: &["w3c traceparent header", "queued job payloads"],
    },
    TopicRule {
        domain_id: 2,
        topic_id: 42,
        phrases: &[
            "intl.datetimeformat",
            "localized relative and absolute dates",
        ],
    },
    TopicRule {
        domain_id: 0,
        topic_id: 43,
        phrases: &["unix sigterm", "drain active http requests"],
    },
    // Indexed / hidden / scoped distinct topics
    TopicRule {
        domain_id: 3,
        topic_id: 44,
        phrases: &["disaster recovery point-in-time", "cold object storage"],
    },
    TopicRule {
        domain_id: 1,
        topic_id: 45,
        phrases: &[
            "notarizing macos and ios companion",
            "notary keychain profile",
        ],
    },
    TopicRule {
        domain_id: 3,
        topic_id: 46,
        phrases: &["multi-shard backfill scripts", "advisory lock"],
    },
    TopicRule {
        domain_id: 0,
        topic_id: 47,
        phrases: &["incremental codegen stamp", "generated typescript bindings"],
    },
];

/// Deterministic `SplitMix64` generator for reproducible orthogonal/pseudo-orthogonal 768-dim vectors.
fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

fn fnv1a_64(text: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in text.bytes() {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

/// Generates a deterministic L2-normalized 768-dim vector confined to `[start_dim..end_dim)`.
pub fn seeded_subspace_vector(seed: u64, start_dim: usize, end_dim: usize) -> Vec<f32> {
    let mut vec = vec![0.0_f32; EMBEDDING_DIMS];
    let mut state = seed ^ 0xA5A5_5A5A_1234_5678;
    for slot in &mut vec[start_dim..end_dim] {
        let bits = splitmix64(&mut state);
        let sample = u16::try_from((bits >> 48) & 0xFFFF).unwrap_or(0);
        let unit = f32::from(sample) / 65_535.0_f32;
        *slot = unit * 2.0 - 1.0;
    }
    l2_normalize(&vec)
}

/// Deterministic 768-dim synthetic embedding provider using disjoint subspaces:
/// - `[0..128)`: Domain concept prototypes (8 domains -> shared ~0.22 cross-topic similarity within a domain)
/// - `[128..512)`: Subtopic concept prototypes (48 topics -> ~0.92 cosine for paraphrases & near-duplicates)
/// - `[512..640)`: Lightweight character-trigram lexical hash residual (small weight 0.12)
/// - `[640..768)`: Unmatched / exact-symbol / noise orthogonal subspace (so exact-symbol and noise
///   queries produce cosine < 0.20 against all domain memories, faithfully modeling dense vs BM25!)
pub struct TestTopicEmbeddingProvider {
    provider_name: String,
    model_name: String,
    domain_prototypes: Vec<Vec<f32>>,
    topic_prototypes: Vec<Vec<f32>>,
}

impl TestTopicEmbeddingProvider {
    #[must_use]
    pub fn new() -> Self {
        let domain_prototypes: Vec<Vec<f32>> = (0..8_u64)
            .map(|d| seeded_subspace_vector(0x1000 + d * 97, 0, 128))
            .collect();
        let topic_prototypes: Vec<Vec<f32>> = (0..64_u64)
            .map(|t| seeded_subspace_vector(0x2000 + t * 131, 128, 512))
            .collect();
        Self {
            provider_name: "synthetic_topic".to_string(),
            model_name: "topic-proto-768-v1".to_string(),
            domain_prototypes,
            topic_prototypes,
        }
    }

    #[must_use]
    pub fn embed_text(&self, text: &str) -> Vec<f32> {
        let lower = text.to_ascii_lowercase();
        let mut acc = vec![0.0_f32; EMBEDDING_DIMS];
        let mut matched_any = false;

        for rule in TOPIC_RULES {
            let hits = rule
                .phrases
                .iter()
                .filter(|phrase| lower.contains(*phrase))
                .count();
            if hits > 0 {
                matched_any = true;
                let extra = u16::try_from(hits.saturating_sub(1).min(3)).unwrap_or(3);
                let boost = 1.0_f32 + 0.15 * f32::from(extra);
                let dom_proto = &self.domain_prototypes[rule.domain_id];
                let top_proto = &self.topic_prototypes[rule.topic_id];
                for i in 0..128 {
                    acc[i] += 0.28 * boost * dom_proto[i];
                }
                for i in 128..512 {
                    acc[i] += 0.94 * boost * top_proto[i];
                }
            }
        }

        if matched_any {
            // Small deterministic residual in [512..640) so distinct texts differ slightly
            let hash_seed = fnv1a_64(&lower);
            let residual = seeded_subspace_vector(hash_seed, 512, 640);
            for i in 512..640 {
                acc[i] += 0.12 * residual[i];
            }
        } else {
            // Unmatched opaque symbol / generic prompt / unrelated noise -> orthogonal subspace
            let hash_seed = fnv1a_64(&lower);
            let noise = seeded_subspace_vector(hash_seed, 640, 768);
            acc[640..768].copy_from_slice(&noise[640..768]);
        }

        l2_normalize(&acc)
    }
}

impl Default for TestTopicEmbeddingProvider {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl EmbeddingProvider for TestTopicEmbeddingProvider {
    fn name(&self) -> &str {
        &self.provider_name
    }

    fn model(&self) -> &str {
        &self.model_name
    }

    fn dimensions(&self) -> usize {
        EMBEDDING_DIMS
    }

    async fn embed_batch(&self, texts: &[String]) -> BridgeResult<Vec<Vec<f32>>> {
        Ok(texts.iter().map(|t| self.embed_text(t)).collect())
    }

    async fn health_check(&self) -> EmbeddingHealth {
        EmbeddingHealth {
            available: true,
            provider: self.provider_name.clone(),
            model: Some(self.model_name.clone()),
            dimensions: Some(EMBEDDING_DIMS),
            reason: None,
        }
    }
}
