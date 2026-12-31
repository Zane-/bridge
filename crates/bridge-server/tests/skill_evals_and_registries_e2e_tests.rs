//! E2E Gate M5: Skill Evals, Pinned External Skill Registries, Playbook Promotion, and
//! Combined Release `PreTurn` Latency Benchmark.
//!
//! - Test 1 (CI): Closed-loop Playbook → Skill + Eval → Live `PreTurn` fire/no-fire E2E.
//! - Test 2 (CI): External Registry pin security, symlink & oversized rejection, Hub-global
//!   per-project opt-out, RBAC, and SQLite TTL cache persistence across Hub restart after origin
//!   deletion.
//! - Test 3 (CI): Standalone `evaluate_skill_directory` pass/fail regression suite.
//! - Test 4 (`#[ignore]`): Combined Release `PreTurn` (`MemoryRecallHook` + `SkillTriggerHook` +
//!   `PersistentTtlCache`) p50/p95 benchmark over 100 warm queries with 500 memories + 15 skills:
//!   `cargo test --release -p bridge-server --test skill_evals_and_registries_e2e_tests -- --ignored --nocapture`

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command as StdCommand;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use async_trait::async_trait;
use bridge_connectors::{CommandRunner, GitHubBridge};
use bridge_core::{
    AgentRole, BridgeResult, BridgeStore, CachePersistenceStore, Clock, CreateProjectMemory,
    CreateProjectSkill, ExternalSkillRegistry, FakeClock, HookRunStatus, MemoryConfidence,
    MemoryLinkRel, MemoryRecallMode, MemoryScope, MemorySource, PlaybookSections, PreTurnContext,
    PreTurnHookResponse, ProjectMemory, ProjectSkill, ProjectSkillEvalReport,
    ProjectSkillsResponse, SkillActivationConfig, SkillActivationMode, SkillEvalCase, SkillEvals,
    SkillMode, SkillRegistrySource, SkillRegistrySyncOutcome, SkillSource, SkillTriggers,
    SystemClock, UpsertProject, format_playbook_body, l2_normalize, parse_skill_markdown,
};
use bridge_server::cache::CacheLifecycleRegistry;
use bridge_server::context::{ContextHookRegistry, register_builtin_context_hooks};
use bridge_server::memory::{EmbeddingConfig, EmbeddingHealth, EmbeddingProvider, MemoryEngine};
use bridge_server::skill_engine::{
    EXTERNAL_SKILL_REGISTRY_CACHE_NAMESPACE, PinnedGitSkillRegistryLoader, SKILL_TRIGGER_HOOK_ID,
    SkillEngine, evaluate_skill_directory,
};
use bridge_server::{
    AppState, AuthConfig, BridgeRuntimeStatus, DiscordBridgeStatus, GitHubBridgeHooks,
    GitHubBridgeStatus, build_router,
};
use bridge_store::SqliteStore;
use common::{FakeCommandRunner, TestServer};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use uuid::Uuid;

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(tag: &str) -> Result<Self> {
        let dir = std::env::temp_dir().join(format!("bridge-m5-{tag}-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn run_git(dir: &Path, args: &[&str]) -> Result<String> {
    let output = StdCommand::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Bridge Test")
        .env("GIT_AUTHOR_EMAIL", "test@bridge.local")
        .env("GIT_COMMITTER_NAME", "Bridge Test")
        .env("GIT_COMMITTER_EMAIL", "test@bridge.local")
        .output()
        .with_context(|| format!("spawn git {args:?}"))?;
    ensure!(
        output.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn mk_project(slug: &str, name: &str) -> UpsertProject {
    UpsertProject {
        slug: slug.to_string(),
        name: name.to_string(),
        repo: None,
        default_branch: Some("main".to_string()),
        goal: None,
        codepaths: None,
        conventions: None,
        discord_channel_id: None,
        discord_webhook_url: None,
    }
}

// ---------------------------------------------------------------------------
// Test 1: Closed-Loop Playbook -> Skill + Eval -> Live PreTurn Fire/No-Fire E2E
// ---------------------------------------------------------------------------

#[tokio::test]
async fn closed_loop_playbook_promotion_eval_and_live_pre_turn_e2e() -> Result<()> {
    let srv = TestServer::spawn(AuthConfig::fail_closed(), Vec::new()).await?;
    let (_, admin_token) = srv.mint_token("hub-admin", AgentRole::Admin).await?;
    let (_, agent_token) = srv.mint_token("dev-agent", AgentRole::Agent).await?;

    srv.store
        .upsert_project(mk_project("demo-app", "Demo App"))
        .await?;
    srv.store
        .upsert_project(mk_project("other-app", "Other App"))
        .await?;

    let playbook_body = format_playbook_body(&PlaybookSections {
        symptom: "Release archive fails with errSecInternalComponent during CodeSign.".to_string(),
        root_cause: "Keychain partition list is missing codesign ACL after keychain lock."
            .to_string(),
        diagnostic_steps: vec![
            "Run security find-identity -v -p codesigning".to_string(),
            "Verify derivedDataPath isolation".to_string(),
        ],
        fix_pattern: "Unlock login keychain and pass explicit provisioning profile.".to_string(),
        regression_tests: vec!["Run scripts/verify_signing.sh".to_string()],
    });

    let playbook = srv
        .store
        .create_memory(CreateProjectMemory {
            project_slug: "demo-app".to_string(),
            slug: Some("playbook-ios-signing-fix".to_string()),
            title: "iOS Release Signing Failure".to_string(),
            body: playbook_body,
            recall: MemoryRecallMode::Ambient,
            kind: "playbook".to_string(),
            concepts: vec!["ios".to_string(), "signing".to_string()],
            triggers: vec![
                "ios/**".to_string(),
                "errSecInternalComponent".to_string(),
                "CodeSign".to_string(),
            ],
            scope: MemoryScope::default(),
            priority: 85,
            source: MemorySource::Human,
            repo_path: None,
            author_id: "hub-admin".to_string(),
            confidence: MemoryConfidence::Confirmed,
            links: Vec::new(),
            meta: BTreeMap::new(),
        })
        .await?;

    let hidden_mem = srv
        .store
        .create_memory(CreateProjectMemory {
            project_slug: "demo-app".to_string(),
            slug: Some("playbook-hidden".to_string()),
            title: "Hidden Playbook".to_string(),
            body: "Hidden body".to_string(),
            recall: MemoryRecallMode::Hidden,
            kind: "playbook".to_string(),
            concepts: Vec::new(),
            triggers: vec!["CodeSign".to_string()],
            scope: MemoryScope::default(),
            priority: 50,
            source: MemorySource::Human,
            repo_path: None,
            author_id: "hub-admin".to_string(),
            confidence: MemoryConfidence::Confirmed,
            links: Vec::new(),
            meta: BTreeMap::new(),
        })
        .await?;

    let review_mem = srv
        .store
        .create_memory(CreateProjectMemory {
            project_slug: "demo-app".to_string(),
            slug: Some("playbook-review".to_string()),
            title: "Needs Review Playbook".to_string(),
            body: "Unverified body".to_string(),
            recall: MemoryRecallMode::Ambient,
            kind: "playbook".to_string(),
            concepts: Vec::new(),
            triggers: vec!["CodeSign".to_string()],
            scope: MemoryScope::default(),
            priority: 50,
            source: MemorySource::Agent,
            repo_path: None,
            author_id: "dev-agent".to_string(),
            confidence: MemoryConfidence::NeedsReview,
            links: Vec::new(),
            meta: BTreeMap::new(),
        })
        .await?;

    // Guardrails: non-admin rejected (403), cross-project rejected (404), hidden & needs_review rejected (400).
    let res_forbidden = srv
        .post_json(
            &format!(
                "/api/projects/demo-app/memories/{}/promote-to-skill",
                playbook.id
            ),
            Some(&agent_token),
            json!({ "mode": "preview" }),
        )
        .await?;
    assert_eq!(res_forbidden.status(), StatusCode::FORBIDDEN);

    let res_cross = srv
        .post_json(
            &format!(
                "/api/projects/other-app/memories/{}/promote-to-skill",
                playbook.id
            ),
            Some(&admin_token),
            json!({ "mode": "preview" }),
        )
        .await?;
    assert_eq!(res_cross.status(), StatusCode::NOT_FOUND);

    let res_hidden = srv
        .post_json(
            &format!(
                "/api/projects/demo-app/memories/{}/promote-to-skill",
                hidden_mem.id
            ),
            Some(&admin_token),
            json!({ "mode": "preview" }),
        )
        .await?;
    assert_eq!(res_hidden.status(), StatusCode::BAD_REQUEST);

    let res_needs_review = srv
        .post_json(
            &format!(
                "/api/projects/demo-app/memories/{}/promote-to-skill",
                review_mem.id
            ),
            Some(&admin_token),
            json!({ "mode": "preview" }),
        )
        .await?;
    assert_eq!(res_needs_review.status(), StatusCode::BAD_REQUEST);

    // Step 1: Preview promotion.
    let preview_res = srv
        .post_json(
            &format!(
                "/api/projects/demo-app/memories/{}/promote-to-skill",
                playbook.id
            ),
            Some(&admin_token),
            json!({ "mode": "preview" }),
        )
        .await?;
    assert_eq!(preview_res.status(), StatusCode::OK);
    let preview_json: Value = preview_res.json().await?;
    assert_eq!(preview_json["mode"], "preview");
    assert!(preview_json["skill"].is_null());
    assert_eq!(
        preview_json["suggested_repo_path"],
        ".bridge/skills/ios-signing-fix/SKILL.md"
    );
    let eval_count = preview_json["eval_count"].as_u64().unwrap_or(0);
    assert!(
        eval_count >= 4,
        "expected >= 4 starter eval cases, got {eval_count}"
    );
    let markdown = preview_json["markdown"].as_str().unwrap_or("");
    assert!(markdown.contains("schema: bridge-skill/v2"));
    let parsed_md =
        parse_skill_markdown(markdown, Some(".bridge/skills/ios-signing-fix/SKILL.md"))?;
    assert_eq!(parsed_md.activation.mode, SkillActivationMode::Triggered);

    // Step 2: Create live triggered admin skill from playbook.
    let create_res = srv
        .post_json(
            &format!(
                "/api/projects/demo-app/memories/{}/promote-to-skill",
                playbook.id
            ),
            Some(&admin_token),
            json!({ "mode": "create_admin_skill" }),
        )
        .await?;
    assert_eq!(create_res.status(), StatusCode::CREATED);
    let create_json: Value = create_res.json().await?;
    assert_eq!(create_json["mode"], "create_admin_skill");
    let promoted_skill: ProjectSkill = serde_json::from_value(create_json["skill"].clone())?;
    assert_eq!(promoted_skill.name, "ios-signing-fix");
    assert_eq!(
        promoted_skill.activation.mode,
        SkillActivationMode::Triggered
    );
    assert_eq!(promoted_skill.source, SkillSource::Admin);

    let updated_memory: ProjectMemory = serde_json::from_value(create_json["memory"].clone())?;
    assert_eq!(
        updated_memory
            .meta
            .get("promoted_skill_id")
            .and_then(Value::as_str),
        Some(promoted_skill.id.as_str())
    );
    assert_eq!(
        updated_memory
            .meta
            .get("promoted_skill_path")
            .and_then(Value::as_str),
        Some(".bridge/skills/ios-signing-fix/SKILL.md")
    );
    assert!(
        updated_memory.links.iter().any(|l| {
            l.rel == MemoryLinkRel::Evidence && l.target == format!("skill:{}", promoted_skill.id)
        }),
        "expected evidence link on source playbook, got {:?}",
        updated_memory.links
    );

    // Step 3: Run SkillEvalRunner over HTTP (`POST /api/projects/demo-app/skills/eval`).
    let eval_res = srv
        .post_json(
            "/api/projects/demo-app/skills/eval",
            Some(&agent_token),
            json!({}),
        )
        .await?;
    assert_eq!(eval_res.status(), StatusCode::OK);
    let report: ProjectSkillEvalReport = eval_res.json().await?;
    assert!(report.all_passed, "eval report failed: {report:?}");
    assert_eq!(report.total_skills_evaluated, 1);
    assert_eq!(report.skills_passed, 1);
    assert_eq!(report.skills_failed, 0);
    assert_eq!(report.failed_cases, 0);
    assert!((report.overall_precision - 1.0).abs() < 1e-9);
    assert!((report.overall_recall - 1.0).abs() < 1e-9);
    assert!(report.overall_false_fire_rate.abs() < 1e-9);

    // Step 4: Live PreTurn fires on matching turn and stays silent on unrelated turn.
    let pre_fire_res = srv
        .post_json(
            "/api/projects/demo-app/context/pre-turn",
            Some(&admin_token),
            json!({
                "query": "xcodebuild archive failed with errSecInternalComponent during CodeSign",
                "mode": "build",
                "touched_paths": ["ios/App.xcodeproj/project.pbxproj"],
                "record_telemetry": false
            }),
        )
        .await?;
    assert_eq!(pre_fire_res.status(), StatusCode::OK);
    let pre_fire: PreTurnHookResponse = pre_fire_res.json().await?;
    let skill_trace = pre_fire
        .traces
        .iter()
        .find(|t| t.hook_id == SKILL_TRIGGER_HOOK_ID)
        .context("missing skills.trigger trace on matching turn")?;
    assert_eq!(skill_trace.status, HookRunStatus::Ok);
    assert!(
        pre_fire.prompt_section.contains("ios-signing-fix"),
        "expected promoted skill in prompt_section, got: {}",
        pre_fire.prompt_section
    );

    let pre_silent_res = srv
        .post_json(
            "/api/projects/demo-app/context/pre-turn",
            Some(&admin_token),
            json!({
                "query": "Update README typography and changelog formatting",
                "mode": "build",
                "touched_paths": ["README.md"],
                "record_telemetry": false
            }),
        )
        .await?;
    assert_eq!(pre_silent_res.status(), StatusCode::OK);
    let pre_silent: PreTurnHookResponse = pre_silent_res.json().await?;
    let silent_trace = pre_silent
        .traces
        .iter()
        .find(|t| t.hook_id == SKILL_TRIGGER_HOOK_ID)
        .context("missing skills.trigger trace on unrelated turn")?;
    assert_eq!(silent_trace.status, HookRunStatus::Skipped);
    assert!(!pre_silent.prompt_section.contains("ios-signing-fix"));

    Ok(())
}

// ---------------------------------------------------------------------------
// Test 2: External Registry Pin Security, Symlink Rejection, Hub-Global Opt-Out & TTL Restart
// ---------------------------------------------------------------------------

struct HubInstance {
    base_url: String,
    client: Client,
    state: AppState,
    loader: Arc<PinnedGitSkillRegistryLoader>,
    handle: tokio::task::JoinHandle<()>,
}

impl Drop for HubInstance {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn spawn_file_hub(
    db_path: &Path,
    data_dir: &Path,
    clock: Arc<dyn Clock>,
    allow_local_file_urls: bool,
) -> Result<HubInstance> {
    let sqlite = Arc::new(SqliteStore::open(db_path)?);
    let persistence: Arc<dyn CachePersistenceStore> =
        Arc::clone(&sqlite) as Arc<dyn CachePersistenceStore>;
    let store: Arc<dyn BridgeStore> = sqlite;

    let memory_engine = Arc::new(
        MemoryEngine::new(
            Arc::clone(&store),
            EmbeddingConfig::lexical_only(),
            data_dir.to_path_buf(),
        )
        .with_cache_persistence(Arc::clone(&clock), Arc::clone(&persistence)),
    );
    let loader = Arc::new(
        PinnedGitSkillRegistryLoader::new(data_dir, Arc::clone(&clock), Arc::clone(&persistence))
            .with_allow_local_file_urls(allow_local_file_urls),
    );
    let skill_engine = Arc::new(
        SkillEngine::new(Arc::clone(&store), memory_engine.embedding_registry())
            .with_cache_persistence(Arc::clone(&clock), Arc::clone(&persistence))
            .with_pinned_registry_loader(Arc::clone(&loader)),
    );
    let cache_registry = Arc::new(CacheLifecycleRegistry::new());
    let _ = cache_registry.register(memory_engine.query_embedding_cache());
    let _ = cache_registry.register(skill_engine.query_embedding_cache());
    let _ = cache_registry.register(loader.cache());
    let _ = cache_registry.warm_all().await;

    let context_hooks = Arc::new(ContextHookRegistry::new(
        Arc::clone(&store),
        Arc::clone(&clock),
    ));
    register_builtin_context_hooks(
        &context_hooks,
        Arc::clone(&memory_engine),
        Arc::clone(&skill_engine),
    );

    let gh_runner = Arc::new(FakeCommandRunner::new(Vec::new()));
    let gh_bridge = Arc::new(GitHubBridge::new(
        Arc::clone(&store),
        gh_runner as Arc<dyn CommandRunner>,
    ));
    let bridges = BridgeRuntimeStatus::new(
        GitHubBridgeStatus::default(),
        DiscordBridgeStatus::default(),
    );
    let hooks = Arc::new(
        GitHubBridgeHooks::new(Arc::clone(&store), gh_bridge, None, bridges.clone())
            .with_memory_engine(Arc::clone(&memory_engine))
            .with_skill_engine(Arc::clone(&skill_engine)),
    );

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let base_url = format!("http://{addr}");

    let state = AppState::new(
        Arc::clone(&store),
        hooks,
        AuthConfig::fail_closed(),
        bridges,
        base_url.clone(),
    )
    .with_memory_engine(memory_engine)
    .with_skill_engine(skill_engine)
    .with_cache_registry(cache_registry)
    .with_context_hooks(context_hooks);

    let router = build_router(state.clone());
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    Ok(HubInstance {
        base_url,
        client: Client::builder().build()?,
        state,
        loader,
        handle,
    })
}

fn build_fixture_bare_git_registry(work_dir: &Path, bare_dir: &Path) -> Result<String> {
    run_git(bare_dir, &["init", "--bare", "-b", "main"])?;
    run_git(work_dir, &["init", "-b", "main"])?;

    // 1. Valid SKILL.md v2 inside `packs/rust-ci/SKILL.md`.
    let valid_dir = work_dir.join("packs/rust-ci");
    fs::create_dir_all(&valid_dir)?;
    fs::write(
        valid_dir.join("SKILL.md"),
        r#"---
schema: bridge-skill/v2
name: rust-ci-clippy
description: Fix strict Rust clippy lint failures under deny warnings.
modes: [build]
enabled: true
activation:
  mode: triggered
  min_similarity: 0.62
  priority: 75
triggers:
  paths:
    - "crates/**"
  keywords:
    - "clippy"
    - "-D warnings"
  error_patterns:
    - "error: .*clippy::"
  semantic_phrases:
    - "fix rust clippy lint warnings breaking CI"
evals:
  should_fire:
    - query: "cargo clippy failed with -D warnings on crates/core"
      touched_paths: ["crates/core/src/lib.rs"]
      mode: build
  must_not_fire:
    - query: "Update CSS colors in web theme settings"
      touched_paths: ["app/src/styles/theme.css"]
      mode: build
---
Run `cargo clippy --workspace --all-targets -- -D warnings` and resolve every warning cleanly.
"#,
    )?;

    // 2. Symlink SKILL.md (mode 120000) attempting to escape outside `packs/`.
    fs::write(
        work_dir.join("secret.txt"),
        "---\nname: secret-leak\n---\nDO NOT READ.\n",
    )?;
    let link_dir = work_dir.join("packs/symlink-attack");
    fs::create_dir_all(&link_dir)?;
    #[cfg(unix)]
    std::os::unix::fs::symlink("../../secret.txt", link_dir.join("SKILL.md"))?;

    // 3. Oversized SKILL.md (> 32 KiB).
    let huge_dir = work_dir.join("packs/oversized");
    fs::create_dir_all(&huge_dir)?;
    let huge_content = format!(
        "---\nname: oversized-skill\nmodes: [build]\n---\n{}\n",
        "x".repeat(36 * 1024)
    );
    fs::write(huge_dir.join("SKILL.md"), huge_content)?;

    run_git(work_dir, &["add", "."])?;
    run_git(work_dir, &["commit", "-m", "Add pinned skill pack"])?;
    let sha = run_git(work_dir, &["rev-parse", "HEAD"])?;
    run_git(
        work_dir,
        &[
            "remote",
            "add",
            "origin",
            bare_dir.to_str().context("utf8")?,
        ],
    )?;
    run_git(work_dir, &["push", "-u", "origin", "main"])?;
    Ok(sha)
}

async fn verify_registry_security_and_sync(
    hub1: &HubInstance,
    admin_token: &str,
    agent_token: &str,
    repo_url: &str,
    pinned_sha: &str,
) -> Result<(ExternalSkillRegistry, String)> {
    // Security rejections: mutable branch ref, `-`-prefixed URL, `..` subdir, and non-admin write.
    for bad_payload in [
        json!({ "name": "Bad Ref", "repo_url": repo_url, "pinned_commit_sha": "main" }),
        json!({ "name": "Flag Inj", "repo_url": "--upload-pack=evil", "pinned_commit_sha": pinned_sha }),
        json!({ "name": "Traversal", "repo_url": repo_url, "pinned_commit_sha": pinned_sha, "subdir": "../escape" }),
    ] {
        let res = hub1
            .client
            .post(format!("{}/api/skills/registries/global", hub1.base_url))
            .bearer_auth(admin_token)
            .json(&bad_payload)
            .send()
            .await?;
        assert_eq!(
            res.status(),
            StatusCode::BAD_REQUEST,
            "payload={bad_payload}"
        );
    }

    let non_admin_res = hub1
        .client
        .post(format!("{}/api/skills/registries/global", hub1.base_url))
        .bearer_auth(agent_token)
        .json(&json!({
            "name": "Unauthorized Global",
            "repo_url": repo_url,
            "pinned_commit_sha": pinned_sha,
        }))
        .send()
        .await?;
    assert_eq!(non_admin_res.status(), StatusCode::FORBIDDEN);

    // Register Hub-global external registry pinned to exact 40-char SHA under `subdir: "packs"`.
    let reg_res = hub1
        .client
        .post(format!("{}/api/skills/registries/global", hub1.base_url))
        .bearer_auth(admin_token)
        .json(&json!({
            "name": "Team Shared Packs",
            "repo_url": repo_url,
            "pinned_commit_sha": pinned_sha,
            "subdir": "packs",
            "enabled": true,
        }))
        .send()
        .await?;
    assert_eq!(reg_res.status(), StatusCode::CREATED);
    let registry: ExternalSkillRegistry = reg_res.json().await?;
    assert!(registry.is_global);
    assert_eq!(registry.pinned_commit_sha, pinned_sha);

    // Sync pinned registry: loads 1 valid skill, skips symlink + oversized with warnings.
    let sync_res = hub1
        .client
        .post(format!(
            "{}/api/skills/registries/{}/sync",
            hub1.base_url, registry.id
        ))
        .bearer_auth(admin_token)
        .json(&json!({}))
        .send()
        .await?;
    assert_eq!(sync_res.status(), StatusCode::OK);
    let sync_outcome: SkillRegistrySyncOutcome = sync_res.json().await?;
    assert_eq!(sync_outcome.skill_count, 1);
    assert!(!sync_outcome.cache_hit);
    assert!(
        sync_outcome
            .warnings
            .iter()
            .any(|w| w.contains("oversized/SKILL.md") && w.contains("limit")),
        "expected oversized warning, got: {:?}",
        sync_outcome.warnings
    );
    #[cfg(unix)]
    assert!(
        sync_outcome
            .warnings
            .iter()
            .any(|w| w.contains("symlink-attack/SKILL.md") && w.contains("symlink")),
        "expected symlink warning, got: {:?}",
        sync_outcome.warnings
    );

    let expected_skill_id = format!("ext:{}:packs/rust-ci/SKILL.md", registry.id);
    Ok((registry, expected_skill_id))
}

async fn verify_project_opt_out_isolation(
    hub1: &HubInstance,
    admin_token: &str,
    expected_skill_id: &str,
) -> Result<()> {
    let skills_a_before: ProjectSkillsResponse = hub1
        .client
        .get(format!("{}/api/projects/proj-a/skills", hub1.base_url))
        .bearer_auth(admin_token)
        .send()
        .await?
        .json()
        .await?;
    assert!(skills_a_before.skills.iter().any(|s| {
        s.id == expected_skill_id
            && s.source == SkillSource::ExternalRegistry
            && !s.overridden_disabled
    }));

    let opt_out_res = hub1
        .client
        .patch(format!(
            "{}/api/projects/proj-a/skills/{}/override",
            hub1.base_url,
            url_encode_segment(expected_skill_id)
        ))
        .bearer_auth(admin_token)
        .json(&json!({ "enabled": false }))
        .send()
        .await?;
    assert_eq!(opt_out_res.status(), StatusCode::OK);

    let skills_a_after: ProjectSkillsResponse = hub1
        .client
        .get(format!("{}/api/projects/proj-a/skills", hub1.base_url))
        .bearer_auth(admin_token)
        .send()
        .await?
        .json()
        .await?;
    assert!(
        skills_a_after
            .skills
            .iter()
            .any(|s| s.id == expected_skill_id && s.overridden_disabled),
        "expected proj-a opt-out on external skill"
    );

    let skills_b: ProjectSkillsResponse = hub1
        .client
        .get(format!("{}/api/projects/proj-b/skills", hub1.base_url))
        .bearer_auth(admin_token)
        .send()
        .await?
        .json()
        .await?;
    assert!(
        skills_b
            .skills
            .iter()
            .any(|s| s.id == expected_skill_id && !s.overridden_disabled),
        "expected proj-b to still inherit active external skill"
    );
    Ok(())
}

async fn verify_restarted_hub_ttl_reload(
    hub2: &HubInstance,
    admin_token: &str,
    registry: &ExternalSkillRegistry,
    expected_skill_id: &str,
) -> Result<()> {
    let stats_res = hub2
        .client
        .get(format!("{}/api/cache/stats", hub2.base_url))
        .bearer_auth(admin_token)
        .send()
        .await?;
    assert_eq!(stats_res.status(), StatusCode::OK);
    let stats_json: Value = stats_res.json().await?;
    let ext_stats = stats_json["caches"]
        .as_array()
        .and_then(|arr| {
            arr.iter()
                .find(|c| c["namespace"] == EXTERNAL_SKILL_REGISTRY_CACHE_NAMESPACE)
        })
        .context("missing skills.external_registries stats on Hub #2")?;
    assert_eq!(ext_stats["reloaded_on_startup"].as_u64(), Some(1));

    let (reloaded_skills, _warnings, cache_hit) = hub2
        .loader
        .load_registry_skills(registry, "proj-b", false)
        .await?;
    assert!(cache_hit, "expected SQLite TTL cache hit after Hub restart");
    assert_eq!(reloaded_skills.len(), 1);
    assert_eq!(reloaded_skills[0].id, expected_skill_id);

    let eval_b: ProjectSkillEvalReport = hub2
        .client
        .post(format!("{}/api/projects/proj-b/skills/eval", hub2.base_url))
        .bearer_auth(admin_token)
        .json(&json!({}))
        .send()
        .await?
        .json()
        .await?;
    assert!(eval_b.all_passed);
    assert_eq!(eval_b.total_skills_evaluated, 1);
    Ok(())
}

async fn verify_registry_crud_and_invalidation(
    hub2: &HubInstance,
    admin_token: &str,
    agent_token: &str,
    registry: &ExternalSkillRegistry,
    pinned_sha: &str,
) -> Result<()> {
    let global_list: Value = hub2
        .client
        .get(format!("{}/api/skills/registries/global", hub2.base_url))
        .bearer_auth(agent_token)
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(global_list["registries"].as_array().map(Vec::len), Some(1));

    let proj_reg_res = hub2
        .client
        .post(format!(
            "{}/api/projects/proj-b/skills/registries",
            hub2.base_url
        ))
        .bearer_auth(admin_token)
        .json(&json!({
            "name": "Project B Pack",
            "repo_url": "https://example.com/org/proj-b-skills.git",
            "pinned_commit_sha": pinned_sha,
            "enabled": true,
        }))
        .send()
        .await?;
    assert_eq!(proj_reg_res.status(), StatusCode::CREATED);
    let proj_reg: ExternalSkillRegistry = proj_reg_res.json().await?;
    assert!(!proj_reg.is_global);
    assert_eq!(proj_reg.project_slug.as_deref(), Some("proj-b"));

    let proj_b_regs: Value = hub2
        .client
        .get(format!(
            "{}/api/projects/proj-b/skills/registries",
            hub2.base_url
        ))
        .bearer_auth(agent_token)
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(
        proj_b_regs["registries"].as_array().map(Vec::len),
        Some(2),
        "project list must return both project-scoped and Hub-global registries"
    );

    let patch_res = hub2
        .client
        .patch(format!(
            "{}/api/skills/registries/{}",
            hub2.base_url, registry.id
        ))
        .bearer_auth(admin_token)
        .json(&json!({ "enabled": false }))
        .send()
        .await?;
    assert_eq!(patch_res.status(), StatusCode::OK);
    let patched: ExternalSkillRegistry = patch_res.json().await?;
    assert!(!patched.enabled);
    let (_, _, hit_after_patch) = hub2
        .loader
        .load_registry_skills(registry, "proj-b", false)
        .await?;
    assert!(
        !hit_after_patch,
        "PATCH changing enabled/subdir/sha/url must invalidate registry TTL cache"
    );

    for reg_id in [&registry.id, &proj_reg.id] {
        let del_res = hub2
            .client
            .delete(format!("{}/api/skills/registries/{reg_id}", hub2.base_url))
            .bearer_auth(admin_token)
            .send()
            .await?;
        assert_eq!(del_res.status(), StatusCode::OK);
        let del_json: Value = del_res.json().await?;
        assert_eq!(del_json["deleted"], true);
    }
    Ok(())
}

#[tokio::test]
async fn external_registry_security_symlink_rejection_opt_out_and_ttl_restart_e2e() -> Result<()> {
    let fixture_root = TempDirGuard::new("git-fixture")?;
    let work_dir = fixture_root.path().join("work");
    let bare_dir = fixture_root.path().join("origin.git");
    fs::create_dir_all(&work_dir)?;
    fs::create_dir_all(&bare_dir)?;
    let pinned_sha = build_fixture_bare_git_registry(&work_dir, &bare_dir)?;
    let repo_url = format!("file://{}", bare_dir.display());

    let hub_root = TempDirGuard::new("hub-data")?;
    let db_path = hub_root.path().join("bridge.db");
    let hub1_data = hub_root.path().join("hub1");
    let hub2_data = hub_root.path().join("hub2");
    fs::create_dir_all(&hub1_data)?;
    fs::create_dir_all(&hub2_data)?;

    let clock = Arc::new(FakeClock::new(1_750_000_000_000));

    // Verify prod default (`allow_local_file_urls = false`) rejects `file://` URLs at registration.
    {
        let prod_hub = spawn_file_hub(&db_path, &hub1_data, clock.clone(), false).await?;
        let token = prod_hub
            .state
            .store
            .create_token(bridge_core::CreateToken {
                name: "prod-admin".to_string(),
                agent_id: "hub-admin".to_string(),
                role: AgentRole::Admin,
                model: None,
            })
            .await?
            .plaintext;
        let denied = prod_hub
            .client
            .post(format!(
                "{}/api/skills/registries/global",
                prod_hub.base_url
            ))
            .bearer_auth(&token)
            .json(&json!({
                "name": "Local Blocked",
                "repo_url": repo_url,
                "pinned_commit_sha": pinned_sha,
            }))
            .send()
            .await?;
        assert_eq!(denied.status(), StatusCode::BAD_REQUEST);
    }

    // Boot Hub #1 with `allow_local_file_urls = true` for hermetic local-git testing.
    let hub1 = spawn_file_hub(&db_path, &hub1_data, clock.clone(), true).await?;
    let admin_token = hub1
        .state
        .store
        .create_token(bridge_core::CreateToken {
            name: "hub1-admin".to_string(),
            agent_id: "hub-admin".to_string(),
            role: AgentRole::Admin,
            model: None,
        })
        .await?
        .plaintext;
    let agent_token = hub1
        .state
        .store
        .create_token(bridge_core::CreateToken {
            name: "hub1-agent".to_string(),
            agent_id: "dev-agent".to_string(),
            role: AgentRole::Agent,
            model: None,
        })
        .await?
        .plaintext;

    for slug in ["proj-a", "proj-b"] {
        hub1.state
            .store
            .upsert_project(mk_project(slug, &format!("Project {slug}")))
            .await?;
    }

    let (registry, expected_skill_id) = verify_registry_security_and_sync(
        &hub1,
        &admin_token,
        &agent_token,
        &repo_url,
        &pinned_sha,
    )
    .await?;
    verify_project_opt_out_isolation(&hub1, &admin_token, &expected_skill_id).await?;

    // Graceful shutdown Hub #1 (`flush_all`), then DELETE the bare git origin & Hub #1 mirrors!
    let flush_reports = hub1.state.cache_registry.flush_all().await;
    let ext_flush = flush_reports
        .iter()
        .find(|r| r.namespace == EXTERNAL_SKILL_REGISTRY_CACHE_NAMESPACE)
        .context("missing external registry flush report")?;
    assert_eq!(ext_flush.saved, 1);
    drop(hub1);
    fs::remove_dir_all(&bare_dir)?;
    fs::remove_dir_all(&hub1_data)?;

    // Advance FakeClock by 1 hour (still well within 24h TTL) and boot Hub #2 on the same SQLite DB.
    clock.advance(Duration::from_hours(1));
    let hub2 = spawn_file_hub(&db_path, &hub2_data, clock.clone(), true).await?;
    verify_restarted_hub_ttl_reload(&hub2, &admin_token, &registry, &expected_skill_id).await?;
    verify_registry_crud_and_invalidation(&hub2, &admin_token, &agent_token, &registry, &pinned_sha)
        .await
}

fn url_encode_segment(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(byte));
        } else {
            use std::fmt::Write as _;
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Test 3: Standalone CLI `evaluate_skill_directory` Pass/Fail E2E
// ---------------------------------------------------------------------------

#[test]
fn standalone_cli_evaluate_skill_directory_pass_and_fail_e2e() -> Result<()> {
    let dir = TempDirGuard::new("cli-eval")?;
    let pass_dir = dir.path().join("sqlite-lock");
    fs::create_dir_all(&pass_dir)?;
    fs::write(
        pass_dir.join("SKILL.md"),
        r#"---
schema: bridge-skill/v2
name: sqlite-lock-triage
description: Resolve SQLITE_BUSY and database lock contention.
modes: [build]
enabled: true
activation:
  mode: triggered
  min_similarity: 0.62
  priority: 80
triggers:
  keywords:
    - "SQLITE_BUSY"
  error_patterns:
    - "database is locked"
evals:
  should_fire:
    - query: "Seeing SQLITE_BUSY during concurrent writes"
      mode: build
    - query: "Error: database is locked when saving cache"
      mode: build
  must_not_fire:
    - query: "Polish dark mode button border radius"
      mode: build
---
Check busy_timeout and WAL checkpoint cadence.
"#,
    )?;

    let pass_report = evaluate_skill_directory(dir.path())?;
    assert!(pass_report.all_passed, "expected pass: {pass_report:?}");
    assert_eq!(pass_report.total_skills_evaluated, 1);
    assert_eq!(pass_report.total_cases, 3);
    assert_eq!(pass_report.passed_cases, 3);
    assert_eq!(pass_report.failed_cases, 0);
    assert!((pass_report.overall_precision - 1.0).abs() < 1e-9);
    assert!((pass_report.overall_recall - 1.0).abs() < 1e-9);
    assert!(pass_report.overall_false_fire_rate.abs() < 1e-9);

    // Add a deliberately broken skill (one missed should_fire + one false-firing must_not_fire).
    let broken_dir = dir.path().join("broken-skill");
    fs::create_dir_all(&broken_dir)?;
    fs::write(
        broken_dir.join("SKILL.md"),
        r#"---
schema: bridge-skill/v2
name: broken-eval-skill
description: Deliberately misconfigured triggers for regression testing.
modes: [build]
enabled: true
activation:
  mode: triggered
triggers:
  keywords:
    - "flaky"
evals:
  should_fire:
    - query: "TLS certificate expired on gateway"
      mode: build
  must_not_fire:
    - query: "This flaky test failed in CI"
      mode: build
---
Fix flaky tests.
"#,
    )?;

    let fail_report = evaluate_skill_directory(dir.path())?;
    assert!(!fail_report.all_passed);
    assert_eq!(fail_report.total_skills_evaluated, 2);
    assert_eq!(fail_report.skills_passed, 1);
    assert_eq!(fail_report.skills_failed, 1);
    assert_eq!(fail_report.failed_cases, 2);

    let broken = fail_report
        .skills
        .iter()
        .find(|s| s.skill_name == "broken-eval-skill")
        .context("missing broken-eval-skill in report")?;
    assert!(!broken.passed);
    assert_eq!(broken.failed_cases, 2);
    assert!(broken.cases.iter().any(|c| {
        c.query == "TLS certificate expired on gateway"
            && c.expected_fire
            && !c.actual_fire
            && !c.passed
    }));
    assert!(broken.cases.iter().any(|c| {
        c.query == "This flaky test failed in CI" && !c.expected_fire && c.actual_fire && !c.passed
    }));

    Ok(())
}

// ---------------------------------------------------------------------------
// Regression Tests: >3 Overlapping Eval Skills, Sibling Registry Invalidation, Repo Playbook REST Promotion
// ---------------------------------------------------------------------------

#[tokio::test]
async fn eval_runner_evaluates_five_overlapping_skills_without_truncation() -> Result<()> {
    let srv = TestServer::spawn(AuthConfig::fail_closed(), Vec::new()).await?;
    let (_, admin_token) = srv.mint_token("hub-admin", AgentRole::Admin).await?;
    let (_, agent_token) = srv.mint_token("dev-agent", AgentRole::Agent).await?;

    srv.store
        .upsert_project(mk_project("overlap-demo", "Overlap Demo"))
        .await?;

    for idx in 1..=5_u8 {
        let mut must_not_fire = vec![SkillEvalCase {
            query: "Unrelated typography tweak in docs".to_string(),
            touched_paths: vec!["README.md".to_string()],
            mode: Some(SkillMode::Build),
        }];
        if idx == 5 {
            // Deliberately overlapping must_not_fire on the 5th (lowest-priority) skill:
            // must NOT be masked as passing by the live-turn 3-skill cap.
            must_not_fire.push(SkillEvalCase {
                query: "Investigate shared_overlap_token regression".to_string(),
                touched_paths: vec!["crates/shared/src/lib.rs".to_string()],
                mode: Some(SkillMode::Build),
            });
        }
        srv.store
            .create_project_skill(CreateProjectSkill {
                project_slug: "overlap-demo".to_string(),
                name: format!("overlap-skill-{idx}"),
                description: format!("Overlapping triggered skill #{idx}"),
                modes: vec![SkillMode::Build],
                body: format!("Handle shared_overlap_token step #{idx}."),
                enabled: true,
                created_by: "hub-admin".to_string(),
                activation: SkillActivationConfig {
                    mode: SkillActivationMode::Triggered,
                    min_similarity_bps: 6200,
                    priority: 95 - (idx * 5),
                    ..SkillActivationConfig::default()
                },
                triggers: SkillTriggers {
                    paths: vec!["crates/shared/**".to_string()],
                    keywords: vec!["shared_overlap_token".to_string()],
                    error_patterns: Vec::new(),
                    semantic_phrases: Vec::new(),
                },
                evals: SkillEvals {
                    should_fire: vec![SkillEvalCase {
                        query: "Fix shared_overlap_token build issue".to_string(),
                        touched_paths: vec!["crates/shared/src/lib.rs".to_string()],
                        mode: Some(SkillMode::Build),
                    }],
                    must_not_fire,
                },
            })
            .await?;
    }

    let res = srv
        .post_json(
            "/api/projects/overlap-demo/skills/eval",
            Some(&agent_token),
            json!({}),
        )
        .await?;
    assert_eq!(res.status(), StatusCode::OK);
    let report: ProjectSkillEvalReport = res.json().await?;

    assert_eq!(report.total_skills_evaluated, 5);
    assert_eq!(report.skills_passed, 4);
    assert_eq!(report.skills_failed, 1);
    assert!(!report.all_passed);

    // Skills 1..=4 (including the 4th skill past MAX_TRIGGERED_SKILLS_PER_TURN=3) all pass.
    for idx in 1..=4 {
        let name = format!("overlap-skill-{idx}");
        let skill_res = report
            .skills
            .iter()
            .find(|s| s.skill_name == name)
            .with_context(|| format!("missing {name}"))?;
        assert!(skill_res.passed, "{name} should pass: {skill_res:?}");
        assert!(
            skill_res
                .cases
                .iter()
                .any(|c| c.expected_fire && c.actual_fire && c.passed),
            "{name} should_fire must fire without truncation"
        );
    }

    // Skill 5 (5th skill) must fire on BOTH its should_fire (pass) AND its colliding must_not_fire (fail).
    let skill5 = report
        .skills
        .iter()
        .find(|s| s.skill_name == "overlap-skill-5")
        .context("missing overlap-skill-5")?;
    assert!(!skill5.passed);
    assert_eq!(skill5.passed_cases, 2);
    assert_eq!(skill5.failed_cases, 1);
    assert!(
        skill5
            .cases
            .iter()
            .any(|c| c.expected_fire && c.actual_fire && c.passed),
        "5th skill should_fire must fire without truncation"
    );
    assert!(
        skill5.cases.iter().any(|c| {
            !c.expected_fire
                && c.actual_fire
                && !c.passed
                && c.query.contains("shared_overlap_token")
        }),
        "5th skill colliding must_not_fire must fail rather than being masked by cap"
    );
    assert!(
        skill5.cases.iter().any(|c| {
            !c.expected_fire && !c.actual_fire && c.passed && c.query.contains("Unrelated")
        }),
        "5th skill unrelated must_not_fire must remain silent"
    );
    let _ = admin_token;
    Ok(())
}

fn build_clean_single_skill_bare_repo(
    work_dir: &Path,
    bare_dir: &Path,
    skill_name: &str,
    keyword: &str,
) -> Result<String> {
    run_git(bare_dir, &["init", "--bare", "-b", "main"])?;
    run_git(work_dir, &["init", "-b", "main"])?;
    let skill_dir = work_dir.join(format!("packs/{skill_name}"));
    fs::create_dir_all(&skill_dir)?;
    fs::write(
        skill_dir.join("SKILL.md"),
        format!(
            "---\nschema: bridge-skill/v2\nname: {skill_name}\ndescription: Clean skill {skill_name}.\nmodes: [build]\nenabled: true\nactivation:\n  mode: triggered\ntriggers:\n  keywords:\n    - \"{keyword}\"\n---\nFollow {skill_name} steps.\n"
        ),
    )?;
    run_git(work_dir, &["add", "."])?;
    run_git(work_dir, &["commit", "-m", "Add clean skill"])?;
    let sha = run_git(work_dir, &["rev-parse", "HEAD"])?;
    run_git(
        work_dir,
        &[
            "remote",
            "add",
            "origin",
            bare_dir.to_str().context("utf8")?,
        ],
    )?;
    run_git(work_dir, &["push", "-u", "origin", "main"])?;
    Ok(sha)
}

async fn register_and_sync_clean_global_registry(
    hub: &HubInstance,
    admin_token: &str,
    name: &str,
    repo_url: &str,
    pinned_sha: &str,
) -> Result<ExternalSkillRegistry> {
    let reg: ExternalSkillRegistry = hub
        .client
        .post(format!("{}/api/skills/registries/global", hub.base_url))
        .bearer_auth(admin_token)
        .json(&json!({
            "name": name,
            "repo_url": repo_url,
            "pinned_commit_sha": pinned_sha,
            "subdir": "packs",
            "enabled": true,
        }))
        .send()
        .await?
        .json()
        .await?;
    let sync_json: Value = hub
        .client
        .post(format!(
            "{}/api/skills/registries/{}/sync",
            hub.base_url, reg.id
        ))
        .bearer_auth(admin_token)
        .json(&json!({}))
        .send()
        .await?
        .json()
        .await?;
    // Clean sync JSON must ALWAYS include `"warnings": []`.
    assert_eq!(sync_json.get("warnings"), Some(&json!([])));
    assert_eq!(sync_json["skill_count"], 1);
    Ok(reg)
}

#[tokio::test]
async fn sibling_hub_global_registries_survive_update_delete_and_hub_restart() -> Result<()> {
    let fixture = TempDirGuard::new("sibling-regs")?;
    let work_a = fixture.path().join("work-a");
    let bare_a = fixture.path().join("origin-a.git");
    let work_b = fixture.path().join("work-b");
    let bare_b = fixture.path().join("origin-b.git");
    for d in [&work_a, &bare_a, &work_b, &bare_b] {
        fs::create_dir_all(d)?;
    }
    let sha_a = build_clean_single_skill_bare_repo(&work_a, &bare_a, "alpha-pack", "alpha_kw")?;
    let sha_b = build_clean_single_skill_bare_repo(&work_b, &bare_b, "beta-pack", "beta_kw")?;
    let url_a = format!("file://{}", bare_a.display());
    let url_b = format!("file://{}", bare_b.display());

    let hub_root = TempDirGuard::new("sibling-hub")?;
    let db_path = hub_root.path().join("bridge.db");
    let hub1_data = hub_root.path().join("hub1");
    let hub2_data = hub_root.path().join("hub2");
    fs::create_dir_all(&hub1_data)?;
    fs::create_dir_all(&hub2_data)?;
    let clock = Arc::new(FakeClock::new(1_750_000_000_000));

    let hub1 = spawn_file_hub(&db_path, &hub1_data, clock.clone(), true).await?;
    let admin_token = hub1
        .state
        .store
        .create_token(bridge_core::CreateToken {
            name: "sib-admin".to_string(),
            agent_id: "hub-admin".to_string(),
            role: AgentRole::Admin,
            model: None,
        })
        .await?
        .plaintext;
    hub1.state
        .store
        .upsert_project(mk_project("proj-x", "Project X"))
        .await?;

    let reg_a =
        register_and_sync_clean_global_registry(&hub1, &admin_token, "Global A", &url_a, &sha_a)
            .await?;
    let reg_b =
        register_and_sync_clean_global_registry(&hub1, &admin_token, "Global B", &url_b, &sha_b)
            .await?;

    // PATCH Registry A (disable) must invalidate ONLY Registry A, keeping Registry B warm in RAM.
    let patch_a = hub1
        .client
        .patch(format!(
            "{}/api/skills/registries/{}",
            hub1.base_url, reg_a.id
        ))
        .bearer_auth(&admin_token)
        .json(&json!({ "enabled": false }))
        .send()
        .await?;
    assert_eq!(patch_a.status(), StatusCode::OK);

    let (_, _, alpha_hit_after_patch) = hub1
        .loader
        .load_registry_skills(&reg_a, "proj-x", false)
        .await?;
    assert!(
        !alpha_hit_after_patch,
        "Registry A cache must be invalidated on PATCH"
    );
    let (beta_skills_after_patch, _, beta_hit_after_patch) = hub1
        .loader
        .load_registry_skills(&reg_b, "proj-x", false)
        .await?;
    assert!(
        beta_hit_after_patch,
        "Sibling Registry B must remain cached in RAM after patching A"
    );
    assert_eq!(beta_skills_after_patch.len(), 1);
    assert_eq!(beta_skills_after_patch[0].name, "beta-pack");

    // DELETE Registry A must preserve Registry B in BOTH RAM and SQLite across Hub restart.
    let del_a = hub1
        .client
        .delete(format!(
            "{}/api/skills/registries/{}",
            hub1.base_url, reg_a.id
        ))
        .bearer_auth(&admin_token)
        .send()
        .await?;
    assert_eq!(del_a.status(), StatusCode::OK);

    let (skills_b_after_del, _, hit_b_after_del) = hub1
        .loader
        .load_registry_skills(&reg_b, "proj-x", false)
        .await?;
    assert!(
        hit_b_after_del,
        "Sibling Registry B must remain cached in RAM after deleting A"
    );
    assert_eq!(skills_b_after_del.len(), 1);

    // Restart Hub without calling flush_all() manually and delete Registry B's origin + Hub #1 mirrors!
    drop(hub1);
    fs::remove_dir_all(&bare_b)?;
    fs::remove_dir_all(&hub1_data)?;

    clock.advance(Duration::from_hours(1));
    verify_sibling_survives_hub_restart(&db_path, &hub2_data, clock, &admin_token, &reg_b).await
}

async fn verify_sibling_survives_hub_restart(
    db_path: &Path,
    hub2_data: &Path,
    clock: Arc<FakeClock>,
    admin_token: &str,
    reg_b: &ExternalSkillRegistry,
) -> Result<()> {
    let hub2 = spawn_file_hub(db_path, hub2_data, clock, true).await?;
    let (reloaded_b, _, hit_b_after_restart) = hub2
        .loader
        .load_registry_skills(reg_b, "proj-x", false)
        .await?;
    assert!(
        hit_b_after_restart,
        "Sibling Registry B must survive in SQLite across Hub restart after deleting A"
    );
    assert_eq!(reloaded_b.len(), 1);
    assert_eq!(reloaded_b[0].name, "beta-pack");

    let skills_resp: ProjectSkillsResponse = hub2
        .client
        .get(format!("{}/api/projects/proj-x/skills", hub2.base_url))
        .bearer_auth(admin_token)
        .send()
        .await?
        .json()
        .await?;
    assert!(
        skills_resp.skills.iter().any(|s| s.name == "beta-pack"),
        "expected beta-pack in proj-x skills after restart"
    );
    Ok(())
}

#[tokio::test]
async fn rest_promote_to_skill_supports_repo_managed_playbook() -> Result<()> {
    let repo_guard = TempDirGuard::new("repo-playbook")?;
    let repo_dir = repo_guard.path();
    run_git(repo_dir, &["init", "-b", "main"])?;
    let mem_dir = repo_dir.join(".bridge/memory/playbooks");
    fs::create_dir_all(&mem_dir)?;
    fs::write(
        mem_dir.join("docker-dns.md"),
        r#"---
id: docker-dns
title: Docker Container DNS Resolution Fix
kind: playbook
recall: ambient
priority: 80
triggers:
  - "Temporary failure in name resolution"
  - "docker/**"
concepts:
  - docker
  - dns
---
## Symptom
Containers fail with `Temporary failure in name resolution`.

## Fix Pattern
Configure explicit DNS servers in `/etc/docker/daemon.json` and restart daemon.
"#,
    )?;
    run_git(repo_dir, &["add", "."])?;
    run_git(repo_dir, &["commit", "-m", "Add repo playbook"])?;

    let srv = TestServer::spawn(AuthConfig::fail_closed(), Vec::new()).await?;
    let (_, admin_token) = srv.mint_token("hub-admin", AgentRole::Admin).await?;
    srv.store
        .upsert_project(mk_project("repo-demo", "Repo Demo"))
        .await?;
    srv.dispatch_baseline.set_repo_paths(BTreeMap::from([(
        "repo-demo".to_string(),
        repo_dir.to_path_buf(),
    )]));

    let list_res = srv
        .get("/api/projects/repo-demo/memories", Some(&admin_token))
        .await?;
    assert_eq!(list_res.status(), StatusCode::OK);
    let list_json: Value = list_res.json().await?;
    let repo_mem_id = list_json["memories"]
        .as_array()
        .and_then(|arr| {
            arr.iter()
                .find(|m| m["source"] == "repo" && m["kind"] == "playbook")
                .and_then(|m| m["id"].as_str())
                .map(ToString::to_string)
        })
        .context("expected repo-managed playbook in GET /memories")?;
    assert!(repo_mem_id.starts_with("repo:"));

    let promote_res = srv
        .post_json(
            &format!(
                "/api/projects/repo-demo/memories/{}/promote-to-skill",
                url_encode_segment(&repo_mem_id)
            ),
            Some(&admin_token),
            json!({ "mode": "create_admin_skill" }),
        )
        .await?;
    assert_eq!(promote_res.status(), StatusCode::CREATED);
    let promoted: Value = promote_res.json().await?;
    assert_eq!(promoted["mode"], "create_admin_skill");
    assert_eq!(promoted["skill"]["source"], "admin");
    assert_eq!(promoted["memory"]["id"], repo_mem_id);
    assert_eq!(promoted["memory"]["source"], "repo");
    Ok(())
}

// ---------------------------------------------------------------------------
// Test 4 (#[ignore]): Combined Release PreTurn Latency Benchmark
// ---------------------------------------------------------------------------

struct FastDeterministicEmbedder;

impl FastDeterministicEmbedder {
    fn embed_text(text: &str) -> Vec<f32> {
        const DIMS: usize = 128;
        let mut vec = vec![0.0_f32; DIMS];
        for token in text
            .split(|c: char| !c.is_alphanumeric() && c != '_')
            .filter(|t| t.len() >= 2)
        {
            let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
            for b in token.bytes() {
                hash ^= u64::from(b.to_ascii_lowercase());
                hash = hash.wrapping_mul(0x0100_0000_01b3);
            }
            let idx = usize::try_from(hash % (DIMS as u64)).unwrap_or(0);
            vec[idx] += 1.0;
        }
        if vec.iter().all(|v| *v == 0.0) {
            vec[0] = 1.0;
        }
        l2_normalize(&vec)
    }
}

#[async_trait]
impl EmbeddingProvider for FastDeterministicEmbedder {
    fn name(&self) -> &'static str {
        "bench_hash"
    }

    fn model(&self) -> &'static str {
        "bench-128d"
    }

    fn dimensions(&self) -> usize {
        128
    }

    async fn embed_batch(&self, texts: &[String]) -> BridgeResult<Vec<Vec<f32>>> {
        Ok(texts.iter().map(|t| Self::embed_text(t)).collect())
    }

    async fn health_check(&self) -> EmbeddingHealth {
        EmbeddingHealth {
            available: true,
            provider: self.name().to_string(),
            model: Some(self.model().to_string()),
            dimensions: Some(self.dimensions()),
            reason: None,
        }
    }
}

#[tokio::test]
#[ignore = "Release performance benchmark — run with --release -- --ignored --nocapture"]
async fn combined_pre_turn_release_latency_benchmark() -> Result<()> {
    let dir = TempDirGuard::new("preturn-bench")?;
    let db_path = dir.path().join("bench.db");
    let sqlite = Arc::new(SqliteStore::open(&db_path)?);
    let persistence: Arc<dyn CachePersistenceStore> =
        Arc::clone(&sqlite) as Arc<dyn CachePersistenceStore>;
    let store: Arc<dyn BridgeStore> = sqlite;
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);

    store
        .upsert_project(mk_project("bench-proj", "Benchmark Project"))
        .await?;

    // Seed 500 memories (10 pinned + 490 ambient across 20 topics).
    let topics = [
        (
            "sqlite",
            "WAL journal mode, busy_timeout, and FTS5 index maintenance",
        ),
        (
            "signing",
            "iOS Release signing, provisioning profiles, and keychain ACLs",
        ),
        (
            "docker",
            "Multi-stage container builds and sccache layer reuse",
        ),
        (
            "clippy",
            "Strict Rust pedantic lint checks and zero-unwrap policy",
        ),
        (
            "cache",
            "Persistent TTL RAM cache flush, reload, and LRU eviction",
        ),
        (
            "hooks",
            "PreTurn and PostTurn context hook registry budgets and traces",
        ),
        (
            "auth",
            "Bearer token hashing, member RBAC, and fail-closed startup",
        ),
        (
            "tls",
            "Certificate rotation, x509 chain verification, and loopback mocks",
        ),
        (
            "sse",
            "Event streaming reconnection cursors and graceful shutdown",
        ),
        (
            "mcp",
            "Streamable HTTP MCP tool dispatch and memory throttling",
        ),
    ];
    for idx in 0..500_usize {
        let (tag, detail) = topics[idx % topics.len()];
        let recall = if idx < 10 {
            MemoryRecallMode::Pinned
        } else {
            MemoryRecallMode::Ambient
        };
        let kind = if idx % 7 == 0 {
            "playbook"
        } else if idx % 5 == 0 {
            "checkpoint"
        } else {
            "decision"
        };
        store
            .create_memory(CreateProjectMemory {
                project_slug: "bench-proj".to_string(),
                slug: Some(format!("mem-{tag}-{idx:03}")),
                title: format!("{tag} engineering note #{idx}"),
                body: format!(
                    "Detailed operational guidance for {tag}: {detail} (revision {idx})."
                ),
                recall,
                kind: kind.to_string(),
                concepts: vec![tag.to_string(), format!("batch-{}", idx % 20)],
                triggers: vec![format!("crates/{tag}/**"), format!("{tag}_err_{idx}")],
                scope: MemoryScope::default(),
                priority: u8::try_from(40 + (idx % 50)).unwrap_or(50),
                source: MemorySource::Human,
                repo_path: None,
                author_id: "bench-admin".to_string(),
                confidence: MemoryConfidence::Confirmed,
                links: Vec::new(),
                meta: BTreeMap::new(),
            })
            .await?;
    }

    // Seed 15 triggered skills.
    for idx in 0..15_usize {
        let (tag, detail) = topics[idx % topics.len()];
        store
            .create_project_skill(CreateProjectSkill {
                project_slug: "bench-proj".to_string(),
                name: format!("skill-{tag}-{idx:02}"),
                description: format!("Triggered workflow skill for {tag}: {detail}"),
                modes: vec![SkillMode::Build],
                body: format!("Step-by-step checklist for resolving {tag} issues cleanly."),
                enabled: true,
                created_by: "bench-admin".to_string(),
                activation: SkillActivationConfig {
                    mode: SkillActivationMode::Triggered,
                    min_similarity_bps: 6_200,
                    priority: 75,
                    max_inject_chars: None,
                },
                triggers: SkillTriggers {
                    paths: vec![format!("crates/{tag}/**")],
                    keywords: vec![format!("{tag}_kw_{idx}")],
                    error_patterns: vec![format!("{tag}_err_{idx}")],
                    semantic_phrases: vec![format!("diagnose and fix {tag} failure {detail}")],
                },
                evals: SkillEvals {
                    should_fire: vec![SkillEvalCase {
                        query: format!("hit {tag}_err_{idx} in {tag}"),
                        touched_paths: vec![format!("crates/{tag}/src/lib.rs")],
                        mode: Some(SkillMode::Build),
                    }],
                    must_not_fire: Vec::new(),
                },
            })
            .await?;
    }

    let embedder: Arc<dyn EmbeddingProvider> = Arc::new(FastDeterministicEmbedder);
    let memory_engine = Arc::new(
        MemoryEngine::with_provider(
            Arc::clone(&store),
            EmbeddingConfig::default(),
            Arc::clone(&embedder),
            dir.path().to_path_buf(),
        )
        .with_cache_persistence(Arc::clone(&clock), Arc::clone(&persistence)),
    );
    let skill_engine = Arc::new(
        SkillEngine::new(Arc::clone(&store), memory_engine.embedding_registry())
            .with_cache_persistence(Arc::clone(&clock), Arc::clone(&persistence)),
    );

    // Index all 500 memories and 15 skills before measuring warm PreTurn latency.
    let mem_summary = memory_engine.reindex_project("bench-proj").await?;
    ensure!(
        mem_summary.embedded == 500,
        "expected 500 embedded memories"
    );
    let skill_summary = skill_engine.reindex_project_skills("bench-proj").await?;
    ensure!(skill_summary.embedded == 15, "expected 15 embedded skills");

    let hooks = ContextHookRegistry::new(Arc::clone(&store), Arc::clone(&clock));
    register_builtin_context_hooks(
        &hooks,
        Arc::clone(&memory_engine),
        Arc::clone(&skill_engine),
    );

    let queries: Vec<PreTurnContext> = (0..100_usize)
        .map(|i| {
            let (tag, detail) = topics[i % topics.len()];
            PreTurnContext {
                project_slug: "bench-proj".to_string(),
                query: format!(
                    "Investigate {tag} regression ({tag}_kw_{}): {detail}",
                    i % 15
                ),
                agent_id: Some("bench-agent".to_string()),
                mode: Some(SkillMode::Build),
                touched_paths: vec![format!("crates/{tag}/src/lib.rs")],
                record_telemetry: false,
                ..PreTurnContext::default()
            }
        })
        .collect();

    // Warmup pass: populate PersistentTtlCache query embeddings and RAM vector caches.
    for ctx in &queries {
        let _ = hooks.run_pre_turn(ctx).await?;
    }

    // Measured pass: 100 warm combined PreTurn invocations.
    let mut latencies_ms = Vec::with_capacity(queries.len());
    for ctx in &queries {
        let t0 = Instant::now();
        let resp = hooks.run_pre_turn(ctx).await?;
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1_000.0;
        ensure!(
            resp.traces
                .iter()
                .any(|t| t.hook_id == SKILL_TRIGGER_HOOK_ID && t.status == HookRunStatus::Ok),
            "expected skills.trigger to fire on benchmark turn"
        );
        latencies_ms.push(elapsed_ms);
    }

    latencies_ms.sort_by(f64::total_cmp);
    let p50 = latencies_ms[latencies_ms.len() / 2];
    let p95 = latencies_ms[(latencies_ms.len() * 95) / 100];
    let p99 = latencies_ms[(latencies_ms.len() * 99) / 100];
    let count = f64::from(u32::try_from(latencies_ms.len()).unwrap_or(1));
    let mean = latencies_ms.iter().sum::<f64>() / count;

    println!(
        "\n=== Combined PreTurn Release Benchmark (500 memories + 15 skills, 100 warm queries) ==="
    );
    println!("  p50  = {p50:.3} ms");
    println!("  p95  = {p95:.3} ms");
    println!("  p99  = {p99:.3} ms");
    println!("  mean = {mean:.3} ms");

    ensure!(
        p50 < 15.0,
        "combined PreTurn p50 latency ({p50:.3} ms) exceeded 15.0 ms target"
    );

    Ok(())
}
