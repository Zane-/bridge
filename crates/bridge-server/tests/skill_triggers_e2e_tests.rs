//! E2E Gate M4: Specialized Skill Trigger Engine (`SKILL.md` v2).
//!
//! - Test 1 (CI): empirical precision / recall / "no-fire" quality suite over 13 realistic
//!   triggered skills, 28 positive turns, and 26 must-not-fire turns with a deterministic
//!   synthetic 768-dim concept embedding provider, plus 20 general Project Memories in the same
//!   project to prove 0% cross-bleed between `memory.recall` and `skills.trigger`.
//! - Test 2 (CI): Hub-global inheritance, precedence, per-project opt-out, `manual`/`always`
//!   isolation, RBAC, `PreTurn` trace, and cache stats over real HTTP.
//! - Test 3 (`#[ignore]`): live Ollama `nomic-embed-text` benchmark and threshold calibration:
//!   `cargo test --release -p bridge-server --test skill_triggers_e2e_tests -- --ignored --nocapture`

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use async_trait::async_trait;
use bridge_core::{
    AgentRole, BridgeResult, BridgeStore, ClaimDispatch, ContextHook, CreateProjectSkill,
    HookRunStatus, MessageSource, PermissionProfile, PostMessage, PreTurnContext,
    PreTurnHookResponse, ProjectSkill, ProjectSkillOverride, ProjectSkillsResponse,
    RunContextTraceResponse, SkillActivationMode, SkillMode, SkillTriggerTestResponse,
    UpsertProject, l2_normalize,
};
use bridge_server::AuthConfig;
use bridge_server::context::MemoryRecallHook;
use bridge_server::memory::{EmbeddingConfig, EmbeddingHealth, EmbeddingProvider, MemoryEngine};
use bridge_server::skill_engine::{
    NOMIC_EMBED_TEXT_DEFAULT_SKILL_MIN_SIMILARITY, SKILL_QUERY_EMBEDDING_CACHE_NAMESPACE,
    SKILL_TRIGGER_HOOK_ID, SkillEngine, SkillTriggerHook,
};
use bridge_store::SqliteStore;
use common::TestServer;
use reqwest::StatusCode;
use serde_json::{Value, json};
use uuid::Uuid;

// ---------------------------------------------------------------------------
// Benchmark corpus (shared by the synthetic CI suite and the live Ollama benchmark)
// ---------------------------------------------------------------------------

struct SkillDef {
    name: &'static str,
    description: &'static str,
    phrases: &'static [&'static str],
    keywords: &'static [&'static str],
    errors: &'static [&'static str],
    paths: &'static [&'static str],
}

const SKILLS: &[SkillDef] = &[
    SkillDef {
        name: "ios-release-signing",
        description: "Diagnose and fix iOS Release code signing, provisioning profile, and Xcode archive failures.",
        phrases: &[
            "iOS release build failing code signing on device",
            "Xcode archive signing mismatch",
            "provisioning profile does not match the app bundle identifier",
        ],
        keywords: &["CodeSign", "provisioning profile", "derivedDataPath"],
        errors: &["errSecInternalComponent", "No profiles for .* were found"],
        paths: &["ios/**", "**/*.pbxproj"],
    },
    SkillDef {
        name: "sqlite-lock-contention",
        description: "Resolve SQLite database lock contention, busy timeouts, and concurrent writer stalls.",
        phrases: &[
            "sqlite write contention and lock timeouts",
            "concurrent writers blocking the sqlite database",
            "tune WAL journal mode and busy timeout",
        ],
        keywords: &["SQLITE_BUSY", "busy_timeout"],
        errors: &["database is locked"],
        paths: &[],
    },
    SkillDef {
        name: "rust-clippy-lints",
        description: "Fix Rust Clippy lint failures that break the build under deny warnings.",
        phrases: &[
            "fix rust lint warnings failing the build",
            "clippy pedantic lint errors in rust code",
        ],
        keywords: &["clippy", "-D warnings"],
        errors: &[],
        paths: &[],
    },
    SkillDef {
        name: "web-dark-mode-theming",
        description: "Adjust web UI dark mode theme colors, contrast, and design tokens.",
        phrases: &[
            "adjust colors for the dark theme in the web settings page",
            "fix low contrast text in dark mode",
        ],
        keywords: &["dark mode", "design tokens"],
        errors: &[],
        paths: &["app/src/styles/**"],
    },
    SkillDef {
        name: "docker-image-build",
        description: "Debug Dockerfile and container image build failures, layer caching, and multi-stage builds.",
        phrases: &[
            "container image build failing",
            "docker layer cache not reused between builds",
        ],
        keywords: &["Dockerfile", "docker build"],
        errors: &["failed to solve"],
        paths: &["**/Dockerfile", "docker/**"],
    },
    SkillDef {
        name: "github-actions-ci",
        description: "Repair GitHub Actions CI workflow configuration, runners, and job failures.",
        phrases: &[
            "CI pipeline workflow job misconfigured",
            "github actions runner job failing on push",
        ],
        keywords: &["GitHub Actions", "workflow_dispatch"],
        errors: &["Process completed with exit code"],
        paths: &[".github/workflows/**"],
    },
    SkillDef {
        name: "postgres-schema-migrations",
        description: "Write and repair Postgres schema migrations that fail to apply or roll back.",
        phrases: &[
            "database schema migration fails to apply",
            "roll back a broken postgres migration",
        ],
        keywords: &["sqlx migrate", "schema migration"],
        errors: &["relation .* does not exist"],
        paths: &["db/migrations/**"],
    },
    SkillDef {
        name: "kubernetes-deploy-recovery",
        description: "Recover Kubernetes deployments with crashing pods, failed rollouts, and image pull errors.",
        phrases: &[
            "pods keep restarting after a kubernetes deploy",
            "kubernetes rollout stuck with crashing containers",
        ],
        keywords: &["kubectl", "CrashLoopBackOff"],
        errors: &["Back-off restarting failed container"],
        paths: &["k8s/**", "helm/**"],
    },
    SkillDef {
        name: "tls-certificate-renewal",
        description: "Renew and debug expired or untrusted TLS certificates and HTTPS handshake failures.",
        phrases: &[
            "renew expired https certificates",
            "tls handshake fails because the certificate is not trusted",
        ],
        keywords: &["x509", "TLS certificate"],
        errors: &[
            "certificate has expired",
            "certificate signed by unknown authority",
        ],
        paths: &[],
    },
    SkillDef {
        name: "memory-leak-profiling",
        description: "Profile and fix memory leaks, unbounded heap growth, and out-of-memory crashes.",
        phrases: &[
            "process memory keeps growing until it crashes",
            "find what is leaking heap memory",
        ],
        keywords: &["heap profile", "OOMKilled"],
        errors: &["memory allocation of .* failed", "out of memory"],
        paths: &[],
    },
    SkillDef {
        name: "git-merge-conflicts",
        description: "Resolve git merge and rebase conflicts safely without losing changes.",
        phrases: &[
            "resolve conflicting changes during a git rebase",
            "fix merge conflicts in a pull request branch",
        ],
        keywords: &["merge conflict", "git rebase"],
        errors: &["CONFLICT (content)"],
        paths: &[],
    },
    SkillDef {
        name: "flaky-test-triage",
        description: "Triage flaky, nondeterministic tests that fail intermittently in CI.",
        phrases: &[
            "tests pass locally but fail intermittently in CI",
            "nondeterministic test failures from timing races",
        ],
        keywords: &["flaky test", "nondeterministic"],
        errors: &[],
        paths: &[],
    },
    SkillDef {
        name: "api-rate-limit-backoff",
        description: "Handle upstream API rate limiting with retries, exponential backoff, and quotas.",
        phrases: &[
            "upstream API is throttling our requests",
            "add exponential backoff when the API rate limits us",
        ],
        keywords: &["rate limit", "429 Too Many Requests"],
        errors: &["429 Too Many Requests"],
        paths: &[],
    },
];

