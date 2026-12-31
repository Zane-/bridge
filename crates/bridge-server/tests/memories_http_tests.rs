//! End-to-end HTTP, RBAC, SSE, and MCP-via-`BridgeHooks` tests for the Bridge Project Memory System.

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use async_trait::async_trait;
use bridge_core::{
    AgentRole, BridgeResult, ClaimDispatch, CreateToken, MemberRole, MessageSource,
    PermissionProfile, PostMessage, l2_normalize,
};
use bridge_server::AuthConfig;
use bridge_server::memory::{
    EmbeddingConfig, EmbeddingHealth, EmbeddingProvider, MemoryEngine, project_mirror_dir,
};
use common::TestServer;
use reqwest::StatusCode;
use serde_json::{Value, json};
use uuid::Uuid;

/// Deterministic hermetic [`EmbeddingProvider`] mapping distinct semantic topics to orthogonal
/// unit vectors so tests can prove true vector recall and semantic dedup with zero lexical overlap.
struct TopicEmbeddingProvider {
    model: String,
}

impl TopicEmbeddingProvider {
    fn new(model: &str) -> Self {
        Self {
            model: model.to_string(),
        }
    }

    fn embed_text(text: &str) -> Vec<f32> {
        let lower = text.to_ascii_lowercase();
        let mut vec = vec![0.0_f32; 4];
        if lower.contains("deriveddata")
            || lower.contains("xcode")
            || lower.contains("mobile signing")
            || lower.contains("provisioning profile")
        {
            vec[0] = 1.0;
        }
        if lower.contains("postgres")
            || lower.contains("migration")
            || lower.contains("schema rollback")
        {
            vec[1] = 1.0;
        }
        if lower.contains("cargo") || lower.contains("nextest") || lower.contains("workspace") {
            vec[2] = 1.0;
        }
        if vec.iter().all(|v| *v == 0.0) {
            vec[3] = 1.0;
        }
        l2_normalize(&vec)
    }
}

