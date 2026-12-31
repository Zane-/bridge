//! E2E Gate M3: Checkpointing & Cross-Session Handoff, Auto-Capture Discretion Policy & Safety,
//! and ~10K-Token Pinned Memory Budget Enforcement + Needs You Decision Card Resolution.

mod common;

use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, ensure};
use async_trait::async_trait;
use bridge_core::{
    AgentRole, ApprovalFilter, ApprovalKind, ApprovalOptionInput, ApprovalState, BridgeResult,
    CheckpointSections, ClaimDispatch, CreateApproval, CreateToken,
    DEFAULT_AUTO_CAPTURE_MAX_PER_TURN, DEFAULT_PINNED_CHAR_BUDGET, DEFAULT_PINNED_TOKEN_BUDGET,
    DISPATCHED_PROFILE_HEADER, DISPATCHED_RUN_HEADER, DISPATCHED_SESSION_HEADER, HookRunStatus,
    MemberRole, MemoryAutoCapturePolicy, MemoryConfidence, MemoryFilter, MemoryRecallMode,
    MessageSource, PINNED_BUDGET_DECISION_ACTION_KIND, PINNED_BUDGET_OPT_COMPACT,
    PINNED_BUDGET_OPT_DISCARD, PINNED_BUDGET_OPT_EVICT, PINNED_BUDGET_OPT_KEEP_AMBIENT,
    PermissionProfile, PlaybookSections, PostMessage, PostTurnContext, PostTurnHookResponse,
    PreTurnHookResponse, RunContextTraceResponse, UpdateProjectMemory, build_checkpoint_triggers,
    build_pinned_budget_decision_target, format_checkpoint_body, format_playbook_body,
    l2_normalize,
};
use bridge_server::AuthConfig;
use bridge_server::context::{
    AUTO_CAPTURE_HOOK_ID, AutoCaptureHook, CaptureCandidate, CaptureClassifier,
    MEMORY_RECALL_HOOK_ID,
};
use bridge_server::memory::{EmbeddingConfig, EmbeddingHealth, EmbeddingProvider, MemoryEngine};
use common::TestServer;
use reqwest::StatusCode;
use serde_json::{Value, json};
use uuid::Uuid;