/// Positive turns firing through deterministic triggers (`paths`, `error_patterns`, `keywords`).
const DETERMINISTIC_POSITIVES: &[(&str, &[&str], &str)] = &[
    (
        "xcodebuild archive failed with errSecInternalComponent",
        &[],
        "ios-release-signing",
    ),
    (
        "fix the build settings for the app target",
        &["ios/App.xcodeproj/project.pbxproj"],
        "ios-release-signing",
    ),
    (
        "seeing SQLITE_BUSY when two agents write at once",
        &[],
        "sqlite-lock-contention",
    ),
    (
        "cargo clippy fails with -D warnings after the toolchain bump",
        &[],
        "rust-clippy-lints",
    ),
    (
        "update the base layer used by the dev environment",
        &["docker/dev.Dockerfile"],
        "docker-image-build",
    ),
    (
        "Error: Process completed with exit code 1 in the test job",
        &[".github/workflows/ci.yml"],
        "github-actions-ci",
    ),
    (
        "relation users does not exist after deploying",
        &["db/migrations/0042_users.sql"],
        "postgres-schema-migrations",
    ),
    (
        "kubectl get pods shows CrashLoopBackOff",
        &[],
        "kubernetes-deploy-recovery",
    ),
    (
        "curl fails: x509: certificate signed by unknown authority",
        &[],
        "tls-certificate-renewal",
    ),
    (
        "worker crashed: memory allocation of 4096 bytes failed",
        &[],
        "memory-leak-profiling",
    ),
    (
        "CONFLICT (content): Merge conflict in src/lib.rs",
        &[],
        "git-merge-conflicts",
    ),
    (
        "this flaky test fails one run in ten",
        &[],
        "flaky-test-triage",
    ),
    (
        "upstream returned 429 Too Many Requests again",
        &[],
        "api-rate-limit-backoff",
    ),
    (
        "No profiles for 'com.acme.app' were found",
        &[],
        "ios-release-signing",
    ),
    (
        "tweak the spacing tokens",
        &["app/src/styles/theme.css"],
        "web-dark-mode-theming",
    ),
];

/// Pure semantic paraphrases (no keyword, error pattern, or path trigger).
const SEMANTIC_POSITIVES: &[(&str, &str)] = &[
    (
        "my iPhone release install keeps failing the signing step",
        "ios-release-signing",
    ),
    (
        "writes stall because another connection holds the sqlite lock",
        "sqlite-lock-contention",
    ),
    (
        "the build breaks on a pile of new rust lints from the linter",
        "rust-clippy-lints",
    ),
    (
        "text is unreadable on the settings screen in the dark theme",
        "web-dark-mode-theming",
    ),
    (
        "our container image no longer builds after bumping the base",
        "docker-image-build",
    ),
    (
        "the github workflow job fails right after checkout",
        "github-actions-ci",
    ),
    (
        "the new postgres schema change won't apply on staging",
        "postgres-schema-migrations",
    ),
    (
        "after deploying, the pods restart over and over in the cluster",
        "kubernetes-deploy-recovery",
    ),
    (
        "browsers say our https certificate expired yesterday",
        "tls-certificate-renewal",
    ),
    (
        "the service heap keeps leaking all day until it gets killed",
        "memory-leak-profiling",
    ),
    (
        "rebasing my branch onto main produced conflicting hunks",
        "git-merge-conflicts",
    ),
    (
        "this test randomly passes on my laptop but intermittently fails in CI",
        "flaky-test-triage",
    ),
    (
        "the vendor API keeps throttling us so we need a backoff",
        "api-rate-limit-backoff",
    ),
];

/// Unrelated developer turns on which no skill may fire (including keyword near-misses like
/// "Go"/"good" and "codesigning-free").
const NEGATIVES: &[&str] = &[
    "Add a loading spinner to the project list page",
    "Rename the parse_config function to load_config across the crate",
    "Write release notes for version 2.4",
    "Fix the SQLite FTS5 query ranking used by the memory search page",
    "Add a new column for due dates to the work item table view",
    "Update the README with installation steps",
    "Implement pagination for the audit log endpoint",
    "Refactor the dispatcher prompt builder into smaller functions",
    "Add unit tests for the slug normalization helper",
    "Translate the onboarding copy into Spanish",
    "Make the sidebar collapsible on narrow screens",
    "Bump the serde dependency to the latest patch release",
    "Good morning, can you summarize what changed yesterday?",
    "Add a keyboard shortcut to open the command palette",
    "Compute weekly active agents for the telemetry dashboard",
    "Draft a design doc for project milestones",
    "Change the default daily report hour to 9am",
    "Add an avatar upload button to the profile page",
    "Explain how the build lease queue prioritizes projects",
    "Sort the goals list by most recently updated",
    "Remove the deprecated v1 export endpoint",
    "Add a tooltip explaining the confidence badge",
    "Write a voice call greeting for new members",
    "Improve the error message when a token is revoked",
    "Go through the open review comments and reply to each",
    "Document the codesigning-free web build in the wiki",
];