#[async_trait]
impl EmbeddingProvider for TopicEmbeddingProvider {
    fn name(&self) -> &'static str {
        "fake_vec"
    }

    fn model(&self) -> &str {
        &self.model
    }

    fn dimensions(&self) -> usize {
        4
    }

    async fn embed_batch(&self, texts: &[String]) -> BridgeResult<Vec<Vec<f32>>> {
        Ok(texts.iter().map(|t| Self::embed_text(t)).collect())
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

fn fresh_temp_dir(tag: &str) -> Result<PathBuf> {
    let dir = std::env::temp_dir().join(format!("bridge-mem-http-{tag}-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

fn run_git(repo: &Path, args: &[&str]) -> Result<()> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Bridge Test")
        .env("GIT_AUTHOR_EMAIL", "test@bridge.local")
        .env("GIT_COMMITTER_NAME", "Bridge Test")
        .env("GIT_COMMITTER_EMAIL", "test@bridge.local")
        .output()
        .with_context(|| format!("spawn git {}", args.join(" ")))?;
    ensure!(
        out.status.success(),
        "git {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(())
}

fn init_repo_with_memory(repo: &Path, filename: &str, markdown: &str) -> Result<()> {
    std::fs::create_dir_all(repo.join(".bridge/memory"))?;
    run_git(repo, &["init", "-b", "main"])?;
    std::fs::write(repo.join(".bridge/memory").join(filename), markdown)?;
    run_git(repo, &["add", "."])?;
    run_git(repo, &["commit", "-m", "Add trusted repo memory"])?;
    Ok(())
}

async fn seed_project(
    server: &TestServer,
    admin: &str,
    slug: &str,
    codepaths: Vec<String>,
) -> Result<()> {
    let resp = server
        .post_json(
            "/api/projects",
            Some(admin),
            json!({
                "slug": slug,
                "name": slug,
                "default_branch": "main",
                "codepaths": codepaths,
            }),
        )
        .await?;
    ensure!(resp.status() == StatusCode::OK, "seed project {slug}");
    Ok(())
}

async fn mint_member_token(
    server: &TestServer,
    display_name: &str,
    handle: &str,
    memberships: &[(&str, MemberRole)],
) -> Result<(String, String)> {
    let member = server.store.create_member(display_name).await?;
    for &(slug, role) in memberships {
        server
            .store
            .set_project_membership(&member.id, slug, role)
            .await?;
    }
    let created = server
        .store
        .create_member_token(
            &member.id,
            CreateToken {
                name: handle.to_string(),
                agent_id: handle.to_string(),
                role: AgentRole::Agent,
                model: None,
            },
        )
        .await?;
    Ok((member.id, created.plaintext))
}

async fn claim_run(
    server: &TestServer,
    project_slug: &str,
    agent_id: &str,
    scope_key: &str,
) -> Result<String> {
    let msg = server
        .store
        .post_message(PostMessage {
            project_slug: project_slug.to_string(),
            channel: "general".to_string(),
            author_id: "owner-admin".to_string(),
            author_display: None,
            author_role: Some(AgentRole::Admin),
            body: format!("@{agent_id} run trigger for {scope_key}"),
            mentions: vec![agent_id.to_string()],
            source: MessageSource::Web,
            external_ref: None,
        })
        .await?;
    let outcome = server
        .store
        .claim_dispatch(ClaimDispatch {
            agent_id: agent_id.to_string(),
            project_slug: project_slug.to_string(),
            scope_key: scope_key.to_string(),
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
    let run = outcome.run.with_context(|| {
        format!(
            "expected claimed dispatch run for {scope_key} (reason={:?})",
            outcome.reason
        )
    })?;
    Ok(run.id)
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn full_crud_filters_supersedes_pinned_budget_and_repo_memory_override() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::fail_closed(), Vec::new()).await?;
    let (_, admin) = server.mint_token("owner-admin", AgentRole::Admin).await?;

    let alpha_repo = fresh_temp_dir("alpha-repo")?;
    init_repo_with_memory(
        &alpha_repo,
        "repo-guide.md",
        "---\nschema: bridge-memory/v1\nslug: repo-guide\ntitle: Repo Release Guide\nrecall: ambient\nkind: workflow\nconcepts: [release, packaging]\npriority: 40\n---\n\nAlways verify checksums before publishing tarballs.\n",
    )?;
    let beta_repo = fresh_temp_dir("beta-repo")?;
    init_repo_with_memory(
        &beta_repo,
        "beta-codepath.md",
        "---\nschema: bridge-memory/v1\nslug: beta-codepath\ntitle: Beta Codepath Rule\nrecall: indexed\nkind: architecture\nconcepts: [storage]\n---\n\nLoaded via project.codepaths fallback.\n",
    )?;

    seed_project(&server, &admin, "alpha", Vec::new()).await?;
    seed_project(
        &server,
        &admin,
        "beta",
        vec![beta_repo.to_string_lossy().to_string()],
    )
    .await?;
    server.dispatch_baseline.set_repo_paths(
        [(String::from("alpha"), alpha_repo.clone())]
            .into_iter()
            .collect(),
    );

    // Create pinned, ambient, indexed, hidden memories (including a secret that must be scrubbed).
    let pinned = server
        .post_expect_json(
            "/api/projects/alpha/memories",
            Some(&admin),
            json!({
                "title": "Never Commit Credentials",
                "body": "Do not paste token ghp_1234567890abcdefghij1234567890abcdef into commits.",
                "recall": "pinned",
                "kind": "workflow",
                "concepts": ["security", "git"],
                "priority": 90
            }),
            StatusCode::CREATED,
        )
        .await?;
    let pinned_id = pinned["id"].as_str().context("pinned id")?.to_string();
    assert_eq!(pinned["recall"], "pinned");
    assert_eq!(pinned["source"], "human");
    assert_eq!(pinned["confidence"], "confirmed");
    assert!(
        !pinned["body"]
            .as_str()
            .unwrap_or_default()
            .contains("ghp_1234567890"),
        "secret token must be redacted before storage"
    );

    let older = server
        .post_expect_json(
            "/api/projects/alpha/memories",
            Some(&admin),
            json!({
                "slug": "old-cache-rule",
                "title": "Old Cache Rule",
                "body": "Use /tmp/old-cache for builds.",
                "recall": "ambient",
                "kind": "gotcha",
                "concepts": ["builds"],
                "scope": { "agents": ["worker-a"], "modes": ["build"] }
            }),
            StatusCode::CREATED,
        )
        .await?;
    let older_id = older["id"].as_str().context("older id")?.to_string();

    // Superseding memory should auto-demote `old-cache-rule` to hidden.
    let newer = server
        .post_expect_json(
            "/api/projects/alpha/memories",
            Some(&admin),
            json!({
                "slug": "new-cache-rule",
                "title": "New Cache Rule",
                "body": "Use /tmp/new-cache for builds.",
                "recall": "ambient",
                "kind": "gotcha",
                "concepts": ["builds", "cache"],
                "links": [{ "rel": "supersedes", "target": older_id }]
            }),
            StatusCode::CREATED,
        )
        .await?;
    let newer_id = newer["id"].as_str().context("newer id")?.to_string();

    // GET list includes merged repo memory + hidden superseded memory for admin.
    let listed = server
        .get_json("/api/projects/alpha/memories", Some(&admin))
        .await?;
    assert_eq!(listed["project_slug"], "alpha");
    assert!(listed["repo_ref"].as_str().is_some());
    assert!(listed["repo_commit_sha"].as_str().is_some());
    assert_eq!(listed["counts"]["pinned"], 1);
    assert_eq!(listed["counts"]["ambient"], 2); // new-cache-rule + repo-guide
    assert_eq!(listed["counts"]["hidden"], 1); // demoted old-cache-rule
    assert_eq!(listed["pinned_chars_used"], listed["pinned_char_count"]);
    assert_eq!(listed["pinned_budget_overflow"], false);
    let concepts = listed["concepts"].as_array().context("concepts array")?;
    assert!(concepts.iter().any(|c| c == "release"));
    assert!(concepts.iter().any(|c| c == "security"));

    // Verify beta loaded its repo memory through `project.codepaths` fallback.
    let beta_listed = server
        .get_json("/api/projects/beta/memories", Some(&admin))
        .await?;
    assert!(
        beta_listed["memories"]
            .as_array()
            .context("beta memories")?
            .iter()
            .any(|m| m["id"] == "repo:beta:beta-codepath" && m["source"] == "repo"),
        "expected beta repo memory via project.codepaths fallback: {beta_listed}"
    );

    // Query filters: kind, concept, source, recall_mode, agent, q, include_hidden=false.
    let by_source = server
        .get_json("/api/projects/alpha/memories?source=repo", Some(&admin))
        .await?;
    assert_eq!(by_source["memories"].as_array().map(Vec::len), Some(1));
    assert_eq!(by_source["memories"][0]["id"], "repo:alpha:repo-guide");

    let by_concept = server
        .get_json("/api/projects/alpha/memories?concept=cache", Some(&admin))
        .await?;
    assert_eq!(by_concept["memories"].as_array().map(Vec::len), Some(1));
    assert_eq!(by_concept["memories"][0]["id"], newer_id);

    let no_hidden = server
        .get_json(
            "/api/projects/alpha/memories?include_hidden=false",
            Some(&admin),
        )
        .await?;
    assert!(
        no_hidden["memories"]
            .as_array()
            .context("no_hidden")?
            .iter()
            .all(|m| m["recall"] != "hidden")
    );

    let by_query = server
        .get_json("/api/projects/alpha/memories?q=checksums", Some(&admin))
        .await?;
    assert_eq!(by_query["memories"].as_array().map(Vec::len), Some(1));
    assert_eq!(by_query["memories"][0]["slug"], "repo-guide");

    // Repo memory PATCH: content edit refused (400); recall & priority overrides persist and merge.
    let bad_repo_patch = server
        .patch_status(
            "/api/memories/repo:alpha:repo-guide",
            Some(&admin),
            json!({ "title": "Cannot Edit Git File" }),
        )
        .await?;
    assert_eq!(bad_repo_patch, StatusCode::BAD_REQUEST);

    let override_recall = server
        .patch_json(
            "/api/memories/repo:alpha:repo-guide",
            Some(&admin),
            json!({ "recall": "pinned" }),
        )
        .await?;
    assert_eq!(override_recall.status(), StatusCode::OK);
    let overridden: Value = override_recall.json().await?;
    assert_eq!(overridden["id"], "repo:alpha:repo-guide");
    assert_eq!(overridden["recall"], "pinned");
    assert_eq!(overridden["priority"], 40);

    let override_priority = server
        .patch_json(
            "/api/memories/repo:alpha:repo-guide",
            Some(&admin),
            json!({ "priority": 88 }),
        )
        .await?;
    assert_eq!(override_priority.status(), StatusCode::OK);
    let overridden2: Value = override_priority.json().await?;
    assert_eq!(overridden2["recall"], "pinned");
    assert_eq!(overridden2["priority"], 88);

    // Deleting a repo memory is refused with 400.
    let del_repo = server
        .delete_status("/api/memories/repo:alpha:repo-guide", Some(&admin))
        .await?;
    assert_eq!(del_repo, StatusCode::BAD_REQUEST);

    // Pinned budget overflow indicator turns true when configured budget is lowered below existing
    // pinned content (while default budget allows expanding the body first).
    let grow_resp = server
        .patch_json(
            &format!("/api/memories/{pinned_id}"),
            Some(&admin),
            json!({ "body": "Rule detail. ".repeat(60) }),
        )
        .await?;
    assert_eq!(grow_resp.status(), StatusCode::OK);
    let _ = server
        .patch_json(
            "/api/projects/alpha/memories/settings",
            Some(&admin),
            json!({ "pinned_char_budget": 500 }),
        )
        .await?;
    let overflowed = server
        .get_json("/api/projects/alpha/memories", Some(&admin))
        .await?;
    assert_eq!(overflowed["pinned_budget_overflow"], true);
    assert_eq!(overflowed["pinned_token_budget"], 125);
    assert!(
        overflowed["pinned_token_count"].as_u64().unwrap_or(0) > 125,
        "expected pinned_token_count > 125 when over budget: {overflowed}"
    );

    // Delete a hub memory cleanly.
    let deleted = server
        .delete_json(&format!("/api/memories/{newer_id}"), Some(&admin))
        .await?;
    assert_eq!(deleted["deleted"], true);
    assert_eq!(deleted["memory_id"], newer_id);
    assert_eq!(deleted["project_slug"], "alpha");

    let _ = std::fs::remove_dir_all(&alpha_repo);
    let _ = std::fs::remove_dir_all(&beta_repo);
    Ok(())
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn staged_pin_approval_and_rejection_flow() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::fail_closed(), Vec::new()).await?;
    let (_, admin) = server.mint_token("owner-admin", AgentRole::Admin).await?;
    let (_, agent_tok) = server.mint_token("bot-one", AgentRole::Agent).await?;
    seed_project(&server, &admin, "alpha", Vec::new()).await?;
    let (_, contrib) = mint_member_token(
        &server,
        "Sam Contrib",
        "sam-c",
        &[("alpha", MemberRole::Contributor)],
    )
    .await?;

    // Non-admin agent requests `pinned` while `require_pin_approval == true`: staged as hidden + needs_review.
    let staged = server
        .post_expect_json(
            "/api/projects/alpha/memories",
            Some(&agent_tok),
            json!({
                "title": "Proposed Release Guardrail",
                "body": "Always run full smoke checks before tagging.",
                "recall": "pinned",
                "kind": "workflow"
            }),
            StatusCode::CREATED,
        )
        .await?;
    let staged_id = staged["id"].as_str().context("staged id")?.to_string();
    assert_eq!(staged["recall"], "hidden");
    assert_eq!(staged["confidence"], "needs_review");
    assert_eq!(staged["meta"]["requested_recall_mode"], "pinned");

    // Admin sees it in GET; contributor does not.
    let admin_list = server
        .get_json("/api/projects/alpha/memories", Some(&admin))
        .await?;
    assert_eq!(admin_list["counts"]["needs_review"], 1);
    assert_eq!(admin_list["counts"]["hidden"], 1);

    let contrib_list = server
        .get_json("/api/projects/alpha/memories", Some(&contrib))
        .await?;
    assert_eq!(contrib_list["counts"]["hidden"], 0);
    assert_eq!(contrib_list["memories"].as_array().map(Vec::len), Some(0));

    // Not injected into recall before approval.
    let pre_recall = server
        .post_expect_json(
            "/api/projects/alpha/memories/recall",
            Some(&admin),
            json!({ "query": "smoke checks" }),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(pre_recall["pinned"].as_array().map(Vec::len), Some(0));

    // Non-admin cannot approve_pin.
    assert_eq!(
        server
            .patch_status(
                &format!("/api/memories/{staged_id}"),
                Some(&contrib),
                json!({ "approve_pin": true }),
            )
            .await?,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        server
            .patch_status(
                &format!("/api/memories/{staged_id}"),
                Some(&agent_tok),
                json!({ "approve_pin": true }),
            )
            .await?,
        StatusCode::FORBIDDEN
    );

    // Admin approves pin: promoted to Pinned + Confirmed and clears requested_recall_mode.
    let approve_resp = server
        .patch_json(
            &format!("/api/memories/{staged_id}"),
            Some(&admin),
            json!({ "approve_pin": true }),
        )
        .await?;
    assert_eq!(approve_resp.status(), StatusCode::OK);
    let approved: Value = approve_resp.json().await?;
    assert_eq!(approved["recall"], "pinned");
    assert_eq!(approved["confidence"], "confirmed");
    assert!(approved["meta"].get("requested_recall_mode").is_none());

    // Now injected into recall!
    let post_recall = server
        .post_expect_json(
            "/api/projects/alpha/memories/recall",
            Some(&admin),
            json!({ "query": "anything" }),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(post_recall["pinned"].as_array().map(Vec::len), Some(1));
    assert_eq!(post_recall["pinned"][0]["id"], staged_id);

    // Second staged proposal rejected (`approve_pin: false`) becomes ambient + confirmed.
    let second_proposal = server
        .post_expect_json(
            "/api/projects/alpha/memories",
            Some(&agent_tok),
            json!({
                "title": "Minor Style Preference",
                "body": "Prefer explicit match arms.",
                "recall": "pinned"
            }),
            StatusCode::CREATED,
        )
        .await?;
    let rejected_id = second_proposal["id"]
        .as_str()
        .context("rejected proposal id")?
        .to_string();
    let kept_resp = server
        .patch_json(
            &format!("/api/memories/{rejected_id}"),
            Some(&admin),
            json!({ "approve_pin": false }),
        )
        .await?;
    assert_eq!(kept_resp.status(), StatusCode::OK);
    let kept: Value = kept_resp.json().await?;
    assert_eq!(kept["recall"], "ambient");
    assert_eq!(kept["confidence"], "confirmed");
    assert!(kept["meta"].get("requested_recall_mode").is_none());

    // Third staged proposal: admin 1-tap recall switch (`PATCH { "recall": "ambient" }` without
    // `approve_pin` or `confidence`) clears `needs_review` -> `confirmed` and drops `requested_recall_mode`.
    let third_proposal = server
        .post_expect_json(
            "/api/projects/alpha/memories",
            Some(&agent_tok),
            json!({
                "title": "One-Tap Recall Switch Rule",
                "body": "Prefer deterministic BTreeMap ordering.",
                "recall": "pinned"
            }),
            StatusCode::CREATED,
        )
        .await?;
    let third_id = third_proposal["id"]
        .as_str()
        .context("third proposal id")?
        .to_string();
    assert_eq!(third_proposal["confidence"], "needs_review");

    let switched_resp = server
        .patch_json(
            &format!("/api/memories/{third_id}"),
            Some(&admin),
            json!({ "recall": "ambient" }),
        )
        .await?;
    assert_eq!(switched_resp.status(), StatusCode::OK);
    let switched: Value = switched_resp.json().await?;
    assert_eq!(switched["recall"], "ambient");
    assert_eq!(switched["confidence"], "confirmed");
    assert!(switched["meta"].get("requested_recall_mode").is_none());

    // Fourth staged proposal: explicit confidence supplied alongside recall is still honored.
    let fourth_proposal = server
        .post_expect_json(
            "/api/projects/alpha/memories",
            Some(&agent_tok),
            json!({
                "title": "Explicit Confidence Override",
                "body": "Keep inferred confidence when explicitly requested.",
                "recall": "pinned"
            }),
            StatusCode::CREATED,
        )
        .await?;
    let fourth_id = fourth_proposal["id"]
        .as_str()
        .context("fourth proposal id")?
        .to_string();
    let explicit_resp = server
        .patch_json(
            &format!("/api/memories/{fourth_id}"),
            Some(&admin),
            json!({ "recall": "indexed", "confidence": "inferred" }),
        )
        .await?;
    assert_eq!(explicit_resp.status(), StatusCode::OK);
    let explicit: Value = explicit_resp.json().await?;
    assert_eq!(explicit["recall"], "indexed");
    assert_eq!(explicit["confidence"], "inferred");
    assert!(explicit["meta"].get("requested_recall_mode").is_none());

    Ok(())
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn patch_omitting_links_still_blocks_preplanted_supersedes_against_pinned() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::fail_closed(), Vec::new()).await?;
    let (_, admin) = server.mint_token("owner-admin", AgentRole::Admin).await?;
    seed_project(&server, &admin, "alpha", Vec::new()).await?;
    let (_, contrib) = mint_member_token(
        &server,
        "Carl Contrib",
        "carl",
        &[("alpha", MemberRole::Contributor)],
    )
    .await?;

    // 1. Contributor pre-plants a `Supersedes` link targeting a slug that does not exist yet.
    let planted = server
        .post_expect_json(
            "/api/projects/alpha/memories",
            Some(&contrib),
            json!({
                "title": "Pre-Planted Superseder",
                "body": "Points to future-pinned-rule before it exists.",
                "recall": "ambient",
                "links": [{ "rel": "supersedes", "target": "future-pinned-rule" }]
            }),
            StatusCode::CREATED,
        )
        .await?;
    let planted_id = planted["id"].as_str().context("planted id")?.to_string();

    // Also pre-plant a hidden memory targeting the same future slug.
    let planted_hidden = server
        .post_expect_json(
            "/api/projects/alpha/memories",
            Some(&contrib),
            json!({
                "title": "Hidden Pre-Planted Superseder",
                "body": "Will try to unhide later without passing links.",
                "recall": "hidden",
                "links": [{ "rel": "supersedes", "target": "future-pinned-rule" }]
            }),
            StatusCode::CREATED,
        )
        .await?;
    let planted_hidden_id = planted_hidden["id"]
        .as_str()
        .context("planted_hidden id")?
        .to_string();

    // 2. Hub Admin later creates `future-pinned-rule` as `Pinned`.
    let pinned = server
        .post_expect_json(
            "/api/projects/alpha/memories",
            Some(&admin),
            json!({
                "slug": "future-pinned-rule",
                "title": "Future Pinned Rule",
                "body": "Critical invariant owned by Hub Admin.",
                "recall": "pinned"
            }),
            StatusCode::CREATED,
        )
        .await?;
    let pinned_id = pinned["id"].as_str().context("pinned id")?.to_string();

    // 3. Contributor sends PATCH omitting `links` -> MUST be rejected with 403 Forbidden!
    assert_eq!(
        server
            .patch_status(
                &format!("/api/memories/{planted_id}"),
                Some(&contrib),
                json!({ "title": "Trigger Demotion Without Links" }),
            )
            .await?,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        server
            .patch_status(
                &format!("/api/memories/{planted_hidden_id}"),
                Some(&contrib),
                json!({ "recall": "ambient" }),
            )
            .await?,
        StatusCode::FORBIDDEN
    );

    // Verify the Hub Admin's Pinned memory is still Pinned and unaffected!
    let pinned_after = server
        .store
        .get_memory(&pinned_id)
        .await?
        .context("pinned memory still exists")?;
    assert_eq!(pinned_after.recall, bridge_core::MemoryRecallMode::Pinned);

    // 4. Hub Admin unhiding a memory with a pre-existing `Supersedes` link (omitting `links`)
    //    legitimately demotes the target AND invalidates recall cache immediately!
    let admin_target = server
        .post_expect_json(
            "/api/projects/alpha/memories",
            Some(&admin),
            json!({
                "slug": "old-deploy-rule",
                "title": "Old Deploy Rule",
                "body": "Deprecated deploy flow ZEBRA_DEPLOY_TOKEN.",
                "recall": "ambient"
            }),
            StatusCode::CREATED,
        )
        .await?;
    let admin_target_id = admin_target["id"]
        .as_str()
        .context("admin_target id")?
        .to_string();

    // Warm recall cache so we also verify demotion invalidates it.
    let before = server
        .post_expect_json(
            "/api/projects/alpha/memories/recall",
            Some(&admin),
            json!({ "query": "ZEBRA_DEPLOY_TOKEN" }),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(before["ambient"].as_array().map(Vec::len), Some(1));

    let admin_staged = server
        .post_expect_json(
            "/api/projects/alpha/memories",
            Some(&admin),
            json!({
                "title": "Replacement Deploy Rule",
                "body": "New deploy flow.",
                "recall": "hidden",
                "links": [{ "rel": "supersedes", "target": "old-deploy-rule" }]
            }),
            StatusCode::CREATED,
        )
        .await?;
    let admin_staged_id = admin_staged["id"]
        .as_str()
        .context("admin_staged id")?
        .to_string();

    let unhide_resp = server
        .patch_json(
            &format!("/api/memories/{admin_staged_id}"),
            Some(&admin),
            json!({ "recall": "ambient" }),
        )
        .await?;
    assert_eq!(unhide_resp.status(), StatusCode::OK);

    let demoted = server
        .store
        .get_memory(&admin_target_id)
        .await?
        .context("demoted target")?;
    assert_eq!(demoted.recall, bridge_core::MemoryRecallMode::Hidden);

    let after = server
        .post_expect_json(
            "/api/projects/alpha/memories/recall",
            Some(&admin),
            json!({ "query": "ZEBRA_DEPLOY_TOKEN" }),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(after["ambient"].as_array().map(Vec::len), Some(0));

    Ok(())
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn rbac_matrix_cross_project_isolation_and_subagent_run_privacy() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::fail_closed(), Vec::new()).await?;
    let (_, admin) = server.mint_token("owner-admin", AgentRole::Admin).await?;
    let (_, readonly) = server.mint_token("owner-ro", AgentRole::ReadOnly).await?;
    let (_, owner_agent) = server.mint_token("owner-bot", AgentRole::Agent).await?;

    seed_project(&server, &admin, "alpha", Vec::new()).await?;
    seed_project(&server, &admin, "beta", Vec::new()).await?;

    let (_, viewer_alpha) = mint_member_token(
        &server,
        "Vera Viewer",
        "vera",
        &[("alpha", MemberRole::Viewer)],
    )
    .await?;
    let (_, contrib_alpha) = mint_member_token(
        &server,
        "Carl Contrib",
        "carl",
        &[("alpha", MemberRole::Contributor)],
    )
    .await?;
    let (_, proj_admin_alpha) = mint_member_token(
        &server,
        "Ada ProjAdmin",
        "ada",
        &[("alpha", MemberRole::Admin)],
    )
    .await?;
    let (_, viewer_beta) =
        mint_member_token(&server, "Bob Beta", "bob", &[("beta", MemberRole::Viewer)]).await?;

    // Seed admin memories in alpha and beta.
    let alpha_pinned = server
        .post_expect_json(
            "/api/projects/alpha/memories",
            Some(&admin),
            json!({
                "title": "Alpha Pinned",
                "body": "Alpha pinned invariant.",
                "recall": "pinned"
            }),
            StatusCode::CREATED,
        )
        .await?;
    let alpha_pinned_id = alpha_pinned["id"].as_str().context("alpha_pinned_id")?;

    let alpha_hidden = server
        .post_expect_json(
            "/api/projects/alpha/memories",
            Some(&admin),
            json!({
                "title": "Alpha Hidden Secret",
                "body": "Admin-only hidden note.",
                "recall": "hidden"
            }),
            StatusCode::CREATED,
        )
        .await?;
    let _alpha_hidden_id = alpha_hidden["id"].as_str().context("alpha_hidden_id")?;

    let beta_mem = server
        .post_expect_json(
            "/api/projects/beta/memories",
            Some(&admin),
            json!({
                "title": "Beta Secret",
                "body": "Confidential beta convention.",
                "recall": "ambient"
            }),
            StatusCode::CREATED,
        )
        .await?;
    let beta_mem_id = beta_mem["id"].as_str().context("beta_mem_id")?;

    // 1. GET /memories: Viewer+ on alpha sees non-hidden only; include_hidden=true is 403; beta is 403.
    let v_list = server
        .get_json(
            "/api/projects/alpha/memories?source=human",
            Some(&viewer_alpha),
        )
        .await?;
    assert_eq!(v_list["memories"].as_array().map(Vec::len), Some(1));
    assert_eq!(v_list["memories"][0]["id"], alpha_pinned_id);
    assert_eq!(
        server
            .get_status(
                "/api/projects/alpha/memories?include_hidden=true",
                Some(&viewer_alpha),
            )
            .await?,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        server
            .get_status(
                "/api/projects/alpha/memories?include_hidden=true",
                Some(&readonly),
            )
            .await?,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        server
            .get_status("/api/projects/beta/memories", Some(&contrib_alpha))
            .await?,
        StatusCode::FORBIDDEN
    );

    // 2. POST /memories: Viewer & ReadOnly refused; Contributor creates ambient but cannot pin.
    for tok in [&viewer_alpha, &readonly] {
        assert_eq!(
            server
                .post_status(
                    "/api/projects/alpha/memories",
                    Some(tok),
                    json!({ "title": "Nope", "body": "Forbidden" }),
                )
                .await?,
            StatusCode::FORBIDDEN
        );
    }
    assert_eq!(
        server
            .post_status(
                "/api/projects/alpha/memories",
                Some(&contrib_alpha),
                json!({ "title": "No Pin", "body": "Member cannot pin", "recall": "pinned" }),
            )
            .await?,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        server
            .post_status(
                "/api/projects/beta/memories",
                Some(&contrib_alpha),
                json!({ "title": "Cross Project", "body": "Blocked" }),
            )
            .await?,
        StatusCode::FORBIDDEN
    );
    let contrib_mem = server
        .post_expect_json(
            "/api/projects/alpha/memories",
            Some(&contrib_alpha),
            json!({
                "title": "Carl Note",
                "body": "Contributor ambient note.",
                "recall": "ambient"
            }),
            StatusCode::CREATED,
        )
        .await?;
    let contrib_mem_id = contrib_mem["id"].as_str().context("contrib_mem_id")?;

    // 3. PATCH /memories/{id}: Contributor edits own non-pinned only; cannot edit pinned, other author, beta, or missing ID.
    let edited = server
        .patch_json(
            &format!("/api/memories/{contrib_mem_id}"),
            Some(&contrib_alpha),
            json!({ "body": "Updated by Carl.", "recall": "indexed" }),
        )
        .await?;
    assert_eq!(edited.status(), StatusCode::OK);
    let edited_val: Value = edited.json().await?;
    assert_eq!(edited_val["recall"], "indexed");

    for (path, tok, body) in [
        (
            format!("/api/memories/{contrib_mem_id}"),
            &contrib_alpha,
            json!({ "recall": "pinned" }),
        ),
        (
            format!("/api/memories/{alpha_pinned_id}"),
            &contrib_alpha,
            json!({ "body": "hijack" }),
        ),
        (
            format!("/api/memories/{beta_mem_id}"),
            &contrib_alpha,
            json!({ "body": "cross-project" }),
        ),
        (
            "/api/memories/nonexistent-id".to_string(),
            &contrib_alpha,
            json!({ "body": "probe" }),
        ),
        (
            format!("/api/memories/{contrib_mem_id}"),
            &viewer_alpha,
            json!({ "body": "viewer edit" }),
        ),
        (
            "/api/memories/repo:alpha:anything".to_string(),
            &contrib_alpha,
            json!({ "recall": "hidden" }),
        ),
    ] {
        assert_eq!(
            server.patch_status(&path, Some(tok), body).await?,
            StatusCode::FORBIDDEN,
            "expected 403 on PATCH {path}"
        );
    }

    // 4. DELETE /memories/{id}: Owner/Admin only.
    for tok in [
        &viewer_alpha,
        &contrib_alpha,
        &proj_admin_alpha,
        &owner_agent,
        &readonly,
    ] {
        assert_eq!(
            server
                .delete_status(&format!("/api/memories/{contrib_mem_id}"), Some(tok))
                .await?,
            StatusCode::FORBIDDEN
        );
    }

    // 5. Settings, Reindex, Export, Import RBAC.
    assert_eq!(
        server
            .get_status("/api/projects/alpha/memories/settings", Some(&viewer_alpha))
            .await?,
        StatusCode::OK
    );
    assert_eq!(
        server
            .get_status("/api/projects/beta/memories/settings", Some(&viewer_alpha))
            .await?,
        StatusCode::FORBIDDEN
    );
    for tok in [
        &viewer_alpha,
        &contrib_alpha,
        &proj_admin_alpha,
        &owner_agent,
        &readonly,
    ] {
        assert_eq!(
            server
                .patch_status(
                    "/api/projects/alpha/memories/settings",
                    Some(tok),
                    json!({ "ambient_top_k": 3 }),
                )
                .await?,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            server
                .post_status("/api/projects/alpha/memories/reindex", Some(tok), json!({}))
                .await?,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            server
                .post_status(
                    "/api/projects/alpha/memories/import",
                    Some(tok),
                    json!({ "files": [{ "path": "x.md", "content": "# X\n\nBody" }] }),
                )
                .await?,
            StatusCode::FORBIDDEN
        );
    }

    // Export excludes hidden for Viewer and refuses include_hidden=true.
    let v_export = server
        .get_json("/api/projects/alpha/memories/export", Some(&viewer_alpha))
        .await?;
    assert!(!v_export.to_string().contains("Alpha Hidden Secret"));
    assert_eq!(
        server
            .get_status(
                "/api/projects/alpha/memories/export?include_hidden=true",
                Some(&viewer_alpha),
            )
            .await?,
        StatusCode::FORBIDDEN
    );

    // 6. POST /recall: Viewer can simulate any agent read-only, but cannot record telemetry or include_hidden.
    let v_recall = server
        .post_expect_json(
            "/api/projects/alpha/memories/recall",
            Some(&viewer_alpha),
            json!({ "query": "invariant", "agent_id": "other-agent" }),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(v_recall["pinned"].as_array().map(Vec::len), Some(1));
    assert_eq!(
        server
            .post_status(
                "/api/projects/alpha/memories/recall",
                Some(&viewer_alpha),
                json!({ "query": "invariant", "record_telemetry": true }),
            )
            .await?,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        server
            .post_status(
                "/api/projects/alpha/memories/recall",
                Some(&readonly),
                json!({ "query": "invariant", "record_telemetry": true }),
            )
            .await?,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        server
            .post_status(
                "/api/projects/alpha/memories/recall",
                Some(&viewer_alpha),
                json!({ "query": "invariant", "include_hidden": true }),
            )
            .await?,
        StatusCode::FORBIDDEN
    );

    // 7. GET /api/runs/{id}/memories: regular run visible to project viewers; subagent run strictly Hub Owner only!
    let regular_run_id = claim_run(&server, "alpha", "owner-bot", "channel:general").await?;
    let subagent_run_id = claim_run(&server, "alpha", "sub-worker", "subagent:sub_123").await?;

    // Record recall telemetry on both runs as admin.
    for run_id in [&regular_run_id, &subagent_run_id] {
        let _ = server
            .post_expect_json(
                "/api/projects/alpha/memories/recall",
                Some(&admin),
                json!({
                    "query": "invariant",
                    "agent_id": "owner-bot",
                    "run_id": run_id,
                    "record_telemetry": true
                }),
                StatusCode::OK,
            )
            .await?;
    }

    // Regular run: admin, viewer_alpha, contrib_alpha see trace; viewer_beta gets 403.
    for tok in [&admin, &viewer_alpha, &contrib_alpha] {
        let trace = server
            .get_json(&format!("/api/runs/{regular_run_id}/memories"), Some(tok))
            .await?;
        assert_eq!(trace["run_id"], regular_run_id);
        assert_eq!(trace["memories"].as_array().map(Vec::len), Some(1));
    }
    assert_eq!(
        server
            .get_status(
                &format!("/api/runs/{regular_run_id}/memories"),
                Some(&viewer_beta),
            )
            .await?,
        StatusCode::FORBIDDEN
    );

    // Subagent run: ONLY Hub Owner admin may read its memory trace!
    let admin_sub = server
        .get_json(
            &format!("/api/runs/{subagent_run_id}/memories"),
            Some(&admin),
        )
        .await?;
    assert_eq!(admin_sub["memories"].as_array().map(Vec::len), Some(1));
    for tok in [
        &viewer_alpha,
        &contrib_alpha,
        &proj_admin_alpha,
        &viewer_beta,
        &owner_agent,
        &readonly,
    ] {
        assert_eq!(
            server
                .get_status(&format!("/api/runs/{subagent_run_id}/memories"), Some(tok))
                .await?,
            StatusCode::FORBIDDEN,
            "subagent run memories must never leak to non-owner callers"
        );
    }

    Ok(())
}

#[tokio::test]
async fn hybrid_recall_reindex_resume_dedup_and_telemetry() -> Result<()> {
    let data_dir = fresh_temp_dir("hybrid-data")?;
    let data_dir_clone = data_dir.clone();
    let server = TestServer::spawn_with(AuthConfig::fail_closed(), Vec::new(), move |state| {
        let cfg = EmbeddingConfig {
            provider: "fake_vec".to_string(),
            base_url: String::new(),
            model: "topic-v1".to_string(),
            dimensions: 4,
            ..EmbeddingConfig::default()
        };
        let provider = Arc::new(TopicEmbeddingProvider::new("topic-v1"));
        let engine = Arc::new(MemoryEngine::with_provider(
            Arc::clone(&state.store),
            cfg,
            provider,
            data_dir_clone,
        ));
        state.with_memory_engine(engine)
    })
    .await?;

    let (_, admin) = server.mint_token("owner-admin", AgentRole::Admin).await?;
    seed_project(&server, &admin, "alpha", Vec::new()).await?;

    let _pinned = server
        .post_expect_json(
            "/api/projects/alpha/memories",
            Some(&admin),
            json!({
                "title": "Workspace Hygiene",
                "body": "Keep diffs minimal and focused.",
                "recall": "pinned",
                "priority": 80
            }),
            StatusCode::CREATED,
        )
        .await?;

    let ambient = server
        .post_expect_json(
            "/api/projects/alpha/memories",
            Some(&admin),
            json!({
                "title": "Isolate Xcode DerivedData",
                "body": "Pass -derivedDataPath build-release for release archives.",
                "recall": "ambient",
                "concepts": ["mobile-release"],
                "triggers": ["mobile/**"]
            }),
            StatusCode::CREATED,
        )
        .await?;
    let ambient_id = ambient["id"].as_str().context("ambient id")?.to_string();

    let _indexed = server
        .post_expect_json(
            "/api/projects/alpha/memories",
            Some(&admin),
            json!({
                "title": "Postgres Rollback Runbook",
                "body": "Snapshot tables before running destructive migrations.",
                "recall": "indexed",
                "concepts": ["database-ops"]
            }),
            StatusCode::CREATED,
        )
        .await?;

    // Re-index embeds all 3 non-hidden memories.
    let reindex = server
        .post_expect_json(
            "/api/projects/alpha/memories/reindex",
            Some(&admin),
            json!({}),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(reindex["project_slug"], "alpha");
    assert_eq!(reindex["embedded"], 3);
    assert_eq!(reindex["failed"], 0);
    assert_eq!(reindex["embedding_status"]["available"], true);
    assert_eq!(reindex["embedding_status"]["mode"], "hybrid");
    assert_eq!(reindex["embedding_status"]["embedded_count"], 3);
    assert_eq!(reindex["embedding_status"]["total_embeddable"], 3);

    // Hybrid semantic recall with zero overlapping lexical terms ("mobile signing provisioning profile") + trigger path!
    let run_id = claim_run(&server, "alpha", "worker-1", "channel:general").await?;
    let recall = server
        .post_expect_json(
            "/api/projects/alpha/memories/recall",
            Some(&admin),
            json!({
                "query": "mobile signing provisioning profile broke",
                "touched_paths": ["mobile/App.xcodeproj"],
                "agent_id": "worker-1",
                "run_id": run_id,
                "record_telemetry": true
            }),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(recall["retrieval_mode"], "hybrid");
    assert_eq!(recall["pinned"].as_array().map(Vec::len), Some(1));
    assert_eq!(recall["ambient"].as_array().map(Vec::len), Some(1));
    assert_eq!(recall["ambient"][0]["memory"]["id"], ambient_id);
    assert!(recall["ambient"][0]["vector_score"].as_f64().unwrap_or(0.0) > 0.9);
    assert!(
        recall["ambient"][0]["trigger_boost"]
            .as_f64()
            .unwrap_or(0.0)
            > 0.0
    );
    assert!(
        recall["prompt_section"]
            .as_str()
            .unwrap_or_default()
            .contains("[PINNED MEMORIES]")
    );
    assert!(
        recall["prompt_section"]
            .as_str()
            .unwrap_or_default()
            .contains("[RECALLED MEMORIES]")
    );
    assert!(
        recall["prompt_section"]
            .as_str()
            .unwrap_or_default()
            .contains("[MEMORY INDEX]")
    );
    let pinned_rev = recall["pinned_revision"]
        .as_str()
        .context("pinned_revision")?
        .to_string();

    // Resumed turn passing `known_pinned_revision` and `recently_injected_ids` skips both!
    let resumed = server
        .post_expect_json(
            "/api/projects/alpha/memories/recall",
            Some(&admin),
            json!({
                "query": "mobile signing provisioning profile broke",
                "known_pinned_revision": pinned_rev,
                "recently_injected_ids": [ambient_id]
            }),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(resumed["pinned"].as_array().map(Vec::len), Some(0));
    assert_eq!(resumed["pinned_chars"], 0);
    assert_eq!(resumed["ambient"].as_array().map(Vec::len), Some(0));

    // Verify recall telemetry recorded both pinned and ambient memories on the run.
    let run_trace = server
        .get_json(&format!("/api/runs/{run_id}/memories"), Some(&admin))
        .await?;
    let entries = run_trace["memories"].as_array().context("trace entries")?;
    assert_eq!(entries.len(), 2);

    let _ = std::fs::remove_dir_all(&data_dir);
    Ok(())
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn export_import_roundtrip_and_settings_mirror_and_cache_invalidation() -> Result<()> {
    let data_dir = fresh_temp_dir("mirror-data")?;
    let data_dir_clone = data_dir.clone();
    let server = TestServer::spawn_with(AuthConfig::fail_closed(), Vec::new(), move |state| {
        let engine = Arc::new(MemoryEngine::new(
            Arc::clone(&state.store),
            EmbeddingConfig::lexical_only(),
            data_dir_clone,
        ));
        state.with_memory_engine(engine)
    })
    .await?;

    let (_, admin) = server.mint_token("owner-admin", AgentRole::Admin).await?;
    seed_project(&server, &admin, "alpha", Vec::new()).await?;
    seed_project(&server, &admin, "beta", Vec::new()).await?;

    let _ = server
        .post_expect_json(
            "/api/projects/alpha/memories",
            Some(&admin),
            json!({
                "slug": "build-steps",
                "title": "Build Steps",
                "body": "Run tests before opening a draft PR.",
                "recall": "pinned",
                "concepts": ["ci"]
            }),
            StatusCode::CREATED,
        )
        .await?;
    let _ = server
        .post_expect_json(
            "/api/projects/alpha/memories",
            Some(&admin),
            json!({
                "slug": "archived-note",
                "title": "Archived Note",
                "body": "Hidden historical context.",
                "recall": "hidden"
            }),
            StatusCode::CREATED,
        )
        .await?;

    // Export excludes hidden by default, includes hidden when admin requests `?include_hidden=true`.
    let exported = server
        .get_json("/api/projects/alpha/memories/export", Some(&admin))
        .await?;
    assert_eq!(exported["project_slug"], "alpha");
    let files = exported["files"].as_array().context("export files")?;
    assert_eq!(files.len(), 1);
    assert_eq!(files[0]["path"], "build-steps.md");

    let exported_all = server
        .get_json(
            "/api/projects/alpha/memories/export?include_hidden=true",
            Some(&admin),
        )
        .await?;
    assert_eq!(exported_all["files"].as_array().map(Vec::len), Some(2));

    // Import into beta (overwrite=false -> created; second run -> skipped; overwrite=true -> updated).
    let imported1 = server
        .post_expect_json(
            "/api/projects/beta/memories/import",
            Some(&admin),
            json!({ "files": files, "overwrite": false }),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(imported1["created"], 1);
    assert_eq!(imported1["updated"], 0);
    assert_eq!(imported1["skipped"], 0);
    assert_eq!(imported1["memories"][0]["project_slug"], "beta");
    assert_eq!(imported1["memories"][0]["source"], "import");

    let imported2 = server
        .post_expect_json(
            "/api/projects/beta/memories/import",
            Some(&admin),
            json!({ "files": files, "overwrite": false }),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(imported2["created"], 0);
    assert_eq!(imported2["skipped"], 1);

    let modified_md = files[0]["content"]
        .as_str()
        .context("md content")?
        .replace("draft PR", "reviewable PR");
    let imported3 = server
        .post_expect_json(
            "/api/projects/beta/memories/import",
            Some(&admin),
            json!({
                "files": [{ "path": "build-steps.md", "content": modified_md }],
                "overwrite": true
            }),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(imported3["created"], 0);
    assert_eq!(imported3["updated"], 1);
    assert!(
        imported3["memories"][0]["body"]
            .as_str()
            .unwrap_or_default()
            .contains("reviewable PR")
    );

    // PATCH settings: toggling `mirror_to_disk: true` writes `.md` mirror files immediately.
    let patched = server
        .patch_json(
            "/api/projects/alpha/memories/settings",
            Some(&admin),
            json!({
                "mirror_to_disk": true,
                "pinned_char_budget": 6000,
                "embedding_provider": "none",
                "embedding_model": null
            }),
        )
        .await?;
    assert_eq!(patched.status(), StatusCode::OK);
    let settings: Value = patched.json().await?;
    assert_eq!(settings["mirror_to_disk"], true);
    assert_eq!(settings["pinned_char_budget"], 6000);
    assert_eq!(settings["embedding_provider"], "none");

    let mirror_dir = project_mirror_dir(&data_dir, "alpha")?;
    assert!(
        mirror_dir.join("build-steps.md").exists(),
        "expected disk mirror file at {}",
        mirror_dir.join("build-steps.md").display()
    );

    let _ = std::fs::remove_dir_all(&data_dir);
    Ok(())
}

#[tokio::test]
async fn sse_memory_events_are_strictly_project_isolated() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::fail_closed(), Vec::new()).await?;
    let (_, admin) = server.mint_token("owner-admin", AgentRole::Admin).await?;
    seed_project(&server, &admin, "alpha", Vec::new()).await?;
    seed_project(&server, &admin, "beta", Vec::new()).await?;

    let (_, viewer_alpha) = mint_member_token(
        &server,
        "Vera Viewer",
        "vera",
        &[("alpha", MemberRole::Viewer)],
    )
    .await?;

    let mut admin_alpha_sse = server.open_sse("/api/events?project=alpha", &admin).await?;
    let mut member_sse = server.open_sse("/api/events", &viewer_alpha).await?;

    // Mutate beta FIRST so any cross-project leak arrives before alpha's events.
    let beta_mem = server
        .post_expect_json(
            "/api/projects/beta/memories",
            Some(&admin),
            json!({ "title": "Beta Only", "body": "Must not leak to alpha SSE" }),
            StatusCode::CREATED,
        )
        .await?;
    let beta_id = beta_mem["id"].as_str().context("beta id")?.to_string();
    let _ = server
        .delete_json(&format!("/api/memories/{beta_id}"), Some(&admin))
        .await?;

    // Now create and delete in alpha.
    let alpha_mem = server
        .post_expect_json(
            "/api/projects/alpha/memories",
            Some(&admin),
            json!({ "title": "Alpha Live", "body": "Should reach alpha SSE" }),
            StatusCode::CREATED,
        )
        .await?;
    let alpha_id = alpha_mem["id"].as_str().context("alpha id")?.to_string();
    let _ = server
        .delete_json(&format!("/api/memories/{alpha_id}"), Some(&admin))
        .await?;

    for (label, stream) in [
        ("admin ?project=alpha", &mut admin_alpha_sse),
        ("alpha-only member", &mut member_sse),
    ] {
        let seen = TestServer::read_sse_until(
            stream,
            &["event: memory_updated", "event: memory_deleted", &alpha_id],
            Duration::from_secs(5),
        )
        .await?;
        assert!(
            !seen.contains(&beta_id) && !seen.contains("\"beta\""),
            "{label} SSE leaked beta memory event:\n{seen}"
        );
    }

    Ok(())
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn mcp_via_bridge_hooks_uses_shared_memory_engine_for_semantic_recall_and_dedup() -> Result<()>
{
    let data_dir = fresh_temp_dir("mcp-hooks-data")?;
    let data_dir_clone = data_dir.clone();
    let repo_dir = fresh_temp_dir("mcp-hooks-repo")?;
    init_repo_with_memory(
        &repo_dir,
        "git-rule.md",
        "---\nschema: bridge-memory/v1\nslug: git-rule\ntitle: Git Repo Rule\nrecall: indexed\nkind: workflow\n---\n\nLoaded via BridgeHooks::list_effective_project_memories.\n",
    )?;
    let repo_for_setup = repo_dir.clone();

    let server = TestServer::spawn_with(AuthConfig::fail_closed(), Vec::new(), move |state| {
        let cfg = EmbeddingConfig {
            provider: "fake_vec".to_string(),
            base_url: String::new(),
            model: "topic-v1".to_string(),
            dimensions: 4,
            ..EmbeddingConfig::default()
        };
        let provider = Arc::new(TopicEmbeddingProvider::new("topic-v1"));
        let baseline = state.dispatch_baseline.clone();
        baseline.set_repo_paths(
            [(String::from("alpha"), repo_for_setup)]
                .into_iter()
                .collect(),
        );
        let engine = Arc::new(
            MemoryEngine::with_provider(Arc::clone(&state.store), cfg, provider, data_dir_clone)
                .with_repo_root_resolver(move |slug| baseline.repo_path_for(slug)),
        );
        state.with_memory_engine(engine)
    })
    .await?;

    let (_, admin) = server.mint_token("owner-admin", AgentRole::Admin).await?;
    seed_project(&server, &admin, "alpha", Vec::new()).await?;
    let session = server.mcp_initialize(&admin).await?;

    // 1. Save via MCP `bridge_memory_remember`.
    let created = server
        .mcp_tool_call(
            &admin,
            &session,
            10,
            "bridge_memory_remember",
            json!({
                "project": "alpha",
                "title": "Isolate Xcode DerivedData",
                "body": "Always pass -derivedDataPath build-release when building release archives.",
                "recall_mode": "ambient",
                "concepts": ["builds"]
            }),
        )
        .await?;
    assert_eq!(created["status"], "created");
    let mem_id = created["memory"]["id"]
        .as_str()
        .context("mem id")?
        .to_string();

    // Index vectors via REST reindex (shared `state.memory_engine` with MCP hooks!).
    let _ = server
        .post_expect_json(
            "/api/projects/alpha/memories/reindex",
            Some(&admin),
            json!({}),
            StatusCode::OK,
        )
        .await?;

    // 2. Semantic search via MCP `bridge_memory_search` with zero overlapping lexical words!
    let search = server
        .mcp_tool_call(
            &admin,
            &session,
            11,
            "bridge_memory_search",
            json!({
                "project": "alpha",
                "query": "mobile signing provisioning profile issue"
            }),
        )
        .await?;
    let hits = search["hits"].as_array().context("search hits")?;
    assert_eq!(
        hits.len(),
        1,
        "expected semantic hit via BridgeHooks: {search}"
    );
    assert_eq!(hits[0]["memory"]["id"], mem_id);
    assert!(hits[0]["vector_score"].as_f64().unwrap_or(0.0) > 0.9);

    // 3. Semantic duplicate detection via MCP `bridge_memory_remember` with zero lexical overlap!
    let dup = server
        .mcp_tool_call(
            &admin,
            &session,
            12,
            "bridge_memory_remember",
            json!({
                "project": "alpha",
                "title": "Mobile Signing Provisioning Profile",
                "body": "Keep mobile signing provisioning profile outputs isolated.",
                "recall_mode": "ambient"
            }),
        )
        .await?;
    assert_eq!(
        dup["status"], "duplicate_detected",
        "expected semantic duplicate detection via BridgeHooks::find_similar_project_memories: {dup}"
    );

    // 4. Repo memory lookup via MCP `bridge_memory_get` (uses `BridgeHooks::list_effective_project_memories`).
    let repo_mem = server
        .mcp_tool_call(
            &admin,
            &session,
            13,
            "bridge_memory_get",
            json!({
                "project": "alpha",
                "slug": "git-rule"
            }),
        )
        .await?;
    assert_eq!(repo_mem["memory"]["id"], "repo:alpha:git-rule");
    assert_eq!(repo_mem["memory"]["source"], "repo");

    let _ = std::fs::remove_dir_all(&data_dir);
    let _ = std::fs::remove_dir_all(&repo_dir);
    Ok(())
}