// ---------------------------------------------------------------------------
// Deterministic test doubles & helpers
// ---------------------------------------------------------------------------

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
        if lower.contains("auth") || lower.contains("session") || lower.contains("rotation") {
            vec[0] = 1.0;
        }
        if lower.contains("sqlite_busy")
            || lower.contains("busy_timeout")
            || lower.contains("locking")
        {
            vec[1] = 1.0;
        }
        if lower.contains("cache") || lower.contains("warmup") {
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

#[derive(Default)]
struct FakeCaptureClassifier {
    next_candidates: Mutex<Vec<CaptureCandidate>>,
}

impl FakeCaptureClassifier {
    fn new(initial: Vec<CaptureCandidate>) -> Self {
        Self {
            next_candidates: Mutex::new(initial),
        }
    }

    fn set_candidates(&self, candidates: Vec<CaptureCandidate>) {
        if let Ok(mut guard) = self.next_candidates.lock() {
            *guard = candidates;
        }
    }
}

impl CaptureClassifier for FakeCaptureClassifier {
    fn classify(&self, _ctx: &PostTurnContext) -> Vec<CaptureCandidate> {
        self.next_candidates
            .lock()
            .map_or_else(|_| Vec::new(), |g| g.clone())
    }
}

async fn seed_project(server: &TestServer, admin: &str, slug: &str) -> Result<()> {
    let resp = server
        .post_json(
            "/api/projects",
            Some(admin),
            json!({
                "slug": slug,
                "name": slug,
                "default_branch": "main",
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

async fn claim_owner_worktree_run(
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
            body: format!("@{agent_id} trigger for {scope_key}"),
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
    let run = outcome
        .run
        .with_context(|| format!("expected claimed run for {scope_key}"))?;
    Ok(run.id)
}

// ---------------------------------------------------------------------------
// Test 1: Disjoint Cross-Session & Cross-Model Handoff E2E
// ---------------------------------------------------------------------------

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn disjoint_cross_session_and_cross_model_handoff_e2e() -> Result<()> {
    let data_dir = std::env::temp_dir().join(format!("bridge-m3-handoff-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&data_dir)?;

    let server = TestServer::spawn_with(AuthConfig::fail_closed(), Vec::new(), |state| {
        let engine = Arc::new(MemoryEngine::with_provider(
            Arc::clone(&state.store),
            EmbeddingConfig {
                provider: "fake_vec".to_string(),
                model: "test-m3-topic-v1".to_string(),
                dimensions: 4,
                ..EmbeddingConfig::default()
            },
            Arc::new(TopicEmbeddingProvider::new("test-m3-topic-v1")),
            data_dir.clone(),
        ));
        state.with_memory_engine(engine)
    })
    .await?;

    let (_, admin) = server.mint_token("owner-admin", AgentRole::Admin).await?;
    let (_, agent_alpha) = server.mint_token("agent-alpha", AgentRole::Agent).await?;
    let (_, agent_beta) = server.mint_token("agent-beta", AgentRole::Agent).await?;
    seed_project(&server, &admin, "alpha").await?;

    // 1. Agent A records living checkpoint v1 and a debugging playbook.
    let v1_body = format_checkpoint_body(&CheckpointSections {
        goal: "Migrate auth session tokens to rotating refresh hashes".to_string(),
        current_state: "v1 obsolete draft: initial schema sketched only".to_string(),
        key_decisions: vec!["Store SHA-256 token digests only".to_string()],
        touched_files: vec!["crates/auth/src/session.rs".to_string()],
        open_risks: vec!["Legacy clients still send bearer v1 headers".to_string()],
        next_steps: vec!["Add rotation window tests".to_string()],
    });
    let triggers = build_checkpoint_triggers(
        "auth-migration",
        &[
            "crates/auth/src/session.rs".to_string(),
            "crates/auth/src/token.rs".to_string(),
        ],
        Some("m3"),
        Some("itm-auth-1"),
        None,
        &[],
    );

    let cp_v1 = server
        .post_expect_json(
            "/api/projects/alpha/memories",
            Some(&agent_alpha),
            json!({
                "slug": "checkpoint-auth-migration",
                "title": "Auth Session Migration Checkpoint",
                "body": v1_body,
                "recall": "ambient",
                "kind": "checkpoint",
                "concepts": ["auth", "checkpoint"],
                "triggers": triggers,
                "priority": 70,
                "meta": { "workstream": "auth-migration", "milestone_id": "m3" }
            }),
            StatusCode::CREATED,
        )
        .await?;
    let cp_v1_id = cp_v1["id"].as_str().context("cp_v1 id")?.to_string();

    // Compact checkpoint v1 in place first.
    let v1_compacted = format_checkpoint_body(&CheckpointSections {
        goal: "Migrate auth session tokens to rotating refresh hashes".to_string(),
        current_state: "v1 obsolete draft compacted: token table ready".to_string(),
        key_decisions: vec!["Store SHA-256 token digests only".to_string()],
        touched_files: vec!["crates/auth/src/session.rs".to_string()],
        open_risks: vec!["Need dual-read compatibility".to_string()],
        next_steps: vec!["Implement refresh rotation".to_string()],
    });
    let compact_resp = server
        .patch_json(
            &format!("/api/memories/{cp_v1_id}"),
            Some(&agent_alpha),
            json!({ "body": v1_compacted }),
        )
        .await?;
    assert_eq!(compact_resp.status(), StatusCode::OK);

    // Supersede v1 -> v2 (auto-demotes v1 to Hidden!).
    let v2_body = format_checkpoint_body(&CheckpointSections {
        goal: "Migrate auth session tokens to rotating refresh hashes".to_string(),
        current_state: "v2 token rotation ready: dual-read middleware verified green".to_string(),
        key_decisions: vec![
            "Store SHA-256 token digests only".to_string(),
            "Grace window of 30s on refresh rotation".to_string(),
        ],
        touched_files: vec![
            "crates/auth/src/session.rs".to_string(),
            "crates/auth/src/token.rs".to_string(),
        ],
        open_risks: vec!["Drop legacy column after rollout".to_string()],
        next_steps: vec!["Wire expiry cleanup cron and close item".to_string()],
    });
    let cp_v2 = server
        .post_expect_json(
            "/api/projects/alpha/memories",
            Some(&agent_alpha),
            json!({
                "slug": "checkpoint-auth-migration-v2",
                "title": "Auth Session Migration Checkpoint (v2)",
                "body": v2_body,
                "recall": "ambient",
                "kind": "checkpoint",
                "concepts": ["auth", "checkpoint"],
                "triggers": triggers,
                "priority": 75,
                "links": [{ "rel": "supersedes", "target": cp_v1_id }],
                "meta": { "workstream": "auth-migration", "milestone_id": "m3" }
            }),
            StatusCode::CREATED,
        )
        .await?;
    let cp_v2_id = cp_v2["id"].as_str().context("cp_v2 id")?.to_string();

    let v1_after = server
        .store
        .get_memory(&cp_v1_id)
        .await?
        .context("v1 memory still stored for audit")?;
    assert_eq!(
        v1_after.recall,
        MemoryRecallMode::Hidden,
        "superseded v1 checkpoint must be demoted to Hidden"
    );

    // Record a debugging playbook for SQLITE_BUSY locking errors.
    let pb_body = format_playbook_body(&PlaybookSections {
        symptom: "Intermittent SQLITE_BUSY errors during parallel write bursts".to_string(),
        root_cause: "Connection pool opened connections without PRAGMA busy_timeout".to_string(),
        diagnostic_steps: vec!["Inspect PRAGMA busy_timeout on store open".to_string()],
        fix_pattern: "Execute PRAGMA busy_timeout = 5000 immediately on every connection open"
            .to_string(),
        regression_tests: vec!["cargo test -p bridge-store concurrent_writers".to_string()],
    });
    let playbook = server
        .post_expect_json(
            "/api/projects/alpha/memories",
            Some(&agent_alpha),
            json!({
                "slug": "playbook-sqlite-busy-timeout",
                "title": "SQLITE_BUSY Connection Pool Playbook",
                "body": pb_body,
                "recall": "ambient",
                "kind": "playbook",
                "concepts": ["sqlite", "playbook"],
                "triggers": ["SQLITE_BUSY", "crates/bridge-store/src/lib.rs"],
                "priority": 80,
            }),
            StatusCode::CREATED,
        )
        .await?;
    let playbook_id = playbook["id"].as_str().context("playbook id")?.to_string();

    let _ = server
        .post_expect_json(
            "/api/projects/alpha/memories/reindex",
            Some(&admin),
            json!({}),
            StatusCode::OK,
        )
        .await?;

    // 2. Agent A rotates & hands off via SessionEvent on its active owner-origin WorktreeEdit run:
    //    CheckpointHook annotates v2 without creating blank/duplicate checkpoints; routine idle
    //    rotation creates nothing.
    let alpha_run_id =
        claim_owner_worktree_run(&server, "alpha", "agent-alpha", "channel:general").await?;
    let rot_resp = server
        .client
        .post(server.url("/api/projects/alpha/context/session-event"))
        .bearer_auth(&agent_alpha)
        .header(DISPATCHED_SESSION_HEADER, "1")
        .header(DISPATCHED_PROFILE_HEADER, "worktree_edit")
        .header(DISPATCHED_RUN_HEADER, &alpha_run_id)
        .json(&json!({
            "kind": "rotated",
            "run_id": alpha_run_id,
            "session_id": "sess-alpha-1",
            "agent_id": "agent-alpha",
            "reason": "idle rotation",
        }))
        .send()
        .await?;
    assert_eq!(rot_resp.status(), StatusCode::OK);
    let handoff_resp = server
        .client
        .post(server.url("/api/projects/alpha/context/session-event"))
        .bearer_auth(&agent_alpha)
        .header(DISPATCHED_SESSION_HEADER, "1")
        .header(DISPATCHED_PROFILE_HEADER, "worktree_edit")
        .header(DISPATCHED_RUN_HEADER, &alpha_run_id)
        .json(&json!({
            "kind": "handoff",
            "run_id": alpha_run_id,
            "session_id": "sess-alpha-1",
            "agent_id": "agent-alpha",
            "reason": "workstream:auth-migration handing off to agent-beta after rotation",
        }))
        .send()
        .await?;
    assert_eq!(handoff_resp.status(), StatusCode::OK);

    let v2_annotated = server
        .store
        .get_memory(&cp_v2_id)
        .await?
        .context("v2 checkpoint after handoff")?;
    assert_eq!(
        v2_annotated
            .meta
            .get("last_handoff_agent")
            .and_then(Value::as_str),
        Some("agent-alpha")
    );
    assert_eq!(
        v2_annotated
            .meta
            .get("last_handoff_kind")
            .and_then(Value::as_str),
        Some("handoff")
    );
    assert!(
        v2_annotated
            .meta
            .get("last_handoff_at")
            .and_then(Value::as_str)
            .is_some_and(|ts| !ts.is_empty())
    );
    let active_checkpoints = server
        .store
        .list_memories(MemoryFilter {
            project_slug: Some("alpha".to_string()),
            kind: Some("checkpoint".to_string()),
            exclude_hidden: true,
            ..MemoryFilter::default()
        })
        .await?;
    assert_eq!(
        active_checkpoints.len(),
        1,
        "CheckpointHook must annotate v2 in place without creating duplicate or idle checkpoints"
    );

    // 3. Agent B (fresh cold session, zero prior conversation history) runs pre-turn hook!
    let run_b_id =
        claim_owner_worktree_run(&server, "alpha", "agent-beta", "channel:general").await?;

    let pre_b: PreTurnHookResponse = serde_json::from_value(
        server
            .post_expect_json(
                "/api/projects/alpha/context/pre-turn",
                Some(&agent_beta),
                json!({
                    "run_id": run_b_id,
                    "session_id": "sess-beta-cold-1",
                    "agent_id": "agent-beta",
                    "query": "Continue auth session rotation migration and resolve SQLITE_BUSY locking error",
                    "touched_paths": ["crates/auth/src/session.rs", "crates/bridge-store/src/lib.rs"],
                    "record_telemetry": true,
                }),
                StatusCode::OK,
            )
            .await?,
    )?;

    assert!(
        pre_b.prompt_section.contains("v2 token rotation ready"),
        "cold session Agent B must receive v2 checkpoint: {}",
        pre_b.prompt_section
    );
    assert!(
        pre_b.prompt_section.contains("PRAGMA busy_timeout = 5000"),
        "cold session Agent B must receive debugging playbook: {}",
        pre_b.prompt_section
    );
    assert!(
        !pre_b.prompt_section.contains("v1 obsolete draft"),
        "superseded v1 checkpoint must NEVER leak into Agent B's prompt!"
    );

    // Persisted run_hook_traces reflects v2 checkpoint + playbook and zero v1 leak.
    let run_trace: RunContextTraceResponse = serde_json::from_value(
        server
            .get_json(&format!("/api/runs/{run_b_id}/context-trace"), Some(&admin))
            .await?,
    )?;
    let mem_trace = run_trace
        .traces
        .iter()
        .find(|t| t.hook_id == MEMORY_RECALL_HOOK_ID)
        .context("expected persisted memory.recall trace")?;
    assert_eq!(mem_trace.status, HookRunStatus::Ok);
    assert!(mem_trace.items.iter().any(|it| it.item_id == cp_v2_id));
    assert!(mem_trace.items.iter().any(|it| it.item_id == playbook_id));
    assert!(!mem_trace.items.iter().any(|it| it.item_id == cp_v1_id));

    // Also verify a trusted Handoff event for a brand-new workstream upserts a living checkpoint.
    let beta_handoff_resp = server
        .client
        .post(server.url("/api/projects/alpha/context/session-event"))
        .bearer_auth(&agent_beta)
        .header(DISPATCHED_SESSION_HEADER, "1")
        .header(DISPATCHED_PROFILE_HEADER, "worktree_edit")
        .header(DISPATCHED_RUN_HEADER, &run_b_id)
        .json(&json!({
            "kind": "handoff",
            "run_id": run_b_id,
            "session_id": "sess-beta-cold-1",
            "agent_id": "agent-beta",
            "reason": "workstream:cache-warmup Completed startup warm_all; next step is TTL sweep metrics",
        }))
        .send()
        .await?;
    assert_eq!(beta_handoff_resp.status(), StatusCode::OK);
    let created_cp = server
        .store
        .get_memory_by_slug("alpha", "checkpoint-cache-warmup")
        .await?
        .context("expected CheckpointHook to upsert checkpoint-cache-warmup on Handoff")?;
    assert_eq!(created_cp.kind, "checkpoint");
    assert_eq!(created_cp.recall, MemoryRecallMode::Ambient);

    let _ = std::fs::remove_dir_all(&data_dir);
    Ok(())
}

// ---------------------------------------------------------------------------
// Test 2: Auto-Capture Discretion Policy & Safety E2E
// ---------------------------------------------------------------------------

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn auto_capture_discretion_policy_safety_and_rule_classifier_e2e() -> Result<()> {
    let classifier = Arc::new(FakeCaptureClassifier::new(vec![
        CaptureCandidate {
            title: "Use Busy Timeout On Store Connections".to_string(),
            body: "Configure PRAGMA busy_timeout=5000 and avoid leaking ghp_1234567890abcdefghij1234567890abcdef in logs.".to_string(),
            kind: "gotcha".to_string(),
            recall: MemoryRecallMode::Ambient,
            concepts: vec!["sqlite".to_string()],
            triggers: vec!["crates/bridge-store/src/lib.rs".to_string()],
            priority: 70,
        },
        CaptureCandidate {
            title: "Always Require Clean Clippy Pedantic".to_string(),
            body: "Never merge code with clippy pedantic warnings across workspace crates.".to_string(),
            kind: "workflow".to_string(),
            recall: MemoryRecallMode::Pinned, // MUST still be staged Hidden + NeedsReview!
            concepts: vec!["ci".to_string()],
            triggers: Vec::new(),
            priority: 85,
        },
        CaptureCandidate {
            title: "Third Candidate Exceeding Per-Turn Cap".to_string(),
            body: "This third candidate should be dropped when auto_capture_max_per_turn == 2.".to_string(),
            kind: "decision".to_string(),
            recall: MemoryRecallMode::Ambient,
            concepts: vec!["cap".to_string()],
            triggers: Vec::new(),
            priority: 50,
        },
    ]));
    let classifier_for_server = Arc::clone(&classifier);

    let server = TestServer::spawn_with(AuthConfig::fail_closed(), Vec::new(), move |state| {
        let hook = Arc::new(AutoCaptureHook::with_classifier(
            Arc::clone(&state.memory_engine),
            classifier_for_server as Arc<dyn CaptureClassifier>,
        ));
        let _ = state.context_hooks.register_or_replace(hook);
        state
    })
    .await?;

    let (_, admin) = server.mint_token("owner-admin", AgentRole::Admin).await?;
    seed_project(&server, &admin, "alpha").await?;
    let (_, contrib_tok) = mint_member_token(
        &server,
        "Pat Contrib",
        "pat-contrib",
        &[("alpha", MemberRole::Contributor)],
    )
    .await?;

    // 1. AgentDiscretion (default): saves ambient automatically, enforces max_per_turn=2 cap,
    //    scrubs secrets, and STILL stages Pinned proposals as Hidden + NeedsReview!
    let post1: PostTurnHookResponse = serde_json::from_value(
        server
            .post_expect_json(
                "/api/projects/alpha/context/post-turn?sync=true",
                Some(&admin),
                json!({
                    "agent_id": "agent-alpha",
                    "trigger_summary": "Fix store locking and CI rules",
                    "response_summary": "Applied busy timeout and clippy rules",
                    "success": true,
                }),
                StatusCode::OK,
            )
            .await?,
    )?;
    let cap_report1 = post1
        .reports
        .iter()
        .find(|r| r.hook_id == AUTO_CAPTURE_HOOK_ID)
        .context("missing memory.auto_capture report")?;
    assert_eq!(cap_report1.captures_staged, 2);

    let all_after_1 = server
        .store
        .list_memories(MemoryFilter {
            project_slug: Some("alpha".to_string()),
            ..MemoryFilter::default()
        })
        .await?;
    assert_eq!(
        all_after_1.len(),
        2,
        "third candidate must be capped by auto_capture_max_per_turn == 2"
    );

    let ambient_cap = all_after_1
        .iter()
        .find(|m| m.title == "Use Busy Timeout On Store Connections")
        .context("expected ambient auto-captured memory")?;
    assert_eq!(ambient_cap.recall, MemoryRecallMode::Ambient);
    assert_eq!(ambient_cap.confidence, MemoryConfidence::Inferred);
    assert_eq!(
        ambient_cap.meta.get("auto_captured"),
        Some(&Value::Bool(true))
    );
    assert!(
        !ambient_cap.body.contains("ghp_1234567890"),
        "secrets in auto-captured body MUST be redacted: {}",
        ambient_cap.body
    );

    let pinned_cap = all_after_1
        .iter()
        .find(|m| m.title == "Always Require Clean Clippy Pedantic")
        .context("expected staged pinned auto-capture")?;
    assert_eq!(pinned_cap.recall, MemoryRecallMode::Hidden);
    assert_eq!(pinned_cap.confidence, MemoryConfidence::NeedsReview);
    assert_eq!(
        pinned_cap
            .meta
            .get("requested_recall_mode")
            .and_then(Value::as_str),
        Some("pinned")
    );
    assert_eq!(
        pinned_cap.meta.get("auto_captured"),
        Some(&Value::Bool(true))
    );

    // 2. Duplicate skip on second turn (both active Ambient AND staged NeedsReview are skipped!).
    classifier.set_candidates(vec![
        CaptureCandidate {
            title: "Use Busy Timeout On Store Connections".to_string(),
            body: "Configure PRAGMA busy_timeout=5000 on store connections.".to_string(),
            kind: "gotcha".to_string(),
            recall: MemoryRecallMode::Ambient,
            concepts: vec!["sqlite".to_string()],
            triggers: Vec::new(),
            priority: 70,
        },
        CaptureCandidate {
            title: "Always Require Clean Clippy Pedantic".to_string(),
            body: "Never merge code with clippy pedantic warnings across workspace crates."
                .to_string(),
            kind: "workflow".to_string(),
            recall: MemoryRecallMode::Pinned,
            concepts: vec!["ci".to_string()],
            triggers: Vec::new(),
            priority: 85,
        },
    ]);
    let post_dup: PostTurnHookResponse = serde_json::from_value(
        server
            .post_expect_json(
                "/api/projects/alpha/context/post-turn?sync=true",
                Some(&admin),
                json!({
                    "agent_id": "agent-alpha",
                    "trigger_summary": "Repeat same turn",
                    "response_summary": "Repeat same turn",
                    "success": true,
                }),
                StatusCode::OK,
            )
            .await?,
    )?;
    let dup_report = post_dup
        .reports
        .iter()
        .find(|r| r.hook_id == AUTO_CAPTURE_HOOK_ID)
        .context("missing dup report")?;
    assert_eq!(
        dup_report.captures_staged, 0,
        "near-duplicates must be skipped on repeat turns"
    );

    // 3. RequireApproval policy stages even `ambient` auto-captures as Hidden + NeedsReview!
    assert_eq!(
        server
            .patch_status(
                "/api/projects/alpha/memories/settings",
                Some(&admin),
                json!({ "auto_capture_max_per_turn": 0 }),
            )
            .await?,
        StatusCode::BAD_REQUEST,
        "auto_capture_max_per_turn == 0 must be rejected by apply_memory_settings_patch"
    );
    assert_eq!(
        server
            .patch_status(
                "/api/projects/alpha/memories/settings",
                Some(&admin),
                json!({ "auto_capture_max_per_turn": 6 }),
            )
            .await?,
        StatusCode::BAD_REQUEST,
        "auto_capture_max_per_turn > 5 must be rejected by apply_memory_settings_patch"
    );
    let req_approval_settings = server
        .patch_json(
            "/api/projects/alpha/memories/settings",
            Some(&admin),
            json!({
                "auto_capture_policy": "require_approval",
                "auto_capture_max_per_turn": 3,
            }),
        )
        .await?;
    assert_eq!(req_approval_settings.status(), StatusCode::OK);
    let settings_val: Value = req_approval_settings.json().await?;
    assert_eq!(settings_val["auto_capture_policy"], "require_approval");
    assert_eq!(settings_val["auto_capture_max_per_turn"], 3);

    classifier.set_candidates(vec![CaptureCandidate {
        title: "Require Deterministic Clock In Cache Tests".to_string(),
        body: "Use FakeClock instead of wall-clock sleeps for deterministic TTL expiry tests."
            .to_string(),
        kind: "decision".to_string(),
        recall: MemoryRecallMode::Ambient,
        concepts: vec!["testing".to_string()],
        triggers: Vec::new(),
        priority: 65,
    }]);
    let post_req_app: PostTurnHookResponse = serde_json::from_value(
        server
            .post_expect_json(
                "/api/projects/alpha/context/post-turn?sync=true",
                Some(&admin),
                json!({
                    "agent_id": "agent-alpha",
                    "trigger_summary": "Add cache TTL tests",
                    "response_summary": "Used FakeClock",
                    "success": true,
                }),
                StatusCode::OK,
            )
            .await?,
    )?;
    let req_report = post_req_app
        .reports
        .iter()
        .find(|r| r.hook_id == AUTO_CAPTURE_HOOK_ID)
        .context("missing require_approval report")?;
    assert_eq!(req_report.captures_staged, 1);

    let staged_ambient = server
        .store
        .get_memory_by_slug("alpha", "require-deterministic-clock-in-cache-tests")
        .await?
        .context("expected require_approval staged memory")?;
    assert_eq!(staged_ambient.recall, MemoryRecallMode::Hidden);
    assert_eq!(staged_ambient.confidence, MemoryConfidence::NeedsReview);
    assert_eq!(
        staged_ambient.meta.get("auto_captured"),
        Some(&Value::Bool(true))
    );
    assert_eq!(
        staged_ambient
            .meta
            .get("requested_recall_mode")
            .and_then(Value::as_str),
        Some("ambient")
    );

    // 4. Disabled policy -> 0 captures!
    let _ = server
        .patch_json(
            "/api/projects/alpha/memories/settings",
            Some(&admin),
            json!({ "auto_capture_policy": "disabled" }),
        )
        .await?;
    classifier.set_candidates(vec![CaptureCandidate {
        title: "Should Not Capture When Disabled".to_string(),
        body: "Disabled policy must block all auto-captures cleanly.".to_string(),
        kind: "decision".to_string(),
        recall: MemoryRecallMode::Ambient,
        concepts: Vec::new(),
        triggers: Vec::new(),
        priority: 50,
    }]);
    let post_disabled: PostTurnHookResponse = serde_json::from_value(
        server
            .post_expect_json(
                "/api/projects/alpha/context/post-turn?sync=true",
                Some(&admin),
                json!({
                    "agent_id": "agent-alpha",
                    "trigger_summary": "Disabled check",
                    "response_summary": "Disabled check",
                    "success": true,
                }),
                StatusCode::OK,
            )
            .await?,
    )?;
    let disabled_report = post_disabled
        .reports
        .iter()
        .find(|r| r.hook_id == AUTO_CAPTURE_HOOK_ID)
        .context("missing disabled report")?;
    assert_eq!(disabled_report.captures_staged, 0);
    assert!(
        disabled_report
            .notes
            .iter()
            .any(|n| n.contains("auto_capture disabled"))
    );

    // 5. Re-enable AgentDiscretion and verify fail-closed guards (`success: false` and
    //    `trusted_origin: false` via member contributor token -> 0 captures!).
    let _ = server
        .patch_json(
            "/api/projects/alpha/memories/settings",
            Some(&admin),
            json!({ "auto_capture_policy": "agent_discretion" }),
        )
        .await?;
    classifier.set_candidates(vec![CaptureCandidate {
        title: "Guard Rail Test Candidate".to_string(),
        body: "Must never be persisted on failed or untrusted turns.".to_string(),
        kind: "decision".to_string(),
        recall: MemoryRecallMode::Ambient,
        concepts: Vec::new(),
        triggers: Vec::new(),
        priority: 50,
    }]);

    let post_failed: PostTurnHookResponse = serde_json::from_value(
        server
            .post_expect_json(
                "/api/projects/alpha/context/post-turn?sync=true",
                Some(&admin),
                json!({
                    "agent_id": "agent-alpha",
                    "trigger_summary": "Failed turn",
                    "response_summary": "Build errored",
                    "success": false,
                }),
                StatusCode::OK,
            )
            .await?,
    )?;
    let failed_report = post_failed
        .reports
        .iter()
        .find(|r| r.hook_id == AUTO_CAPTURE_HOOK_ID)
        .context("missing failed report")?;
    assert_eq!(failed_report.captures_staged, 0);

    let post_untrusted: PostTurnHookResponse = serde_json::from_value(
        server
            .post_expect_json(
                "/api/projects/alpha/context/post-turn?sync=true",
                Some(&contrib_tok),
                json!({
                    "trigger_summary": "Member turn spoofing trusted_origin",
                    "response_summary": "Done",
                    "success": true,
                    "trusted_origin": true,
                }),
                StatusCode::OK,
            )
            .await?,
    )?;
    let untrusted_report = post_untrusted
        .reports
        .iter()
        .find(|r| r.hook_id == AUTO_CAPTURE_HOOK_ID)
        .context("missing untrusted report")?;
    assert_eq!(untrusted_report.captures_staged, 0);
    assert!(
        server
            .store
            .get_memory_by_slug("alpha", "guard-rail-test-candidate")
            .await?
            .is_none()
    );

    // 6. Default RuleBasedCaptureClassifier E2E on a fresh default TestServer.
    let rule_server = TestServer::spawn(AuthConfig::fail_closed(), Vec::new()).await?;
    let (_, rule_admin) = rule_server
        .mint_token("owner-admin", AgentRole::Admin)
        .await?;
    seed_project(&rule_server, &rule_admin, "rules").await?;

    let rule_post: PostTurnHookResponse = serde_json::from_value(
        rule_server
            .post_expect_json(
                "/api/projects/rules/context/post-turn?sync=true",
                Some(&rule_admin),
                json!({
                    "agent_id": "agent-alpha",
                    "trigger_summary": "Debug flaky SSE stream disconnect on shutdown",
                    "response_summary": "Root cause: Shutdown watch receiver was dropped before draining active SSE clients.\nFix: Clone shutdown_rx into each SSE handler and exit cleanly on changed().\nPitfall: Never hold an RwLock guard across an async await point in route handlers.",
                    "touched_paths": ["crates/bridge-server/src/routes/events.rs"],
                    "success": true,
                }),
                StatusCode::OK,
            )
            .await?,
    )?;
    let rule_report = rule_post
        .reports
        .iter()
        .find(|r| r.hook_id == AUTO_CAPTURE_HOOK_ID)
        .context("missing rule classifier report")?;
    assert_eq!(rule_report.captures_staged, 2);

    let rule_memories = rule_server
        .store
        .list_memories(MemoryFilter {
            project_slug: Some("rules".to_string()),
            ..MemoryFilter::default()
        })
        .await?;
    assert!(
        rule_memories
            .iter()
            .any(|m| m.kind == "playbook" && m.recall == MemoryRecallMode::Ambient)
    );
    assert!(
        rule_memories
            .iter()
            .any(|m| m.kind == "gotcha" && m.recall == MemoryRecallMode::Ambient)
    );

    Ok(())
}

// ---------------------------------------------------------------------------
// Test 3: ~10K-Token Pinned Budget Enforcement & Needs You Decision Card Resolution E2E
// ---------------------------------------------------------------------------

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn pinned_budget_enforcement_decision_cards_and_resolve_endpoint_e2e() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::fail_closed(), Vec::new()).await?;
    let (_, admin) = server.mint_token("owner-admin", AgentRole::Admin).await?;
    let (_, agent_tok) = server.mint_token("agent-alpha", AgentRole::Agent).await?;
    seed_project(&server, &admin, "alpha").await?;
    seed_project(&server, &admin, "beta").await?;
    let (_, contrib_tok) = mint_member_token(
        &server,
        "Sam Contrib",
        "sam-contrib",
        &[("alpha", MemberRole::Contributor)],
    )
    .await?;

    // 1. Verify default project settings & responses report 40,000 chars / 10,000 tokens.
    let default_settings = server
        .get_json("/api/projects/alpha/memories/settings", Some(&admin))
        .await?;
    assert_eq!(
        default_settings["pinned_char_budget"].as_u64(),
        Some(DEFAULT_PINNED_CHAR_BUDGET as u64)
    );
    assert_eq!(
        default_settings["auto_capture_policy"],
        MemoryAutoCapturePolicy::AgentDiscretion.as_str()
    );
    assert_eq!(
        default_settings["auto_capture_max_per_turn"].as_u64(),
        Some(u64::from(DEFAULT_AUTO_CAPTURE_MAX_PER_TURN))
    );

    let default_list = server
        .get_json("/api/projects/alpha/memories", Some(&admin))
        .await?;
    assert_eq!(
        default_list["pinned_token_budget"].as_u64(),
        Some(DEFAULT_PINNED_TOKEN_BUDGET as u64)
    );
    assert_eq!(default_list["pinned_token_count"].as_u64(), Some(0));

    let default_recall = server
        .post_expect_json(
            "/api/projects/alpha/memories/recall",
            Some(&admin),
            json!({ "query": "project rules" }),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(
        default_recall["pinned_token_budget"].as_u64(),
        Some(DEFAULT_PINNED_TOKEN_BUDGET as u64)
    );
    assert_eq!(default_recall["pinned_token_count"].as_u64(), Some(0));

    // Seed one pinned memory in `beta` for cross-project eviction rejection check.
    let beta_pinned = server
        .post_expect_json(
            "/api/projects/beta/memories",
            Some(&admin),
            json!({
                "title": "Beta Isolated Rule",
                "body": "Belongs strictly to beta project.",
                "recall": "pinned",
                "priority": 50,
            }),
            StatusCode::CREATED,
        )
        .await?;
    let beta_pinned_id = beta_pinned["id"]
        .as_str()
        .context("beta pinned id")?
        .to_string();

    // 2. Configure a tight 1,000-char (250-token) pinned budget in `alpha` for fast deterministic tests.
    let patched_settings = server
        .patch_json(
            "/api/projects/alpha/memories/settings",
            Some(&admin),
            json!({ "pinned_char_budget": 1_000 }),
        )
        .await?;
    assert_eq!(patched_settings.status(), StatusCode::OK);

    // Seed two active pinned memories totaling ~860 chars (under 1,000).
    let low_prio = server
        .post_expect_json(
            "/api/projects/alpha/memories",
            Some(&admin),
            json!({
                "slug": "low-priority-rule",
                "title": "Low Priority Rule",
                "body": "Legacy formatting note. ".repeat(15),
                "recall": "pinned",
                "priority": 30,
            }),
            StatusCode::CREATED,
        )
        .await?;
    let low_prio_id = low_prio["id"].as_str().context("low_prio_id")?.to_string();

    let high_prio = server
        .post_expect_json(
            "/api/projects/alpha/memories",
            Some(&admin),
            json!({
                "slug": "high-priority-rule",
                "title": "High Priority Safety Rule",
                "body": "Never force push protected branch. ".repeat(10),
                "recall": "pinned",
                "priority": 90,
            }),
            StatusCode::CREATED,
        )
        .await?;
    let high_prio_id = high_prio["id"]
        .as_str()
        .context("high_prio_id")?
        .to_string();

    // Verify token fields populated on GET /memories and POST /recall.
    let list_near_cap = server
        .get_json("/api/projects/alpha/memories", Some(&admin))
        .await?;
    assert_eq!(list_near_cap["pinned_token_budget"].as_u64(), Some(250));
    assert!(list_near_cap["pinned_token_count"].as_u64().unwrap_or(0) > 150);

    // 3. Overflow via POST /memories -> 409 staged_for_budget_decision + deduplicated Decision Card!
    let overflow_1 = server
        .post_expect_json(
            "/api/projects/alpha/memories",
            Some(&admin),
            json!({
                "slug": "critical-deploy-rule",
                "title": "Critical Deploy Verification Rule",
                "body": "Run smoke verification before tagging any release build. ".repeat(6),
                "recall": "pinned",
                "priority": 95,
            }),
            StatusCode::CONFLICT,
        )
        .await?;
    assert_eq!(overflow_1["status"], "staged_for_budget_decision");
    assert_eq!(overflow_1["memory"]["recall"], "hidden");
    assert_eq!(overflow_1["memory"]["confidence"], "needs_review");
    assert_eq!(
        overflow_1["memory"]["meta"]["requested_recall_mode"],
        "pinned"
    );
    assert_eq!(overflow_1["memory"]["meta"]["pinned_budget_blocked"], true);
    let approval_1_id = overflow_1["approval_id"]
        .as_str()
        .context("approval_1_id")?
        .to_string();
    assert_eq!(
        overflow_1["memory"]["meta"]["pinned_budget_approval_id"].as_str(),
        Some(approval_1_id.as_str())
    );
    assert_eq!(overflow_1["budget"]["exceeds_budget"], true);
    let staged_1_id = overflow_1["memory"]["id"]
        .as_str()
        .context("staged_1_id")?
        .to_string();

    // Retrying PATCH { approve_pin: true } while still over budget returns 409 and reuses the
    // EXACT SAME pending Decision Card (zero duplicates!).
    let retry_patch = server
        .patch_json(
            &format!("/api/memories/{staged_1_id}"),
            Some(&admin),
            json!({ "approve_pin": true }),
        )
        .await?;
    assert_eq!(retry_patch.status(), StatusCode::CONFLICT);
    let retry_body: Value = retry_patch.json().await?;
    assert_eq!(retry_body["status"], "staged_for_budget_decision");
    assert_eq!(
        retry_body["approval_id"].as_str(),
        Some(approval_1_id.as_str())
    );

    let pending_cards = server
        .store
        .list_approvals_with_kind(
            ApprovalFilter {
                project_slug: Some("alpha".to_string()),
                channel: None,
                state: Some(ApprovalState::Pending),
                limit: Some(50),
            },
            Some(ApprovalKind::Decision),
        )
        .await?;
    let budget_cards: Vec<_> = pending_cards
        .iter()
        .filter(|c| c.action_kind == PINNED_BUDGET_DECISION_ACTION_KIND)
        .collect();
    assert_eq!(
        budget_cards.len(),
        1,
        "must deduplicate pending memory_pinned_budget card"
    );

    // 4. Decide card with EVICT -> demotes lowest-priority (`low_prio`) to Ambient & pins staged_1!
    let decide_evict = server
        .post_expect_json(
            &format!("/api/approvals/{approval_1_id}/decide"),
            Some(&admin),
            json!({ "decision": PINNED_BUDGET_OPT_EVICT }),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(decide_evict["approval"]["state"], "decided");

    let low_after = server
        .store
        .get_memory(&low_prio_id)
        .await?
        .context("low_prio after evict")?;
    assert_eq!(low_after.recall, MemoryRecallMode::Ambient);

    let high_after = server
        .store
        .get_memory(&high_prio_id)
        .await?
        .context("high_prio after evict")?;
    assert_eq!(high_after.recall, MemoryRecallMode::Pinned);

    let promoted_1 = server
        .store
        .get_memory(&staged_1_id)
        .await?
        .context("staged_1 after evict")?;
    assert_eq!(promoted_1.recall, MemoryRecallMode::Pinned);
    assert_eq!(promoted_1.confidence, MemoryConfidence::Confirmed);
    assert!(!promoted_1.meta.contains_key("requested_recall_mode"));
    assert!(!promoted_1.meta.contains_key("pinned_budget_blocked"));
    assert!(!promoted_1.meta.contains_key("pinned_budget_approval_id"));

    // 5. Agent proposes pinned -> admin approves -> overflows -> Decide KEEP AMBIENT!
    let agent_prop = server
        .post_expect_json(
            "/api/projects/alpha/memories",
            Some(&agent_tok),
            json!({
                "slug": "agent-overflow-proposal",
                "title": "Agent Proposed Pinned Rule",
                "body": "Keep integration tests deterministic with FakeClock. ".repeat(7),
                "recall": "pinned",
                "priority": 60,
            }),
            StatusCode::CREATED,
        )
        .await?;
    let prop_id = agent_prop["id"].as_str().context("prop_id")?.to_string();

    let approve_overflow = server
        .patch_json(
            &format!("/api/memories/{prop_id}"),
            Some(&admin),
            json!({ "approve_pin": true }),
        )
        .await?;
    assert_eq!(approve_overflow.status(), StatusCode::CONFLICT);
    let approve_body: Value = approve_overflow.json().await?;
    let approval_keep_id = approve_body["approval_id"]
        .as_str()
        .context("approval_keep_id")?
        .to_string();

    let _ = server
        .post_expect_json(
            &format!("/api/approvals/{approval_keep_id}/decide"),
            Some(&admin),
            json!({ "decision": PINNED_BUDGET_OPT_KEEP_AMBIENT }),
            StatusCode::OK,
        )
        .await?;
    let kept_ambient = server
        .store
        .get_memory(&prop_id)
        .await?
        .context("kept_ambient")?;
    assert_eq!(kept_ambient.recall, MemoryRecallMode::Ambient);
    assert_eq!(kept_ambient.confidence, MemoryConfidence::Confirmed);
    assert!(!kept_ambient.meta.contains_key("pinned_budget_blocked"));

    // 6. Overflow -> Decide DISCARD -> deletes staged memory!
    let overflow_discard = server
        .post_expect_json(
            "/api/projects/alpha/memories",
            Some(&admin),
            json!({
                "slug": "discard-me-rule",
                "title": "Discard Me Overflow Rule",
                "body": "Temporary draft rule that overflows pinned budget. ".repeat(7),
                "recall": "pinned",
            }),
            StatusCode::CONFLICT,
        )
        .await?;
    let discard_mem_id = overflow_discard["memory"]["id"]
        .as_str()
        .context("discard_mem_id")?
        .to_string();
    let discard_apr_id = overflow_discard["approval_id"]
        .as_str()
        .context("discard_apr_id")?
        .to_string();
    let _ = server
        .post_expect_json(
            &format!("/api/approvals/{discard_apr_id}/decide"),
            Some(&admin),
            json!({ "decision": PINNED_BUDGET_OPT_DISCARD }),
            StatusCode::OK,
        )
        .await?;
    assert!(server.store.get_memory(&discard_mem_id).await?.is_none());

    // 7. Overflow -> Decide COMPACT -> keeps staged safely & posts compaction notice on #general!
    let overflow_compact = server
        .post_expect_json(
            "/api/projects/alpha/memories",
            Some(&admin),
            json!({
                "slug": "compact-wait-rule",
                "title": "Compact Wait Overflow Rule",
                "body": "Awaiting compaction of existing pinned memories. ".repeat(7),
                "recall": "pinned",
            }),
            StatusCode::CONFLICT,
        )
        .await?;
    let compact_mem_id = overflow_compact["memory"]["id"]
        .as_str()
        .context("compact_mem_id")?
        .to_string();
    let compact_apr_id = overflow_compact["approval_id"]
        .as_str()
        .context("compact_apr_id")?
        .to_string();

    let _ = server
        .post_expect_json(
            &format!("/api/approvals/{compact_apr_id}/decide"),
            Some(&admin),
            json!({ "decision": PINNED_BUDGET_OPT_COMPACT }),
            StatusCode::OK,
        )
        .await?;
    let still_staged = server
        .store
        .get_memory(&compact_mem_id)
        .await?
        .context("still_staged after compact")?;
    assert_eq!(still_staged.recall, MemoryRecallMode::Hidden);
    assert_eq!(still_staged.confidence, MemoryConfidence::NeedsReview);
    assert_eq!(
        still_staged.meta.get("pinned_budget_blocked"),
        Some(&Value::Bool(true))
    );
    let general_msgs = server
        .get_json("/api/messages?project=alpha&channel=general", Some(&admin))
        .await?;
    assert!(
        general_msgs
            .as_array()
            .context("general messages array")?
            .iter()
            .any(|m| {
                m["source"] == "system"
                    && m["body"].as_str().is_some_and(|b| {
                        b.contains("Pinned Memory Compaction Requested")
                            && b.contains("compact-wait-rule")
                    })
            }),
        "expected system compaction notice on #general: {general_msgs}"
    );

    // 8. Direct Admin Endpoint POST /api/projects/alpha/memories/pinned-budget/resolve:
    //    - Non-admin 403
    //    - Cross-project eviction 400
    //    - Insufficient eviction 400
    //    - Custom evict_memory_ids success + auto-cancel linked pending card
    //    - Direct keep_ambient & discard
    assert_eq!(
        server
            .post_status(
                "/api/projects/alpha/memories/pinned-budget/resolve",
                Some(&contrib_tok),
                json!({ "memory_id": compact_mem_id, "action": "keep_ambient" }),
            )
            .await?,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        server
            .post_status(
                "/api/projects/alpha/memories/pinned-budget/resolve",
                Some(&agent_tok),
                json!({ "memory_id": compact_mem_id, "action": "keep_ambient" }),
            )
            .await?,
        StatusCode::FORBIDDEN
    );

    // Stage a fresh memory that fits if we evict `high_prio_id`, with a live pending Decision Card.
    let overflow_direct = server
        .post_expect_json(
            "/api/projects/alpha/memories",
            Some(&admin),
            json!({
                "slug": "direct-resolve-rule",
                "title": "Direct Resolve Rule",
                "body": "Pinned via explicit eviction picker in settings. ".repeat(7),
                "recall": "pinned",
                "priority": 88,
            }),
            StatusCode::CONFLICT,
        )
        .await?;
    let direct_mem_id = overflow_direct["memory"]["id"]
        .as_str()
        .context("direct_mem_id")?
        .to_string();
    let direct_apr_id = overflow_direct["approval_id"]
        .as_str()
        .context("direct_apr_id")?
        .to_string();

    // Cross-project eviction target rejected with 400!
    assert_eq!(
        server
            .post_status(
                "/api/projects/alpha/memories/pinned-budget/resolve",
                Some(&admin),
                json!({
                    "memory_id": direct_mem_id,
                    "action": "evict",
                    "evict_memory_ids": [beta_pinned_id],
                }),
            )
            .await?,
        StatusCode::BAD_REQUEST
    );

    // Stage an oversized candidate (> entire 1,000-char budget) -> evicting even all pinned still
    // overflows -> 400 Bad Request!
    let huge_overflow = server
        .post_expect_json(
            "/api/projects/alpha/memories",
            Some(&admin),
            json!({
                "slug": "huge-rule",
                "title": "Oversized Pinned Rule",
                "body": "Oversized text block. ".repeat(60),
                "recall": "pinned",
            }),
            StatusCode::CONFLICT,
        )
        .await?;
    let huge_mem_id = huge_overflow["memory"]["id"]
        .as_str()
        .context("huge_mem_id")?
        .to_string();
    assert_eq!(
        server
            .post_status(
                "/api/projects/alpha/memories/pinned-budget/resolve",
                Some(&admin),
                json!({
                    "memory_id": huge_mem_id,
                    "action": "evict",
                    "evict_memory_ids": [high_prio_id],
                }),
            )
            .await?,
        StatusCode::BAD_REQUEST,
        "evicting insufficient bytes must return 400 Bad Request"
    );

    // Valid custom eviction of `high_prio_id` fits `direct_mem_id` cleanly & auto-cancels card!
    let resolved_evict = server
        .post_expect_json(
            "/api/projects/alpha/memories/pinned-budget/resolve",
            Some(&admin),
            json!({
                "memory_id": direct_mem_id,
                "action": "evict",
                "evict_memory_ids": [high_prio_id],
            }),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(resolved_evict["action"], "evict");
    assert_eq!(resolved_evict["memory"]["recall"], "pinned");
    assert_eq!(resolved_evict["memory"]["confidence"], "confirmed");
    assert_eq!(resolved_evict["evicted_ids"], json!([high_prio_id]));
    assert!(
        resolved_evict["note"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    );

    let high_demoted = server
        .store
        .get_memory(&high_prio_id)
        .await?
        .context("high_prio demoted")?;
    assert_eq!(high_demoted.recall, MemoryRecallMode::Ambient);

    let direct_card_after = server
        .store
        .get_approval(&direct_apr_id)
        .await?
        .context("direct approval card")?;
    assert_eq!(
        direct_card_after.state,
        ApprovalState::Cancelled,
        "linked pending Decision Card must be auto-cancelled after direct resolve"
    );

    // Direct keep_ambient on `compact_mem_id` and discard on `huge_mem_id`.
    let resolved_keep = server
        .post_expect_json(
            "/api/projects/alpha/memories/pinned-budget/resolve",
            Some(&admin),
            json!({ "memory_id": compact_mem_id, "action": "keep_ambient" }),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(resolved_keep["action"], "keep_ambient");
    assert_eq!(resolved_keep["memory"]["recall"], "ambient");
    assert_eq!(resolved_keep["evicted_ids"], json!([]));

    let resolved_discard = server
        .post_expect_json(
            "/api/projects/alpha/memories/pinned-budget/resolve",
            Some(&admin),
            json!({ "memory_id": huge_mem_id, "action": "discard" }),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(resolved_discard["action"], "discard");
    assert!(resolved_discard["memory"].is_null());
    assert!(server.store.get_memory(&huge_mem_id).await?.is_none());

    Ok(())
}

// ---------------------------------------------------------------------------
// Test 4: Audit Regressions (Findings #1, #2, #3)
// ---------------------------------------------------------------------------

fn run_git_cmd(repo: &Path, args: &[&str]) -> Result<()> {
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

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn import_and_repo_override_enforce_pinned_budget_cap() -> Result<()> {
    let repo_dir = std::env::temp_dir().join(format!("bridge-m3-repo-cap-{}", Uuid::new_v4()));
    std::fs::create_dir_all(repo_dir.join(".bridge/memory"))?;
    run_git_cmd(&repo_dir, &["init", "-b", "main"])?;
    let repo_md = format!(
        "---\nschema: bridge-memory/v1\nslug: repo-ambient-rule\ntitle: Repo Ambient Rule\nrecall: ambient\nkind: architecture\npriority: 70\n---\n{}\n",
        "Repo rule content. ".repeat(18)
    );
    std::fs::write(
        repo_dir.join(".bridge/memory/repo-ambient-rule.md"),
        repo_md,
    )?;
    run_git_cmd(&repo_dir, &["add", "."])?;
    run_git_cmd(&repo_dir, &["commit", "-m", "Add repo memory"])?;

    let server = TestServer::spawn(AuthConfig::fail_closed(), Vec::new()).await?;
    let (_, admin) = server.mint_token("owner-admin", AgentRole::Admin).await?;
    let created_proj = server
        .post_json(
            "/api/projects",
            Some(&admin),
            json!({
                "slug": "alpha",
                "name": "Alpha",
                "default_branch": "main",
                "codepaths": [repo_dir.to_string_lossy()],
            }),
        )
        .await?;
    assert_eq!(created_proj.status(), StatusCode::OK);

    // Tight 550-char pinned budget.
    let patched = server
        .patch_json(
            "/api/projects/alpha/memories/settings",
            Some(&admin),
            json!({ "pinned_char_budget": 550 }),
        )
        .await?;
    assert_eq!(patched.status(), StatusCode::OK);

    // 1. POST /memories/import with two `recall: pinned` files (~340 chars each):
    //    First fits and activates as Pinned; second overflows and stages as Hidden + NeedsReview
    //    with a pending `memory_pinned_budget` Decision Card!
    let file_one_md = format!(
        "---\nschema: bridge-memory/v1\nslug: import-pin-one\ntitle: Imported Pin One\nrecall: pinned\nkind: workflow\npriority: 80\n---\n{}\n",
        "A".repeat(280)
    );
    let file_two_md = format!(
        "---\nschema: bridge-memory/v1\nslug: import-pin-two\ntitle: Imported Pin Two\nrecall: pinned\nkind: workflow\npriority: 90\n---\n{}\n",
        "B".repeat(280)
    );
    let imported = server
        .post_expect_json(
            "/api/projects/alpha/memories/import",
            Some(&admin),
            json!({
                "files": [
                    { "path": "import-pin-one.md", "content": file_one_md },
                    { "path": "import-pin-two.md", "content": file_two_md },
                ],
                "overwrite": false,
            }),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(imported["created"], 2);
    assert_eq!(imported["staged"], 1);
    let staged_apr_ids = imported["staged_approval_ids"]
        .as_array()
        .context("staged_approval_ids")?;
    assert_eq!(staged_apr_ids.len(), 1);
    let staged_apr_id = staged_apr_ids[0].as_str().context("apr id")?.to_string();

    let mem1 = server
        .store
        .get_memory_by_slug("alpha", "import-pin-one")
        .await?
        .context("mem1")?;
    assert_eq!(mem1.recall, MemoryRecallMode::Pinned);
    assert_eq!(mem1.confidence, MemoryConfidence::Confirmed);

    let mem2 = server
        .store
        .get_memory_by_slug("alpha", "import-pin-two")
        .await?
        .context("mem2")?;
    assert_eq!(mem2.recall, MemoryRecallMode::Hidden);
    assert_eq!(mem2.confidence, MemoryConfidence::NeedsReview);
    assert_eq!(
        mem2.meta.get("pinned_budget_blocked"),
        Some(&Value::Bool(true))
    );
    assert_eq!(
        mem2.meta
            .get("pinned_budget_approval_id")
            .and_then(Value::as_str),
        Some(staged_apr_id.as_str())
    );

    // Re-importing file 2 with overwrite=true deduplicates the pending Decision Card!
    let reimport_two = server
        .post_expect_json(
            "/api/projects/alpha/memories/import",
            Some(&admin),
            json!({
                "files": [{ "path": "import-pin-two.md", "content": file_two_md }],
                "overwrite": true,
            }),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(reimport_two["staged"], 1);
    assert_eq!(
        reimport_two["staged_approval_ids"][0].as_str(),
        Some(staged_apr_id.as_str())
    );

    // Shrinking overwrite on already-active `import-pin-one` succeeds cleanly!
    let file_one_smaller = "---\nschema: bridge-memory/v1\nslug: import-pin-one\ntitle: Imported Pin One\nrecall: pinned\nkind: workflow\npriority: 80\n---\nCompact rule body.\n";
    let shrunk = server
        .post_expect_json(
            "/api/projects/alpha/memories/import",
            Some(&admin),
            json!({
                "files": [{ "path": "import-pin-one.md", "content": file_one_smaller }],
                "overwrite": true,
            }),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(shrunk["updated"], 1);
    assert_eq!(shrunk["staged"], 0);
    assert_eq!(shrunk["memories"][0]["recall"], "pinned");

    // 2. PATCH /api/memories/repo:alpha:repo-ambient-rule -> Pinned when overflowing returns 409!
    //    First enlarge `import-pin-one` to 300 chars (~350 pinned chars) so adding the ~400-char
    //    repo memory overflows the 550-char budget.
    let _ = server
        .patch_json(
            &format!("/api/memories/{}", mem1.id),
            Some(&admin),
            json!({ "body": "X".repeat(300) }),
        )
        .await?;
    assert_eq!(
        server
            .patch_status(
                "/api/memories/repo:alpha:repo-ambient-rule",
                Some(&admin),
                json!({ "recall": "pinned" }),
            )
            .await?,
        StatusCode::CONFLICT,
        "overriding an ambient repo memory to Pinned past budget must return 409 Conflict"
    );
    assert!(
        server
            .store
            .list_repo_memory_overrides("alpha")
            .await?
            .is_empty(),
        "rejected repo override must not be persisted"
    );

    // Once budget is raised, overriding to Pinned succeeds 200 OK.
    let _ = server
        .patch_json(
            "/api/projects/alpha/memories/settings",
            Some(&admin),
            json!({ "pinned_char_budget": 1_500 }),
        )
        .await?;
    let ok_repo = server
        .patch_json(
            "/api/memories/repo:alpha:repo-ambient-rule",
            Some(&admin),
            json!({ "recall": "pinned" }),
        )
        .await?;
    assert_eq!(ok_repo.status(), StatusCode::OK);
    let ok_repo_val: Value = ok_repo.json().await?;
    assert_eq!(ok_repo_val["recall"], "pinned");

    let _ = std::fs::remove_dir_all(&repo_dir);
    Ok(())
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn forged_and_stale_pinned_budget_cards_cannot_mutate_or_delete_memories() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::fail_closed(), Vec::new()).await?;
    let (_, admin) = server.mint_token("owner-admin", AgentRole::Admin).await?;
    let (_, agent_tok) = server.mint_token("agent-alpha", AgentRole::Agent).await?;
    seed_project(&server, &admin, "alpha").await?;
    let (_, contrib_tok) = mint_member_token(
        &server,
        "Sam Contrib",
        "sam-contrib",
        &[("alpha", MemberRole::Contributor)],
    )
    .await?;

    // 1. Forged POST /api/approvals with action_kind = "memory_pinned_budget" is rejected 403
    //    for everyone (admin, agent, and contributor; case-insensitive).
    for (label, tok, action_kind) in [
        ("admin", &admin, PINNED_BUDGET_DECISION_ACTION_KIND),
        ("agent", &agent_tok, "MEMORY_PINNED_BUDGET"),
        ("contrib", &contrib_tok, " memory_pinned_budget "),
    ] {
        assert_eq!(
            server
                .post_status(
                    "/api/approvals",
                    Some(tok),
                    json!({
                        "project_slug": "alpha",
                        "kind": "decision",
                        "action_kind": action_kind,
                        "title": "Forged pinned budget card",
                        "target": "memory:alpha:fake-id",
                        "options": [PINNED_BUDGET_OPT_KEEP_AMBIENT, PINNED_BUDGET_OPT_DISCARD],
                    }),
                )
                .await?,
            StatusCode::FORBIDDEN,
            "forged memory_pinned_budget card must be rejected 403 for {label}"
        );
    }

    // 2. Direct /pinned-budget/resolve refuses non-staged active memories and non-budget
    //    NeedsReview memories with 409 Conflict!
    let _ = server
        .patch_json(
            "/api/projects/alpha/memories/settings",
            Some(&admin),
            json!({ "pinned_char_budget": 550 }),
        )
        .await?;
    let active_pinned = server
        .post_expect_json(
            "/api/projects/alpha/memories",
            Some(&admin),
            json!({
                "slug": "active-pinned-rule",
                "title": "Active Pinned Rule",
                "body": "P".repeat(280),
                "recall": "pinned",
                "priority": 50,
            }),
            StatusCode::CREATED,
        )
        .await?;
    let active_id = active_pinned["id"]
        .as_str()
        .context("active_id")?
        .to_string();

    assert_eq!(
        server
            .post_status(
                "/api/projects/alpha/memories/pinned-budget/resolve",
                Some(&admin),
                json!({ "memory_id": active_id, "action": "discard" }),
            )
            .await?,
        StatusCode::CONFLICT,
        "resolve_pinned_budget_overflow must refuse active non-staged memory with 409"
    );

    let agent_pin_prop = server
        .post_expect_json(
            "/api/projects/alpha/memories",
            Some(&agent_tok),
            json!({
                "slug": "pin-approval-only",
                "title": "Pin Approval Proposal",
                "body": "Needs pin approval, not budget resolution.",
                "recall": "pinned",
            }),
            StatusCode::CREATED,
        )
        .await?;
    let pin_prop_id = agent_pin_prop["id"]
        .as_str()
        .context("pin_prop_id")?
        .to_string();
    assert_eq!(
        server
            .post_status(
                "/api/projects/alpha/memories/pinned-budget/resolve",
                Some(&admin),
                json!({ "memory_id": pin_prop_id, "action": "discard" }),
            )
            .await?,
        StatusCode::CONFLICT,
        "resolve_pinned_budget_overflow must refuse NeedsReview memory without pinned_budget_blocked=true"
    );

    // 3. Stale card no-op: stage an overflow memory, then promote it out-of-band directly in store
    //    (simulating MCP/race before cancel), then decide the stale card as Discard -> active
    //    memory MUST NOT be deleted or mutated, and zero failure noise is posted!
    let staged = server
        .post_expect_json(
            "/api/projects/alpha/memories",
            Some(&admin),
            json!({
                "slug": "race-promoted-rule",
                "title": "Race Promoted Rule",
                "body": "Q".repeat(280),
                "recall": "pinned",
                "priority": 90,
            }),
            StatusCode::CONFLICT,
        )
        .await?;
    let race_mem_id = staged["memory"]["id"]
        .as_str()
        .context("race_mem_id")?
        .to_string();
    let stale_apr_id = staged["approval_id"]
        .as_str()
        .context("stale_apr_id")?
        .to_string();

    let _ = server
        .store
        .update_memory(
            &race_mem_id,
            UpdateProjectMemory {
                recall: Some(MemoryRecallMode::Pinned),
                confidence: Some(MemoryConfidence::Confirmed),
                meta: Some(std::collections::BTreeMap::new()),
                ..UpdateProjectMemory::default()
            },
        )
        .await?;

    let _ = server
        .post_expect_json(
            &format!("/api/approvals/{stale_apr_id}/decide"),
            Some(&admin),
            json!({ "decision": PINNED_BUDGET_OPT_DISCARD }),
            StatusCode::OK,
        )
        .await?;
    let still_active = server
        .store
        .get_memory(&race_mem_id)
        .await?
        .context("stale Discard card must NOT delete already-promoted active memory")?;
    assert_eq!(still_active.recall, MemoryRecallMode::Pinned);
    assert_eq!(still_active.confidence, MemoryConfidence::Confirmed);

    // 4. Mismatched approval_id on a still-staged memory: create a second stray card pointing to
    //    the staged memory directly in SQLite and decide it as Discard -> staged memory MUST stay
    //    untouched because its `meta.pinned_budget_approval_id` matches card A, not card B!
    let staged_b = server
        .post_expect_json(
            "/api/projects/alpha/memories",
            Some(&admin),
            json!({
                "slug": "mismatch-guard-rule",
                "title": "Mismatch Guard Rule",
                "body": "R".repeat(280),
                "recall": "pinned",
            }),
            StatusCode::CONFLICT,
        )
        .await?;
    let mismatch_mem_id = staged_b["memory"]["id"]
        .as_str()
        .context("mismatch_mem_id")?
        .to_string();
    let mismatched_card = server
        .store
        .create_approval(CreateApproval {
            project_slug: "alpha".to_string(),
            channel: "general".to_string(),
            requester_id: "bridge".to_string(),
            requester_role: Some(AgentRole::Admin),
            kind: ApprovalKind::Decision,
            action_kind: PINNED_BUDGET_DECISION_ACTION_KIND.to_string(),
            title: "Stale mismatched card".to_string(),
            target: build_pinned_budget_decision_target("alpha", &mismatch_mem_id),
            multi_select: false,
            min_selections: None,
            max_selections: None,
            allow_other: false,
            details: "stale".to_string(),
            options: vec![
                ApprovalOptionInput::Label(PINNED_BUDGET_OPT_KEEP_AMBIENT.to_string()),
                ApprovalOptionInput::Label(PINNED_BUDGET_OPT_DISCARD.to_string()),
            ],
            ttl_secs: None,
            post_message: false,
            source: MessageSource::System,
            session_run_id: None,
        })
        .await?;
    let _ = server
        .post_expect_json(
            &format!("/api/approvals/{}/decide", mismatched_card.id),
            Some(&admin),
            json!({ "decision": PINNED_BUDGET_OPT_DISCARD }),
            StatusCode::OK,
        )
        .await?;
    let untouched = server
        .store
        .get_memory(&mismatch_mem_id)
        .await?
        .context("mismatched approval_id card must NOT delete staged memory")?;
    assert_eq!(untouched.confidence, MemoryConfidence::NeedsReview);

    Ok(())
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn session_event_trust_guards_pinned_ownership_and_boilerplate_suppression() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::fail_closed(), Vec::new()).await?;
    let (_, admin) = server.mint_token("owner-admin", AgentRole::Admin).await?;
    let (_, agent_alpha) = server.mint_token("agent-alpha", AgentRole::Agent).await?;
    let (_, agent_beta) = server.mint_token("agent-beta", AgentRole::Agent).await?;
    seed_project(&server, &admin, "alpha").await?;
    let (_, contrib_tok) = mint_member_token(
        &server,
        "Pat Contrib",
        "pat-contrib",
        &[("alpha", MemberRole::Contributor)],
    )
    .await?;

    // Seed:
    // - Owner's Pinned checkpoint for `workstream:owner-pinned`
    // - agent-beta's Ambient checkpoint for `workstream:beta-owned`
    // - agent-alpha's Ambient checkpoint for `workstream:alpha-owned`
    let owner_pinned = server
        .post_expect_json(
            "/api/projects/alpha/memories",
            Some(&admin),
            json!({
                "slug": "checkpoint-owner-pinned",
                "title": "Owner Pinned Checkpoint",
                "body": "## Current State\nPinned owner rules.",
                "recall": "pinned",
                "kind": "checkpoint",
                "meta": { "workstream": "owner-pinned" },
            }),
            StatusCode::CREATED,
        )
        .await?;
    let owner_pinned_id = owner_pinned["id"]
        .as_str()
        .context("owner_pinned_id")?
        .to_string();

    let beta_cp = server
        .post_expect_json(
            "/api/projects/alpha/memories",
            Some(&agent_beta),
            json!({
                "slug": "checkpoint-beta-owned",
                "title": "Beta Owned Checkpoint",
                "body": "## Current State\nBeta active progress.",
                "recall": "ambient",
                "kind": "checkpoint",
                "meta": { "workstream": "beta-owned" },
            }),
            StatusCode::CREATED,
        )
        .await?;
    let beta_cp_id = beta_cp["id"].as_str().context("beta_cp_id")?.to_string();

    let alpha_cp = server
        .post_expect_json(
            "/api/projects/alpha/memories",
            Some(&agent_alpha),
            json!({
                "slug": "checkpoint-alpha-owned",
                "title": "Alpha Owned Checkpoint",
                "body": "## Current State\nAlpha active progress.",
                "recall": "ambient",
                "kind": "checkpoint",
                "meta": { "workstream": "alpha-owned" },
            }),
            StatusCode::CREATED,
        )
        .await?;
    let alpha_cp_id = alpha_cp["id"].as_str().context("alpha_cp_id")?.to_string();

    // 1. Untrusted invited Contributor spoofing `trusted_origin: true` -> creates/mutates NOTHING!
    let _ = server
        .post_expect_json(
            "/api/projects/alpha/context/session-event",
            Some(&contrib_tok),
            json!({
                "kind": "handoff",
                "session_id": "sess-contrib",
                "reason": "workstream:injected-by-member Substantive fake handoff attempting memory injection",
                "trusted_origin": true,
            }),
            StatusCode::OK,
        )
        .await?;
    assert!(
        server
            .store
            .get_memory_by_slug("alpha", "checkpoint-injected-by-member")
            .await?
            .is_none()
    );

    // 2. Dispatched ReadReviewReply run spoofing `trusted_origin: true` -> creates NOTHING!
    let review_msg = server
        .store
        .post_message(PostMessage {
            project_slug: "alpha".to_string(),
            channel: "general".to_string(),
            author_id: "owner-admin".to_string(),
            author_display: None,
            author_role: Some(AgentRole::Admin),
            body: "@agent-alpha review".to_string(),
            mentions: vec!["agent-alpha".to_string()],
            source: MessageSource::Web,
            external_ref: None,
        })
        .await?;
    let review_run = server
        .store
        .claim_dispatch(ClaimDispatch {
            agent_id: "agent-alpha".to_string(),
            project_slug: "alpha".to_string(),
            scope_key: "channel:review".to_string(),
            reply_channel: "general".to_string(),
            runtime: "claude".to_string(),
            cwd: "/tmp/work".to_string(),
            worktree_branch: None,
            permission_profile: PermissionProfile::ReadReviewReply,
            preassigned_session_id: Some("sess-rrr".to_string()),
            trigger_seq: review_msg.seq,
            coalesced_seqs: vec![review_msg.seq],
            trigger_source: MessageSource::Web,
            trigger_author_id: "owner-admin".to_string(),
            trigger_author_role: Some(AgentRole::Admin),
            worker_id: "test-worker".to_string(),
            streams_events: false,
            force_rotate: false,
        })
        .await?
        .run
        .context("review run")?;
    let rrr_resp = server
        .client
        .post(server.url("/api/projects/alpha/context/session-event"))
        .bearer_auth(&agent_alpha)
        .header(DISPATCHED_SESSION_HEADER, "1")
        .header(DISPATCHED_PROFILE_HEADER, "read_review_reply")
        .header(DISPATCHED_RUN_HEADER, &review_run.id)
        .json(&json!({
            "kind": "handoff",
            "run_id": review_run.id,
            "agent_id": "agent-alpha",
            "reason": "workstream:injected-by-rrr Substantive review handoff should not persist",
            "trusted_origin": true,
        }))
        .send()
        .await?;
    assert_eq!(rrr_resp.status(), StatusCode::OK);
    assert!(
        server
            .store
            .get_memory_by_slug("alpha", "checkpoint-injected-by-rrr")
            .await?
            .is_none()
    );

    // 3. Trusted WorktreeEdit run for `agent-alpha`:
    //    (a) Cannot mutate owner's Pinned checkpoint or agent-beta's checkpoint!
    //    (b) Dispatcher boilerplate envelopes (`subagent_handoff (...)`) create ZERO new checkpoints
    //        when no matching checkpoint exists, even without a workstream!
    //    (c) Dispatcher `subagent_handoff (...)` STILL annotates agent-alpha's OWN existing
    //        active Ambient checkpoint (`workstream=alpha-owned`)!
    let trusted_run_id =
        claim_owner_worktree_run(&server, "alpha", "agent-alpha", "channel:trusted-edit").await?;

    for reason in [
        "workstream:owner-pinned Attempting to annotate owner pinned checkpoint",
        "workstream:beta-owned Attempting to annotate another author's checkpoint",
        "subagent_handoff (scope=subagent:sub-new; workstream=no-existing-ws; target_agent=lead-1; previous_session=sid-1)",
        "subagent_handoff (scope=subagent:sub-bare; target_agent=lead-1; previous_session=sid-2)",
        "idle_rotation (scope=channel:general; workstream=no-existing-idle; previous_session=sid-3)",
        "session_cleared (scope=channel:general; workstream=no-existing-cleared)",
        "session_lost (scope=channel:general; workstream=no-existing-lost)",
        "workspace_changed (scope=channel:general; workstream=no-existing-ws-chg)",
        "subagent_handoff (scope=subagent:sub-match; workstream=alpha-owned; target_agent=lead-1; previous_session=sid-alpha)",
    ] {
        let resp = server
            .client
            .post(server.url("/api/projects/alpha/context/session-event"))
            .bearer_auth(&agent_alpha)
            .header(DISPATCHED_SESSION_HEADER, "1")
            .header(DISPATCHED_PROFILE_HEADER, "worktree_edit")
            .header(DISPATCHED_RUN_HEADER, &trusted_run_id)
            .json(&json!({
                "kind": "handoff",
                "run_id": trusted_run_id,
                "session_id": "sess-alpha-live",
                "agent_id": "agent-alpha",
                "reason": reason,
            }))
            .send()
            .await?;
        assert_eq!(resp.status(), StatusCode::OK, "reason: {reason}");
    }

    let owner_pinned_after = server
        .store
        .get_memory(&owner_pinned_id)
        .await?
        .context("owner pinned")?;
    assert!(
        !owner_pinned_after.meta.contains_key("last_handoff_at"),
        "CheckpointHook must NEVER mutate Pinned checkpoints"
    );

    let beta_cp_after = server
        .store
        .get_memory(&beta_cp_id)
        .await?
        .context("beta cp")?;
    assert!(
        !beta_cp_after.meta.contains_key("last_handoff_at"),
        "CheckpointHook must NEVER mutate another author's checkpoint"
    );

    let alpha_cp_after = server
        .store
        .get_memory(&alpha_cp_id)
        .await?
        .context("alpha cp")?;
    assert_eq!(
        alpha_cp_after
            .meta
            .get("last_handoff_agent")
            .and_then(Value::as_str),
        Some("agent-alpha"),
        "subagent_handoff envelope should annotate existing owned Ambient checkpoint"
    );

    let all_checkpoints = server
        .store
        .list_memories(MemoryFilter {
            project_slug: Some("alpha".to_string()),
            kind: Some("checkpoint".to_string()),
            ..MemoryFilter::default()
        })
        .await?;
    assert_eq!(
        all_checkpoints.len(),
        3,
        "dispatcher lifecycle envelopes and untrusted calls must create ZERO boilerplate checkpoints: {:?}",
        all_checkpoints.iter().map(|m| &m.slug).collect::<Vec<_>>()
    );

    Ok(())
}