/// General Project Memories seeded into the same project (some topically close to skills).
const MEMORIES: &[(&str, &str)] = &[
    (
        "Release archive signing checklist",
        "Bump the build number before archiving the iOS app and attach release notes.",
    ),
    (
        "SQLite store lives in the hub data dir",
        "The hub database file sits next to the config; back it up before upgrades.",
    ),
    (
        "Run cargo fmt before pushing",
        "Formatting is enforced in presubmit; run cargo fmt --all locally.",
    ),
    (
        "Web settings use the shared card layout",
        "New settings panels reuse the card primitives in the settings folder.",
    ),
    (
        "Dev container image is rebuilt weekly",
        "The dev image refresh runs every Monday; expect cold caches.",
    ),
    (
        "CI runs only on demand",
        "GitHub workflows are manual to save minutes; run presubmit locally.",
    ),
    (
        "Postgres is not used by the hub",
        "Bridge stores everything in SQLite; Postgres only appears in customer projects.",
    ),
    (
        "Staging cluster lives in us-east",
        "The staging cluster runs in us-east with two nodes.",
    ),
    (
        "Certificates are managed by the proxy",
        "TLS terminates at the reverse proxy; the hub serves plain HTTP on loopback.",
    ),
    (
        "Telemetry dashboard counts weekly agents",
        "Weekly active agents are computed from run starts.",
    ),
    (
        "Prefer rebase over merge commits",
        "Keep history linear: rebase feature branches on main before review.",
    ),
    (
        "Nightly sync runs at 2am",
        "The vendor sync job runs nightly at 2am hub local time.",
    ),
    (
        "Daily report default hour",
        "Daily reports default to 18:00 unless a project overrides the hour.",
    ),
    (
        "Avatar uploads are capped at 1 MB",
        "Profile avatars larger than 1 MB are rejected by the API.",
    ),
    (
        "Build lease priorities",
        "High-priority projects jump the build lease queue ahead of normal ones.",
    ),
    (
        "Goals sort by updated time",
        "The goals list defaults to most recently updated first.",
    ),
    (
        "Export endpoint deprecation",
        "The v1 export endpoint is deprecated in favor of the v2 bundle export.",
    ),
    (
        "Confidence badge meaning",
        "The confidence badge reflects how often a memory was confirmed by reviewers.",
    ),
    (
        "Voice call greetings",
        "Voice greetings should stay under ten seconds and mention the project name.",
    ),
    (
        "Token revocation behavior",
        "Revoked tokens fail immediately with 401 and an explicit error message.",
    ),
];

const PRIMARY: &str = "alpha";

// ---------------------------------------------------------------------------
// Deterministic synthetic concept embedding provider (768 dims)
// ---------------------------------------------------------------------------

/// Concept vocabularies: each skill domain owns one dimension; every other token lands in a
/// hashed "generic" bucket. Mimics a semantic model where on-topic paraphrases align strongly
/// while unrelated or single-incidental-word turns do not.
const DOMAIN_TOKENS: &[&[&str]] = &[
    &[
        "ios",
        "iphone",
        "ipad",
        "xcode",
        "xcodebuild",
        "codesign",
        "signing",
        "signed",
        "provisioning",
        "provision",
        "keychain",
        "entitlements",
        "archive",
    ],
    &[
        "sqlite",
        "lock",
        "locked",
        "locking",
        "busy",
        "wal",
        "contention",
        "writers",
    ],
    &["clippy", "lint", "lints", "linter", "pedantic"],
    &[
        "dark",
        "theme",
        "themes",
        "contrast",
        "colors",
        "color",
        "unreadable",
    ],
    &[
        "docker",
        "container",
        "containers",
        "dockerfile",
        "image",
        "layer",
    ],
    &[
        "github",
        "workflow",
        "workflows",
        "actions",
        "runner",
        "runners",
        "pipeline",
    ],
    &[
        "postgres",
        "postgresql",
        "migration",
        "migrations",
        "migrate",
        "schema",
    ],
    &[
        "kubernetes",
        "k8s",
        "pod",
        "pods",
        "kubectl",
        "rollout",
        "cluster",
        "crashloopbackoff",
        "helm",
    ],
    &[
        "tls",
        "certificate",
        "certificates",
        "cert",
        "https",
        "x509",
        "handshake",
        "ssl",
    ],
    &["leak", "leaking", "leaks", "heap", "oom", "allocation"],
    &[
        "conflict",
        "conflicts",
        "conflicting",
        "rebase",
        "rebasing",
        "merge",
    ],
    &[
        "flaky",
        "flake",
        "intermittently",
        "intermittent",
        "nondeterministic",
        "randomly",
    ],
    &[
        "throttling",
        "throttled",
        "throttle",
        "ratelimit",
        "backoff",
        "quota",
        "429",
    ],
];
const SYNTHETIC_DIMS: usize = 768;
const GENERIC_BUCKET_START: usize = 100;
const GENERIC_WEIGHT: f32 = 0.45;

struct ConceptEmbeddingProvider;

fn fnv1a(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

impl ConceptEmbeddingProvider {
    fn embed_text(text: &str) -> Vec<f32> {
        let mut vector = vec![0.0_f32; SYNTHETIC_DIMS];
        let lower = text.to_ascii_lowercase();
        for token in lower
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|t| !t.is_empty())
        {
            if let Some(domain) = DOMAIN_TOKENS.iter().position(|d| d.contains(&token)) {
                vector[domain] += 1.0;
            } else {
                let span = u64::try_from(SYNTHETIC_DIMS - GENERIC_BUCKET_START).unwrap_or(1);
                let bucket = usize::try_from(fnv1a(token) % span).unwrap_or(0);
                vector[GENERIC_BUCKET_START + bucket] += GENERIC_WEIGHT;
            }
        }
        l2_normalize(&vector)
    }
}

#[async_trait]
impl EmbeddingProvider for ConceptEmbeddingProvider {
    fn name(&self) -> &'static str {
        "synthetic"
    }

    fn model(&self) -> &'static str {
        "concept-768"
    }

    fn dimensions(&self) -> usize {
        SYNTHETIC_DIMS
    }

    async fn embed_batch(&self, texts: &[String]) -> BridgeResult<Vec<Vec<f32>>> {
        Ok(texts.iter().map(|t| Self::embed_text(t)).collect())
    }

    async fn health_check(&self) -> EmbeddingHealth {
        EmbeddingHealth {
            available: true,
            provider: "synthetic".to_string(),
            model: Some("concept-768".to_string()),
            dimensions: Some(SYNTHETIC_DIMS),
            reason: None,
        }
    }
}

fn synthetic_config() -> EmbeddingConfig {
    EmbeddingConfig {
        provider: "synthetic".to_string(),
        base_url: String::new(),
        model: "concept-768".to_string(),
        dimensions: SYNTHETIC_DIMS,
        timeout_ms: 2_000,
        api_key_env: None,
        batch_size: 16,
    }
}

// ---------------------------------------------------------------------------
// Shared harness
// ---------------------------------------------------------------------------

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Result<Self> {
        let path = std::env::temp_dir().join(format!("{prefix}-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&path)?;
        Ok(Self(path))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn skill_payload(def: &SkillDef) -> Value {
    json!({
        "name": def.name,
        "description": def.description,
        "body": format!("# {}\n\n1. Reproduce the failure.\n2. Apply the {} playbook.\n3. Verify the fix.", def.name, def.name),
        "modes": [],
        "activation": { "mode": "triggered" },
        "triggers": {
            "paths": def.paths,
            "keywords": def.keywords,
            "error_patterns": def.errors,
            "semantic_phrases": def.phrases,
        },
    })
}

async fn seed_project_in_store(store: &Arc<dyn BridgeStore>, slug: &str) -> Result<()> {
    let input: UpsertProject = serde_json::from_value(json!({
        "slug": slug,
        "name": slug,
        "default_branch": "main",
    }))?;
    store.upsert_project(input).await?;
    Ok(())
}

async fn seed_corpus(store: &Arc<dyn BridgeStore>, slug: &str) -> Result<BTreeMap<String, String>> {
    seed_project_in_store(store, slug).await?;
    let mut ids = BTreeMap::new();
    for def in SKILLS {
        let mut input: CreateProjectSkill = serde_json::from_value(skill_payload(def))?;
        input.project_slug = slug.to_string();
        input.created_by = "bench".to_string();
        let created = store.create_project_skill(input).await?;
        ensure!(created.activation.mode == SkillActivationMode::Triggered);
        ids.insert(created.id, created.name);
    }
    for (title, body) in MEMORIES {
        store
            .create_memory(serde_json::from_value(json!({
                "project_slug": slug,
                "title": title,
                "body": body,
                "recall": "ambient",
                "kind": "architecture",
                "author_id": "bench",
            }))?)
            .await?;
    }
    Ok(ids)
}

fn pre_turn_ctx(slug: &str, query: &str, paths: &[&str]) -> PreTurnContext {
    PreTurnContext {
        project_slug: slug.to_string(),
        query: query.to_string(),
        touched_paths: paths.iter().map(ToString::to_string).collect(),
        mode: Some(SkillMode::Build),
        ..PreTurnContext::default()
    }
}

#[derive(Debug, Default)]
struct QualityMetrics {
    true_positives: usize,
    false_positives: usize,
    false_negatives: usize,
    negatives: usize,
    negatives_fired: usize,
    misses: Vec<String>,
    false_fires: Vec<String>,
    latencies: Vec<Duration>,
}

#[allow(clippy::cast_precision_loss)]
fn ratio(num: usize, den: usize) -> f64 {
    if den == 0 {
        1.0
    } else {
        num as f64 / den as f64
    }
}

impl QualityMetrics {
    fn precision(&self) -> f64 {
        ratio(
            self.true_positives,
            self.true_positives + self.false_positives,
        )
    }

    fn recall(&self) -> f64 {
        ratio(
            self.true_positives,
            self.true_positives + self.false_negatives,
        )
    }

    fn false_fire_rate(&self) -> f64 {
        ratio(self.negatives_fired, self.negatives)
    }

    fn latency_percentile(&self, pct: usize) -> Duration {
        let mut sorted = self.latencies.clone();
        sorted.sort();
        if sorted.is_empty() {
            return Duration::ZERO;
        }
        let idx = (sorted.len() * pct / 100).min(sorted.len() - 1);
        sorted[idx]
    }

    fn table(&self, label: &str) -> String {
        format!(
            "| {label} | precision {:.3} | recall {:.3} | false-fire {:.3} ({}/{}) | TP {} FP {} FN {} | p50 {:.2?} | p95 {:.2?} |",
            self.precision(),
            self.recall(),
            self.false_fire_rate(),
            self.negatives_fired,
            self.negatives,
            self.true_positives,
            self.false_positives,
            self.false_negatives,
            self.latency_percentile(50),
            self.latency_percentile(95),
        )
    }
}

/// Runs every corpus turn through the real `SkillTriggerHook` (and `MemoryRecallHook` when
/// given, checking zero cross-bleed in both directions).
async fn run_quality_suite(
    skill_hook: &SkillTriggerHook,
    memory_hook: Option<&MemoryRecallHook>,
    slug: &str,
    skill_ids: &BTreeMap<String, String>,
    memory_ids: &BTreeSet<String>,
) -> Result<QualityMetrics> {
    let mut metrics = QualityMetrics::default();
    let positives = DETERMINISTIC_POSITIVES
        .iter()
        .map(|(q, p, e)| (*q, *p, Some(*e)))
        .chain(
            SEMANTIC_POSITIVES
                .iter()
                .map(|(q, e)| (*q, &[][..], Some(*e))),
        )
        .chain(NEGATIVES.iter().map(|q| (*q, &[][..], None)));
    for (query, paths, expected) in positives {
        let ctx = pre_turn_ctx(slug, query, paths);
        let started = Instant::now();
        let injection = skill_hook.pre_turn(&ctx).await?;
        metrics.latencies.push(started.elapsed());
        let fired: BTreeSet<String> = injection.as_ref().map_or_else(BTreeSet::new, |inj| {
            inj.trace_items
                .iter()
                .map(|item| item.title.clone())
                .collect()
        });
        if let Some(inj) = &injection {
            ensure!(inj.hook_id == SKILL_TRIGGER_HOOK_ID);
            ensure!(inj.content.starts_with("[TRIGGERED SKILLS]"));
            for item in &inj.trace_items {
                ensure!(
                    item.kind == "skill",
                    "skill hook emitted non-skill item {item:?}"
                );
                ensure!(
                    skill_ids.contains_key(&item.item_id) && !memory_ids.contains(&item.item_id),
                    "cross-bleed: skill hook emitted non-skill id {}",
                    item.item_id
                );
                ensure!(!item.reason.is_empty());
            }
        }
        if let Some(hook) = memory_hook
            && let Some(mem) = hook.pre_turn(&ctx).await?
        {
            for item in &mem.trace_items {
                ensure!(
                    !skill_ids.contains_key(&item.item_id),
                    "cross-bleed: memory hook emitted skill id {}",
                    item.item_id
                );
                ensure!(
                    memory_ids.contains(&item.item_id),
                    "memory hook emitted unknown id {}",
                    item.item_id
                );
            }
            ensure!(!mem.content.contains("[TRIGGERED SKILLS]"));
        }
        if let Some(name) = expected {
            if fired.contains(name) {
                metrics.true_positives += 1;
            } else {
                metrics.false_negatives += 1;
                metrics.misses.push(format!("{name} <- {query}"));
            }
            let extra: Vec<&String> = fired.iter().filter(|n| n.as_str() != name).collect();
            metrics.false_positives += extra.len();
            for n in extra {
                metrics.false_fires.push(format!("{n} <- {query}"));
            }
        } else {
            metrics.negatives += 1;
            if !fired.is_empty() {
                metrics.negatives_fired += 1;
                metrics.false_positives += fired.len();
                metrics.false_fires.push(format!("{fired:?} <- {query}"));
            }
        }
    }
    Ok(metrics)
}

// ---------------------------------------------------------------------------
// Test 1: empirical precision / recall / no-fire quality suite (synthetic, CI)
// ---------------------------------------------------------------------------

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn skill_trigger_quality_precision_recall_no_fire_and_zero_cross_bleed() -> Result<()> {
    let dir = TempDir::new("bridge-skill-quality")?;
    let store: Arc<dyn BridgeStore> = Arc::new(SqliteStore::open_in_memory()?);
    let skill_ids = seed_corpus(&store, PRIMARY).await?;
    ensure!(skill_ids.len() >= 12);

    let provider: Arc<dyn EmbeddingProvider> = Arc::new(ConceptEmbeddingProvider);
    let memory_engine = Arc::new(MemoryEngine::with_provider(
        Arc::clone(&store),
        synthetic_config(),
        Arc::clone(&provider),
        dir.0.clone(),
    ));
    memory_engine.reindex_project(PRIMARY).await?;
    let skill_engine = Arc::new(SkillEngine::new(
        Arc::clone(&store),
        memory_engine.embedding_registry(),
    ));

    let summary = skill_engine.reindex_project_skills(PRIMARY).await?;
    assert_eq!(summary.embedded, SKILLS.len(), "{summary:?}");
    assert_eq!(summary.failed, 0);
    assert_eq!(summary.mode, "cosine");
    let again = skill_engine.reindex_project_skills(PRIMARY).await?;
    assert_eq!((again.embedded, again.skipped), (0, SKILLS.len()));

    // Strict SRP storage isolation: skill vectors only in `skill_embeddings`, memory vectors
    // only in `memory_embeddings`.
    let memory_ids: BTreeSet<String> = store
        .list_memories(serde_json::from_value(json!({ "project_slug": PRIMARY }))?)
        .await?
        .into_iter()
        .map(|m| m.id)
        .collect();
    assert_eq!(memory_ids.len(), MEMORIES.len());
    let skill_vec_ids: BTreeSet<String> = store
        .list_skill_embeddings(PRIMARY)
        .await?
        .into_iter()
        .map(|r| r.skill_id)
        .collect();
    assert_eq!(
        skill_vec_ids,
        skill_ids.keys().cloned().collect::<BTreeSet<_>>()
    );
    let memory_vec_ids: BTreeSet<String> = store
        .list_memory_embeddings(PRIMARY)
        .await?
        .into_iter()
        .map(|r| r.memory_id)
        .collect();
    assert!(memory_vec_ids.is_disjoint(&skill_vec_ids));
    assert!(memory_vec_ids.is_subset(&memory_ids));

    let skill_hook = SkillTriggerHook::new(Arc::clone(&skill_engine));
    let memory_hook = MemoryRecallHook::new(Arc::clone(&memory_engine));
    let metrics = run_quality_suite(
        &skill_hook,
        Some(&memory_hook),
        PRIMARY,
        &skill_ids,
        &memory_ids,
    )
    .await?;
    println!(
        "{}\nmisses: {:?}\nfalse fires: {:?}",
        metrics.table("synthetic concept-768"),
        metrics.misses,
        metrics.false_fires
    );
    let positives = DETERMINISTIC_POSITIVES.len() + SEMANTIC_POSITIVES.len();
    assert!(positives >= 24 && NEGATIVES.len() >= 24);
    assert!(
        metrics.precision() >= 0.95,
        "{}",
        metrics.table("synthetic")
    );
    assert!(metrics.recall() >= 0.90, "{}", metrics.table("synthetic"));
    assert!(
        metrics.false_fire_rate() < 0.02,
        "{}",
        metrics.table("synthetic")
    );

    // Deterministic triggers keep working with no embedding backend at all (Ollama offline).
    let lexical_engine = Arc::new(SkillEngine::new(
        Arc::clone(&store),
        Arc::new(
            bridge_server::memory::EmbeddingProviderRegistry::from_config(
                EmbeddingConfig::lexical_only(),
            ),
        ),
    ));
    let lexical_hook = SkillTriggerHook::new(Arc::clone(&lexical_engine));
    for (query, paths, expected) in DETERMINISTIC_POSITIVES {
        let inj = lexical_hook
            .pre_turn(&pre_turn_ctx(PRIMARY, query, paths))
            .await?
            .with_context(|| format!("deterministic-only miss: {query}"))?;
        ensure!(
            inj.trace_items.iter().any(|i| i.title == *expected),
            "deterministic-only miss: {query}"
        );
        ensure!(inj.meta["embedding_mode"] == "deterministic_only");
    }
    for query in NEGATIVES {
        ensure!(
            lexical_hook
                .pre_turn(&pre_turn_ctx(PRIMARY, query, &[]))
                .await?
                .is_none(),
            "deterministic-only false fire: {query}"
        );
    }

    // Per-call cache_hit: the first semantic turn misses, an identical repeat hits.
    let probe = pre_turn_ctx(
        PRIMARY,
        "pods restart forever in the kubernetes cluster",
        &[],
    );
    let first = skill_hook.pre_turn(&probe).await?.context("probe fires")?;
    let second = skill_hook.pre_turn(&probe).await?.context("probe fires")?;
    assert!(!first.cache_hit && second.cache_hit);
    assert_eq!(
        skill_engine.query_embedding_cache().namespace(),
        SKILL_QUERY_EMBEDDING_CACHE_NAMESPACE
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// Test 2: Hub-global inheritance, precedence, opt-out, isolation, RBAC & trace (HTTP)
// ---------------------------------------------------------------------------

async fn seed_project(server: &TestServer, admin: &str, slug: &str) -> Result<()> {
    let resp = server
        .post_json(
            "/api/projects",
            Some(admin),
            json!({ "slug": slug, "name": slug, "default_branch": "main" }),
        )
        .await?;
    ensure!(resp.status() == StatusCode::OK, "seed project {slug}");
    Ok(())
}

async fn test_triggers(
    server: &TestServer,
    token: &str,
    slug: &str,
    body: Value,
) -> Result<SkillTriggerTestResponse> {
    Ok(serde_json::from_value(
        server
            .post_expect_json(
                &format!("/api/projects/{slug}/skills/test-triggers"),
                Some(token),
                body,
                StatusCode::OK,
            )
            .await?,
    )?)
}

fn fired_names(resp: &SkillTriggerTestResponse) -> Vec<(String, SkillActivationMode)> {
    resp.active_skills
        .iter()
        .map(|m| (m.name.clone(), m.activation_mode))
        .collect()
}

async fn claim_run(server: &TestServer, slug: &str) -> Result<String> {
    let msg = server
        .store
        .post_message(PostMessage {
            project_slug: slug.to_string(),
            channel: "general".to_string(),
            author_id: "owner-admin".to_string(),
            author_display: None,
            author_role: Some(AgentRole::Admin),
            body: "@worker-agent please fix signing".to_string(),
            mentions: vec!["worker-agent".to_string()],
            source: MessageSource::Web,
            external_ref: None,
        })
        .await?;
    let outcome = server
        .store
        .claim_dispatch(ClaimDispatch {
            agent_id: "worker-agent".to_string(),
            project_slug: slug.to_string(),
            scope_key: "channel:general".to_string(),
            reply_channel: "general".to_string(),
            runtime: "claude".to_string(),
            cwd: "/tmp/work".to_string(),
            worktree_branch: None,
            permission_profile: PermissionProfile::WorktreeEdit,
            preassigned_session_id: Some(format!("sess-{}", Uuid::new_v4())),
            trigger_seq: msg.seq,
            coalesced_seqs: vec![msg.seq],
            trigger_source: MessageSource::Web,
            trigger_author_id: "owner-admin".to_string(),
            trigger_author_role: Some(AgentRole::Admin),
            worker_id: "test-worker".to_string(),
            streams_events: false,
            force_rotate: false,
        })
        .await?;
    Ok(outcome.run.context("expected claimed run")?.id)
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn hub_global_inheritance_precedence_opt_out_isolation_rbac_and_trace_http_e2e() -> Result<()>
{
    let dir = TempDir::new("bridge-skill-http")?;
    let data_dir = dir.0.clone();
    let server = TestServer::spawn_with(AuthConfig::fail_closed(), Vec::new(), move |state| {
        let engine = Arc::new(MemoryEngine::with_provider(
            Arc::clone(&state.store),
            synthetic_config(),
            Arc::new(ConceptEmbeddingProvider),
            data_dir,
        ));
        state.with_memory_engine(engine)
    })
    .await?;
    let (_, admin) = server.mint_token("owner-admin", AgentRole::Admin).await?;
    let (_, agent) = server.mint_token("worker-agent", AgentRole::Agent).await?;
    seed_project(&server, &admin, "alpha").await?;
    seed_project(&server, &admin, "beta").await?;

    let global_body = json!({
        "name": "release-signing",
        "description": "Fix iOS release code signing failures.",
        "body": "Check the signing identity, then the provisioning profile.",
        "activation": { "mode": "triggered", "priority": 70 },
        "triggers": { "keywords": ["CodeSign"], "paths": ["ios/**"] },
    });

    // RBAC: non-admin callers cannot create Hub-global skills.
    assert_eq!(
        server
            .post_status("/api/skills/global", Some(&agent), global_body.clone())
            .await?,
        StatusCode::FORBIDDEN
    );
    let global: ProjectSkill = serde_json::from_value(
        server
            .post_expect_json(
                "/api/skills/global",
                Some(&admin),
                global_body,
                StatusCode::CREATED,
            )
            .await?,
    )?;
    assert_eq!(global.source, bridge_core::SkillSource::HubGlobal);
    assert_eq!(global.activation.mode, SkillActivationMode::Triggered);

    // Any authenticated caller can list Hub-global skills.
    let listed = server.get_json("/api/skills/global", Some(&agent)).await?;
    let listed_ids: Vec<&str> = listed["skills"]
        .as_array()
        .context("skills array")?
        .iter()
        .filter_map(|s| s["id"].as_str())
        .collect();
    assert_eq!(listed_ids, vec![global.id.as_str()]);

    // Inherited by both projects.
    for slug in ["alpha", "beta"] {
        let resp: ProjectSkillsResponse = serde_json::from_value(
            server
                .get_json(&format!("/api/projects/{slug}/skills"), Some(&admin))
                .await?,
        )?;
        assert!(resp.skills.iter().any(|s| s.id == global.id && s.enabled));
        let fired = test_triggers(
            &server,
            &admin,
            slug,
            json!({ "query": "CodeSign failed for the archive" }),
        )
        .await?;
        assert_eq!(
            fired_names(&fired),
            vec![(
                "release-signing".to_string(),
                SkillActivationMode::Triggered
            )],
            "{slug}"
        );
        assert!(fired.prompt_section.contains("[TRIGGERED SKILLS]"));
    }

    // Project A opts out; project B still fires. RBAC on overrides.
    let override_path = format!("/api/projects/alpha/skills/{}/override", global.id);
    assert_eq!(
        server
            .patch_status(&override_path, Some(&agent), json!({ "enabled": false }))
            .await?,
        StatusCode::FORBIDDEN
    );
    let saved: ProjectSkillOverride = serde_json::from_value(
        server
            .patch_json(&override_path, Some(&admin), json!({ "enabled": false }))
            .await?
            .json::<Value>()
            .await?,
    )?;
    assert_eq!(
        (saved.project_slug.as_str(), saved.enabled),
        ("alpha", false)
    );
    let alpha_skills: ProjectSkillsResponse = serde_json::from_value(
        server
            .get_json("/api/projects/alpha/skills", Some(&admin))
            .await?,
    )?;
    let alpha_global = alpha_skills
        .skills
        .iter()
        .find(|s| s.id == global.id)
        .context("hub skill listed for alpha")?;
    assert!(alpha_global.enabled && alpha_global.overridden_disabled);
    let alpha_fire = test_triggers(
        &server,
        &admin,
        "alpha",
        json!({ "query": "CodeSign failed for the archive" }),
    )
    .await?;
    assert_eq!(alpha_fire.triggered_count, 0);
    let beta_fire = test_triggers(
        &server,
        &admin,
        "beta",
        json!({ "query": "CodeSign failed for the archive" }),
    )
    .await?;
    assert_eq!(beta_fire.triggered_count, 1);

    // Overrides only target Hub-global or repo skills, and never the reserved hub scope.
    assert_eq!(
        server
            .patch_status(
                "/api/projects/alpha/skills/no-such-skill/override",
                Some(&admin),
                json!({ "enabled": false })
            )
            .await?,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        server
            .patch_status(
                &format!("/api/projects/__hub__/skills/{}/override", global.id),
                Some(&admin),
                json!({ "enabled": false })
            )
            .await?,
        StatusCode::NOT_FOUND
    );

    // Project B shadows the Hub skill with a same-name project skill (Admin > HubGlobal).
    let shadow: ProjectSkill = serde_json::from_value(
        server
            .post_expect_json(
                "/api/projects/beta/skills",
                Some(&admin),
                json!({
                    "name": "release-signing",
                    "description": "Beta's own signing playbook.",
                    "body": "Beta signs with the enterprise certificate.",
                    "activation": { "mode": "triggered" },
                    "triggers": { "keywords": ["enterprise signing"] },
                }),
                StatusCode::CREATED,
            )
            .await?,
    )?;
    let shadowed = test_triggers(
        &server,
        &admin,
        "beta",
        json!({ "query": "CodeSign failed for the archive" }),
    )
    .await?;
    assert!(
        shadowed
            .active_skills
            .iter()
            .all(|m| m.skill_id != global.id),
        "hub skill must be shadowed in beta: {shadowed:?}"
    );
    let own = test_triggers(
        &server,
        &admin,
        "beta",
        json!({ "query": "enterprise signing broke overnight" }),
    )
    .await?;
    assert_eq!(own.active_skills.len(), 1);
    assert_eq!(own.active_skills[0].skill_id, shadow.id);
    assert_eq!(own.active_skills[0].source, bridge_core::SkillSource::Admin);

    // `always` skills never duplicate into the triggered hook; `manual` never auto-fires.
    for (slug, body) in [
        (
            "beta",
            json!({
                "name": "always-conventions",
                "description": "House conventions.",
                "body": "Always run the formatter.",
                "activation": { "mode": "always" },
                "triggers": { "keywords": ["enterprise signing"] },
            }),
        ),
        (
            "alpha",
            json!({
                "name": "manual-signing-audit",
                "description": "Manual signing audit.",
                "body": "Audit every signing identity by hand.",
                "activation": { "mode": "manual" },
                "triggers": { "keywords": ["CodeSign"] },
            }),
        ),
    ] {
        server
            .post_expect_json(
                &format!("/api/projects/{slug}/skills"),
                Some(&admin),
                body,
                StatusCode::CREATED,
            )
            .await?;
    }
    let without_always = test_triggers(
        &server,
        &admin,
        "beta",
        json!({ "query": "enterprise signing broke overnight", "mode": "build" }),
    )
    .await?;
    assert_eq!(
        fired_names(&without_always),
        vec![(
            "release-signing".to_string(),
            SkillActivationMode::Triggered
        )]
    );
    let with_always = test_triggers(
        &server,
        &admin,
        "beta",
        json!({ "query": "enterprise signing broke overnight", "mode": "build", "include_always": true }),
    )
    .await?;
    assert_eq!(with_always.always_count, 1);
    assert_eq!(with_always.triggered_count, 1);
    assert!(with_always.active_skills.iter().any(
        |m| m.name == "always-conventions" && m.activation_mode == SkillActivationMode::Always
    ));
    assert!(with_always.prompt_section.contains("[PROJECT SKILLS"));
    let manual = test_triggers(
        &server,
        &admin,
        "alpha",
        json!({ "query": "CodeSign failed for the archive", "include_always": true }),
    )
    .await?;
    assert_eq!((manual.triggered_count, manual.active_skills.len()), (0, 0));

    // Re-index RBAC and contract.
    assert_eq!(
        server
            .post_status("/api/projects/beta/skills/reindex", Some(&agent), json!({}))
            .await?,
        StatusCode::FORBIDDEN
    );
    let reindex = server
        .post_expect_json(
            "/api/projects/beta/skills/reindex",
            Some(&admin),
            json!({}),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(reindex["mode"], "cosine");
    assert_eq!(reindex["failed"], 0);
    assert!(
        reindex["embedded"].as_u64().unwrap_or(0) + reindex["skipped"].as_u64().unwrap_or(0) >= 1
    );

    // `POST /context/pre-turn` records `skills.trigger` in the run's context trace; the always
    // skill is not duplicated into the triggered section.
    let run_id = claim_run(&server, "beta").await?;
    let mut traces_by_turn = Vec::new();
    for _ in 0..2 {
        let pre: PreTurnHookResponse = serde_json::from_value(
            server
                .post_expect_json(
                    "/api/projects/beta/context/pre-turn",
                    Some(&admin),
                    json!({
                        "run_id": run_id,
                        "agent_id": "worker-agent",
                        "mode": "build",
                        "query": "enterprise signing broke again on the build machine",
                        "record_telemetry": true,
                    }),
                    StatusCode::OK,
                )
                .await?,
        )?;
        let inj = pre
            .injections
            .iter()
            .find(|i| i.hook_id == SKILL_TRIGGER_HOOK_ID)
            .context("skills.trigger injection")?;
        assert!(inj.content.contains("release-signing"));
        assert!(!inj.content.contains("always-conventions"));
        let trace = pre
            .traces
            .iter()
            .find(|t| t.hook_id == SKILL_TRIGGER_HOOK_ID)
            .context("skills.trigger trace")?
            .clone();
        traces_by_turn.push(trace);
    }
    assert_eq!(traces_by_turn[0].status, HookRunStatus::Ok);
    assert!(
        !traces_by_turn[0].cache_hit,
        "first turn misses the skill query cache"
    );
    assert!(
        traces_by_turn[1].cache_hit,
        "repeat turn hits the skill query cache"
    );
    assert!(
        traces_by_turn[0]
            .items
            .iter()
            .all(|i| i.kind == "skill" && i.score.is_some())
    );

    let run_trace: RunContextTraceResponse = serde_json::from_value(
        server
            .get_json(&format!("/api/runs/{run_id}/context-trace"), Some(&admin))
            .await?,
    )?;
    assert!(
        run_trace
            .traces
            .iter()
            .any(|t| t.hook_id == SKILL_TRIGGER_HOOK_ID
                && t.status == HookRunStatus::Ok
                && t.items.iter().any(|i| i.item_id == shadow.id))
    );

    // Unrelated turn: no `skills.trigger` injection at all.
    let quiet: PreTurnHookResponse = serde_json::from_value(
        server
            .post_expect_json(
                "/api/projects/beta/context/pre-turn",
                Some(&admin),
                json!({ "query": "Add a tooltip to the goals page", "mode": "build" }),
                StatusCode::OK,
            )
            .await?,
    )?;
    assert!(
        quiet
            .injections
            .iter()
            .all(|i| i.hook_id != SKILL_TRIGGER_HOOK_ID)
    );

    // Cache observability.
    let stats = server.get_json("/api/cache/stats", Some(&admin)).await?;
    let namespaces: Vec<&str> = stats["caches"]
        .as_array()
        .context("caches")?
        .iter()
        .filter_map(|c| c["namespace"].as_str())
        .collect();
    assert!(
        namespaces.contains(&SKILL_QUERY_EMBEDDING_CACHE_NAMESPACE),
        "{namespaces:?}"
    );

    // Hub-global delete cascades: no project fires it any more.
    server
        .delete_json(&format!("/api/skills/{}", global.id), Some(&admin))
        .await?;
    let after_delete = test_triggers(
        &server,
        &admin,
        "beta",
        json!({ "query": "CodeSign failed for the archive" }),
    )
    .await?;
    assert!(
        after_delete
            .active_skills
            .iter()
            .all(|m| m.skill_id != global.id)
    );
    let globals_left = server.get_json("/api/skills/global", Some(&admin)).await?;
    assert_eq!(globals_left["skills"].as_array().map(Vec::len), Some(0));
    Ok(())
}

#[tokio::test]
async fn test_triggers_prompt_section_matches_any_mode_always_and_max_triggered_gt_3() -> Result<()>
{
    let dir = TempDir::new("bridge-skill-prompt-parity")?;
    let data_dir = dir.0.clone();
    let server = TestServer::spawn_with(AuthConfig::fail_closed(), Vec::new(), move |state| {
        let engine = Arc::new(MemoryEngine::with_provider(
            Arc::clone(&state.store),
            synthetic_config(),
            Arc::new(ConceptEmbeddingProvider),
            data_dir,
        ));
        state.with_memory_engine(engine)
    })
    .await?;
    let (_, admin) = server.mint_token("owner-admin", AgentRole::Admin).await?;
    seed_project(&server, &admin, "gamma").await?;

    // One mode-scoped Always skill and 5 Triggered skills matching the same keyword.
    server
        .post_expect_json(
            "/api/projects/gamma/skills",
            Some(&admin),
            json!({
                "name": "always-review-checklist",
                "description": "Review checklist.",
                "body": "Verify rollback steps before approving.",
                "modes": ["review"],
                "activation": { "mode": "always" },
            }),
            StatusCode::CREATED,
        )
        .await?;
    for idx in 1..=5 {
        server
            .post_expect_json(
                "/api/projects/gamma/skills",
                Some(&admin),
                json!({
                    "name": format!("trig-playbook-{idx}"),
                    "description": format!("Triggered playbook {idx}."),
                    "body": format!("Follow triggered step {idx}."),
                    "activation": { "mode": "triggered", "priority": 50 + idx },
                    "triggers": { "keywords": ["needle-token"] },
                }),
                StatusCode::CREATED,
            )
            .await?;
    }

    let resp = test_triggers(
        &server,
        &admin,
        "gamma",
        json!({
            "query": "hit needle-token during triage",
            "mode": null,
            "include_always": true,
            "max_triggered": 5,
        }),
    )
    .await?;
    assert_eq!(resp.always_count, 1);
    assert_eq!(resp.triggered_count, 5);
    assert_eq!(resp.active_skills.len(), 6);
    assert!(resp.prompt_section.contains("[PROJECT SKILLS]\n"));
    assert!(
        resp.prompt_section
            .contains("Verify rollback steps before approving.")
    );
    assert!(resp.prompt_section.contains("[TRIGGERED SKILLS]\n"));
    for idx in 1..=5 {
        assert!(
            resp.prompt_section
                .contains(&format!("### trig-playbook-{idx}")),
            "missing trig-playbook-{idx} in prompt_section:\n{}",
            resp.prompt_section
        );
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Test 3: live Ollama `nomic-embed-text` benchmark & calibration (ignored)
// ---------------------------------------------------------------------------

#[tokio::test]
#[ignore = "requires a live Ollama with nomic-embed-text on 127.0.0.1:11434"]
#[allow(clippy::too_many_lines)]
async fn live_ollama_nomic_skill_trigger_benchmark() -> Result<()> {
    let dir = TempDir::new("bridge-skill-live")?;
    let store: Arc<dyn BridgeStore> = Arc::new(SqliteStore::open_in_memory()?);
    let skill_ids = seed_corpus(&store, PRIMARY).await?;
    let memory_engine = Arc::new(MemoryEngine::new(
        Arc::clone(&store),
        EmbeddingConfig::default(),
        dir.0.clone(),
    ));
    let provider = memory_engine.provider();
    let health = provider.health_check().await;
    ensure!(
        health.available,
        "Ollama nomic-embed-text unavailable: {:?}",
        health.reason
    );
    ensure!(provider.model().contains("nomic-embed-text"));

    let skill_engine = Arc::new(SkillEngine::new(
        Arc::clone(&store),
        memory_engine.embedding_registry(),
    ));
    let started = Instant::now();
    let summary = skill_engine.reindex_project_skills(PRIMARY).await?;
    let index_ms = started.elapsed();
    ensure!(
        summary.failed == 0 && summary.embedded == SKILLS.len(),
        "{summary:?}"
    );

    // Threshold sweep over raw skill-only cosines.
    let id_by_name: BTreeMap<&str, &str> = skill_ids
        .iter()
        .map(|(id, name)| (name.as_str(), id.as_str()))
        .collect();
    let skills = store.list_project_skills(Some(PRIMARY)).await?;
    let all_turns: Vec<(&str, Option<&str>, bool)> = DETERMINISTIC_POSITIVES
        .iter()
        .map(|(q, _, e)| (*q, Some(*e), true))
        .chain(
            SEMANTIC_POSITIVES
                .iter()
                .map(|(q, e)| (*q, Some(*e), false)),
        )
        .chain(NEGATIVES.iter().map(|q| (*q, None, false)))
        .collect();
    let texts: Vec<String> = all_turns.iter().map(|(q, _, _)| (*q).to_string()).collect();
    let query_vectors = provider.embed_batch(&texts).await?;
    println!("\n| threshold | precision | recall | false-fire |\n|---|---|---|---|");
    for bps in [
        6_000_u16, 6_200, 6_400, 6_500, 6_600, 6_700, 6_800, 7_000, 7_200,
    ] {
        let threshold = f64::from(bps) / 10_000.0;
        let mut m = QualityMetrics::default();
        for ((_, expected, deterministic), qv) in all_turns.iter().zip(&query_vectors) {
            let qv = l2_normalize(qv);
            let mut fired: BTreeSet<&str> = skills
                .iter()
                .filter(|s| {
                    skill_engine
                        .vector_cache()
                        .cosine(
                            PRIMARY,
                            &s.id,
                            provider.name(),
                            provider.model(),
                            &s.effective_intent_hash(),
                            &qv,
                        )
                        .is_some_and(|c| c >= threshold)
                })
                .map(|s| s.name.as_str())
                .collect();
            if *deterministic && let Some(e) = expected {
                fired.insert(e);
            }
            if let Some(e) = expected {
                if fired.contains(e) {
                    m.true_positives += 1;
                } else {
                    m.false_negatives += 1;
                }
                m.false_positives += fired.iter().filter(|n| *n != e).count();
            } else {
                m.negatives += 1;
                m.false_positives += fired.len();
                m.negatives_fired += usize::from(!fired.is_empty());
            }
        }
        println!(
            "| {threshold:.2} | {:.3} | {:.3} | {:.3} |",
            m.precision(),
            m.recall(),
            m.false_fire_rate()
        );
    }
    let _ = id_by_name;

    // End-to-end through the real hook at the calibrated default threshold (cold + warm).
    let hook = SkillTriggerHook::new(Arc::clone(&skill_engine));
    let memory_ids = BTreeSet::new();
    let cold = run_quality_suite(&hook, None, PRIMARY, &skill_ids, &memory_ids).await?;
    let warm = run_quality_suite(&hook, None, PRIMARY, &skill_ids, &memory_ids).await?;
    println!(
        "\nnomic-embed-text default skill threshold = {NOMIC_EMBED_TEXT_DEFAULT_SKILL_MIN_SIMILARITY} (index {} skills in {index_ms:.2?})\n{}\n{}\nmisses: {:?}\nfalse fires: {:?}",
        SKILLS.len(),
        cold.table("live cold (query embed)"),
        warm.table("live warm (query cache)"),
        cold.misses,
        cold.false_fires,
    );
    ensure!(cold.precision() >= 0.95, "{}", cold.table("live"));
    ensure!(cold.recall() >= 0.90, "{}", cold.table("live"));
    ensure!(cold.false_fire_rate() < 0.05, "{}", cold.table("live"));
    Ok(())
}
