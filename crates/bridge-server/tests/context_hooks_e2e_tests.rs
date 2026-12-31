//! E2E Gate M2: Generic Context Lifecycle Hook Engine (`ContextHookRegistry`),
//! `MemoryRecallHook`, REST routes, RBAC, fail-closed `trusted_origin` derivation,
//! and per-run trace persistence & `subagent:` privacy.

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use async_trait::async_trait;
use bridge_core::{
    AgentRole, BridgeError, BridgeResult, BridgeStore, ClaimDispatch, Clock, CompleteDispatchRun,
    ContextHook, ContextInjection, CreateProjectMemory, CreateToken, DISPATCHED_PROFILE_HEADER,
    DISPATCHED_RUN_HEADER, DISPATCHED_SESSION_HEADER, DispatchRunState, FakeClock, HookPhase,
    HookRunStatus, HookTraceItem, MemberRole, MemoryRecallMode, MessageSource, PermissionProfile,
    PostMessage, PostTurnContext, PostTurnHookResponse, PostTurnReport, PreTurnContext,
    PreTurnHookResponse, ProjectHookDescriptor, ProjectHooksSettingsResponse,
    RunContextTraceResponse, SessionLifecycleEvent, SessionLifecycleKind, SessionState,
    UpdateProjectHookSetting, UpdateProjectMemorySettings, UpsertProject, l2_normalize,
};
use bridge_server::AuthConfig;
use bridge_server::context::{
    AUTO_CAPTURE_HOOK_ID, CHECKPOINT_HOOK_ID, ContextHookRegistry, MEMORY_RECALL_HOOK_ID,
    MemoryRecallHook,
};
use bridge_server::memory::{EmbeddingConfig, EmbeddingHealth, EmbeddingProvider, MemoryEngine};
use bridge_server::skill_engine::SKILL_TRIGGER_HOOK_ID;
use bridge_store::SqliteStore;
use common::TestServer;
use reqwest::StatusCode;
use serde_json::{Value, json};
use tokio::sync::Notify;
use uuid::Uuid;

// ---------------------------------------------------------------------------
// Deterministic test doubles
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
        if lower.contains("signing") || lower.contains("archive") || lower.contains("certificate") {
            vec[0] = 1.0;
        }
        if lower.contains("postgres") || lower.contains("migration") || lower.contains("rollback") {
            vec[1] = 1.0;
        }
        if lower.contains("cargo") || lower.contains("workspace") || lower.contains("clippy") {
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

enum FakePreTurnBehavior {
    Inject {
        section_tag: &'static str,
        content: String,
        cache_hit: bool,
        items: Vec<HookTraceItem>,
    },
    Skip,
    Error(String),
    Sleep(Duration),
}

struct FakeHook {
    id: &'static str,
    display_name: &'static str,
    phases: &'static [HookPhase],
    priority: u16,
    timeout: Duration,
    char_budget: usize,
    pre_behavior: FakePreTurnBehavior,
    pre_calls: AtomicUsize,
    post_contexts: Mutex<Vec<PostTurnContext>>,
    post_notify: Notify,
    session_events: Mutex<Vec<SessionLifecycleEvent>>,
}

impl FakeHook {
    fn pre_only(
        id: &'static str,
        priority: u16,
        timeout: Duration,
        char_budget: usize,
        pre_behavior: FakePreTurnBehavior,
    ) -> Self {
        Self {
            id,
            display_name: id,
            phases: &[HookPhase::PreTurn],
            priority,
            timeout,
            char_budget,
            pre_behavior,
            pre_calls: AtomicUsize::new(0),
            post_contexts: Mutex::new(Vec::new()),
            post_notify: Notify::new(),
            session_events: Mutex::new(Vec::new()),
        }
    }

    fn full_lifecycle(id: &'static str, section_tag: &'static str, content: &str) -> Self {
        Self {
            id,
            display_name: "Fake Observer Hook",
            phases: &[
                HookPhase::PreTurn,
                HookPhase::PostTurn,
                HookPhase::SessionEvent,
            ],
            priority: 80,
            timeout: Duration::from_millis(1_500),
            char_budget: 2_000,
            pre_behavior: FakePreTurnBehavior::Inject {
                section_tag,
                content: content.to_string(),
                cache_hit: false,
                items: vec![HookTraceItem {
                    item_id: "obs-1".to_string(),
                    title: "Observer hint".to_string(),
                    kind: "custom".to_string(),
                    score: Some(0.92),
                    reason: "matched test hook".to_string(),
                }],
            },
            pre_calls: AtomicUsize::new(0),
            post_contexts: Mutex::new(Vec::new()),
            post_notify: Notify::new(),
            session_events: Mutex::new(Vec::new()),
        }
    }

    fn pre_call_count(&self) -> usize {
        self.pre_calls.load(Ordering::SeqCst)
    }

    fn recorded_post_contexts(&self) -> Vec<PostTurnContext> {
        self.post_contexts
            .lock()
            .map_or_else(|_| Vec::new(), |g| g.clone())
    }

    fn recorded_session_events(&self) -> Vec<SessionLifecycleEvent> {
        self.session_events
            .lock()
            .map_or_else(|_| Vec::new(), |g| g.clone())
    }
}

#[async_trait]
impl ContextHook for FakeHook {
    fn id(&self) -> &'static str {
        self.id
    }

    fn display_name(&self) -> &'static str {
        self.display_name
    }

    fn description(&self) -> &'static str {
        "Deterministic test double hook."
    }

    fn phases(&self) -> &'static [HookPhase] {
        self.phases
    }

    fn default_priority(&self) -> u16 {
        self.priority
    }

    fn default_timeout(&self) -> Duration {
        self.timeout
    }

    fn default_char_budget(&self) -> usize {
        self.char_budget
    }

    async fn pre_turn(&self, _ctx: &PreTurnContext) -> BridgeResult<Option<ContextInjection>> {
        self.pre_calls.fetch_add(1, Ordering::SeqCst);
        match &self.pre_behavior {
            FakePreTurnBehavior::Inject {
                section_tag,
                content,
                cache_hit,
                items,
            } => Ok(Some(ContextInjection {
                hook_id: self.id.to_string(),
                section_tag: (*section_tag).to_string(),
                priority: self.priority,
                char_budget: self.char_budget,
                content: content.clone(),
                trace_items: items.clone(),
                cache_hit: *cache_hit,
                meta: json!({ "source": self.id }),
            })),
            FakePreTurnBehavior::Skip => Ok(None),
            FakePreTurnBehavior::Error(msg) => Err(BridgeError::Connector(msg.clone())),
            FakePreTurnBehavior::Sleep(dur) => {
                tokio::time::sleep(*dur).await;
                Ok(None)
            }
        }
    }

    async fn post_turn(&self, ctx: &PostTurnContext) -> BridgeResult<PostTurnReport> {
        if let Ok(mut guard) = self.post_contexts.lock() {
            guard.push(ctx.clone());
        }
        self.post_notify.notify_waiters();
        Ok(PostTurnReport {
            hook_id: self.id.to_string(),
            captures_staged: usize::from(ctx.trusted_origin),
            checkpoints_updated: 1,
            notes: vec![format!("trusted_origin={}", ctx.trusted_origin)],
        })
    }

    async fn on_session_event(&self, event: &SessionLifecycleEvent) -> BridgeResult<()> {
        if let Ok(mut guard) = self.session_events.lock() {
            guard.push(event.clone());
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Shared HTTP E2E helpers
// ---------------------------------------------------------------------------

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

struct ClaimRunSpec<'a> {
    project_slug: &'a str,
    agent_id: &'a str,
    scope_key: &'a str,
    source: MessageSource,
    author_id: &'a str,
    author_role: Option<AgentRole>,
    profile: PermissionProfile,
}

async fn claim_run_with(server: &TestServer, spec: ClaimRunSpec<'_>) -> Result<String> {
    let msg = server
        .store
        .post_message(PostMessage {
            project_slug: spec.project_slug.to_string(),
            channel: "general".to_string(),
            author_id: spec.author_id.to_string(),
            author_display: None,
            author_role: spec.author_role,
            body: format!("@{} trigger for {}", spec.agent_id, spec.scope_key),
            mentions: vec![spec.agent_id.to_string()],
            source: spec.source,
            external_ref: None,
        })
        .await?;
    let outcome = server
        .store
        .claim_dispatch(ClaimDispatch {
            agent_id: spec.agent_id.to_string(),
            project_slug: spec.project_slug.to_string(),
            scope_key: spec.scope_key.to_string(),
            reply_channel: "general".to_string(),
            runtime: "claude".to_string(),
            cwd: "/tmp/work".to_string(),
            worktree_branch: None,
            permission_profile: spec.profile,
            preassigned_session_id: Some(format!("sess-{}", Uuid::new_v4())),
            trigger_seq: msg.seq,
            coalesced_seqs: vec![msg.seq],
            trigger_source: spec.source,
            trigger_author_id: spec.author_id.to_string(),
            trigger_author_role: spec.author_role,
            worker_id: "test-worker".to_string(),
            streams_events: false,
            force_rotate: false,
        })
        .await?;
    let run = outcome.run.with_context(|| {
        format!(
            "expected claimed run for {} (reason={:?})",
            spec.scope_key, outcome.reason
        )
    })?;
    Ok(run.id)
}

// ---------------------------------------------------------------------------
// Test 1: FakeHook + FakeClock ContextHookRegistry E2E
// ---------------------------------------------------------------------------

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn registry_ordering_timeouts_fail_open_truncation_and_overrides_e2e() -> Result<()> {
    let store: Arc<dyn BridgeStore> = Arc::new(SqliteStore::open_in_memory()?);
    let clock = Arc::new(FakeClock::new(1_760_000_000_000));
    let registry =
        ContextHookRegistry::new(Arc::clone(&store), Arc::clone(&clock) as Arc<dyn Clock>);

    // Reject invalid and duplicate hook IDs.
    let bad = Arc::new(FakeHook::pre_only(
        "bad/hook",
        10,
        Duration::from_millis(500),
        1_000,
        FakePreTurnBehavior::Skip,
    ));
    assert!(matches!(
        registry.register(bad),
        Err(BridgeError::InvalidInput(_))
    ));

    let hook_z = Arc::new(FakeHook::pre_only(
        "z.hook",
        50,
        Duration::from_millis(1_000),
        1_000,
        FakePreTurnBehavior::Inject {
            section_tag: "HOOK Z",
            content: "payload from z".to_string(),
            cache_hit: false,
            items: Vec::new(),
        },
    ));
    let hook_a = Arc::new(FakeHook::pre_only(
        "a.hook",
        50,
        Duration::from_millis(1_000),
        1_000,
        FakePreTurnBehavior::Inject {
            section_tag: "HOOK A",
            content: "payload from a".to_string(),
            cache_hit: true,
            items: vec![HookTraceItem {
                item_id: "item-a".to_string(),
                title: "Item A".to_string(),
                kind: "custom".to_string(),
                score: Some(0.95),
                reason: "direct match".to_string(),
            }],
        },
    ));
    let hook_first = Arc::new(FakeHook::pre_only(
        "first.hook",
        10,
        Duration::from_millis(1_000),
        1_000,
        FakePreTurnBehavior::Inject {
            section_tag: "FIRST",
            content: "first payload".to_string(),
            cache_hit: false,
            items: Vec::new(),
        },
    ));
    let hook_slow = Arc::new(FakeHook::pre_only(
        "slow.hook",
        20,
        Duration::from_millis(40),
        1_000,
        FakePreTurnBehavior::Sleep(Duration::from_millis(400)),
    ));
    let hook_err = Arc::new(FakeHook::pre_only(
        "err.hook",
        30,
        Duration::from_millis(1_000),
        1_000,
        FakePreTurnBehavior::Error(
            "upstream failure with token ghp_123456789012345678901234567890123456".to_string(),
        ),
    ));
    let hook_skip = Arc::new(FakeHook::pre_only(
        "skip.hook",
        40,
        Duration::from_millis(1_000),
        1_000,
        FakePreTurnBehavior::Skip,
    ));
    let hook_lifecycle = Arc::new(FakeHook::full_lifecycle(
        "life.hook",
        "LIFE",
        "lifecycle hook payload",
    ));

    registry.register(Arc::clone(&hook_z) as Arc<dyn ContextHook>)?;
    assert!(matches!(
        registry.register(Arc::clone(&hook_z) as Arc<dyn ContextHook>),
        Err(BridgeError::Conflict(_))
    ));
    registry.register(Arc::clone(&hook_a) as Arc<dyn ContextHook>)?;
    registry.register(Arc::clone(&hook_first) as Arc<dyn ContextHook>)?;
    registry.register(Arc::clone(&hook_slow) as Arc<dyn ContextHook>)?;
    registry.register(Arc::clone(&hook_err) as Arc<dyn ContextHook>)?;
    registry.register(Arc::clone(&hook_skip) as Arc<dyn ContextHook>)?;
    registry.register(Arc::clone(&hook_lifecycle) as Arc<dyn ContextHook>)?;

    // Run pre-turn without run_id (ephemeral traces still populated using FakeClock).
    let resp = registry
        .run_pre_turn(&PreTurnContext {
            project_slug: "alpha".to_string(),
            query: "check ordering and fail open".to_string(),
            record_telemetry: false,
            ..PreTurnContext::default()
        })
        .await?;

    assert_eq!(resp.project_slug, "alpha");
    assert!(!resp.truncated);
    let inj_ids: Vec<&str> = resp.injections.iter().map(|i| i.hook_id.as_str()).collect();
    assert_eq!(inj_ids, vec!["first.hook", "a.hook", "z.hook", "life.hook"]);
    assert_eq!(
        resp.prompt_section,
        "[FIRST]\nfirst payload\n\n[HOOK A]\npayload from a\n\n[HOOK Z]\npayload from z\n\n[LIFE]\nlifecycle hook payload"
    );
    assert_eq!(resp.total_chars, resp.prompt_section.chars().count());

    // Verify per-hook traces: slow timed out, error redacted & failed open, skip recorded, siblings Ok.
    let find_trace = |id: &str| {
        resp.traces
            .iter()
            .find(|t| t.hook_id == id)
            .with_context(|| format!("missing trace for {id}"))
    };
    let slow_trace = find_trace("slow.hook")?;
    assert_eq!(slow_trace.status, HookRunStatus::TimedOut);
    assert_eq!(slow_trace.note.as_deref(), Some("hook timed out"));
    assert!(slow_trace.duration_ms >= 30);
    assert_eq!(slow_trace.chars_injected, 0);

    let err_trace = find_trace("err.hook")?;
    assert_eq!(err_trace.status, HookRunStatus::Error);
    let err_note = err_trace.note.as_deref().unwrap_or("");
    assert!(!err_note.contains("ghp_123456789012345678901234567890123456"));
    assert!(
        err_note.contains("***"),
        "expected redacted note, got: {err_note}"
    );

    let skip_trace = find_trace("skip.hook")?;
    assert_eq!(skip_trace.status, HookRunStatus::Skipped);
    assert_eq!(skip_trace.chars_injected, 0);

    let a_trace = find_trace("a.hook")?;
    assert_eq!(a_trace.status, HookRunStatus::Ok);
    assert!(a_trace.cache_hit);
    assert_eq!(a_trace.items.len(), 1);
    assert_eq!(
        a_trace.chars_injected,
        "[HOOK A]\npayload from a".chars().count()
    );
    assert_eq!(a_trace.created_at, "2025-10-09T08:53:20.000Z");

    // Disable slow.hook and err.hook, override priority of z.hook < first.hook, and tighten char budget of a.hook.
    registry
        .update_project_hook_setting(
            "alpha",
            "slow.hook",
            UpdateProjectHookSetting {
                enabled: Some(false),
                ..Default::default()
            },
        )
        .await?;
    registry
        .update_project_hook_setting(
            "alpha",
            "err.hook",
            UpdateProjectHookSetting {
                enabled: Some(false),
                ..Default::default()
            },
        )
        .await?;
    registry
        .update_project_hook_setting(
            "alpha",
            "z.hook",
            UpdateProjectHookSetting {
                priority_override: Some(Some(5)),
                ..Default::default()
            },
        )
        .await?;
    registry
        .update_project_hook_setting(
            "alpha",
            "a.hook",
            UpdateProjectHookSetting {
                char_budget_override: Some(Some(12)),
                ..Default::default()
            },
        )
        .await?;

    let slow_calls_before = hook_slow.pre_call_count();
    let override_resp = registry
        .run_pre_turn(&PreTurnContext {
            project_slug: "alpha".to_string(),
            total_char_budget: Some(45),
            ..PreTurnContext::default()
        })
        .await?;

    assert_eq!(
        hook_slow.pre_call_count(),
        slow_calls_before,
        "disabled hook must not be invoked"
    );
    assert!(override_resp.truncated);
    assert!(override_resp.total_chars <= 45);
    assert_eq!(
        override_resp.total_chars,
        override_resp.prompt_section.chars().count()
    );
    // z.hook was promoted to priority 5, ahead of first.hook (priority 10).
    let override_ids: Vec<&str> = override_resp
        .injections
        .iter()
        .map(|i| i.hook_id.as_str())
        .collect();
    assert_eq!(override_ids[0], "z.hook");
    assert_eq!(override_ids[1], "first.hook");
    assert!(override_resp.prompt_section.starts_with("[HOOK Z]"));
    let disabled_slow = override_resp
        .traces
        .iter()
        .find(|t| t.hook_id == "slow.hook")
        .context("missing disabled trace")?;
    assert_eq!(disabled_slow.status, HookRunStatus::Disabled);
    assert_eq!(disabled_slow.duration_ms, 0);
    assert_eq!(disabled_slow.chars_injected, 0);

    // Project-scoped Shutdown honors per-project disabled settings, while Hub-wide Shutdown
    // (empty project_slug) notifies all SessionEvent hooks.
    registry
        .update_project_hook_setting(
            "alpha",
            "life.hook",
            UpdateProjectHookSetting {
                enabled: Some(false),
                ..Default::default()
            },
        )
        .await?;
    let project_shutdown_count = registry
        .dispatch_session_event(&SessionLifecycleEvent {
            kind: SessionLifecycleKind::Shutdown,
            project_slug: "alpha".to_string(),
            session_id: None,
            agent_id: None,
            run_id: None,
            reason: Some("project shutdown while disabled".to_string()),
            trusted_origin: true,
        })
        .await?;
    assert_eq!(
        project_shutdown_count, 0,
        "disabled project hook must NOT run on project-scoped Shutdown"
    );
    assert_eq!(hook_lifecycle.recorded_session_events().len(), 0);

    // Hub-wide Shutdown event with empty project_slug fans out to all SessionEvent hooks.
    let shutdown_count = registry
        .dispatch_session_event(&SessionLifecycleEvent {
            kind: SessionLifecycleKind::Shutdown,
            project_slug: String::new(),
            session_id: None,
            agent_id: None,
            run_id: None,
            reason: Some("graceful stop".to_string()),
            trusted_origin: true,
        })
        .await?;
    assert_eq!(shutdown_count, 1);
    let recorded_events = hook_lifecycle.recorded_session_events();
    assert_eq!(recorded_events.len(), 1);
    assert_eq!(recorded_events[0].kind, SessionLifecycleKind::Shutdown);

    Ok(())
}

// ---------------------------------------------------------------------------
// Test 2: MemoryRecallHook HTTP E2E (hybrid recall, trace, cache_hit, subagent 403)
// ---------------------------------------------------------------------------

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn memory_recall_hook_http_e2e_trace_cache_hit_and_subagent_privacy() -> Result<()> {
    let data_dir = std::env::temp_dir().join(format!("bridge-ctx-m2-test-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&data_dir)?;

    let server = TestServer::spawn_with(AuthConfig::fail_closed(), Vec::new(), |state| {
        let engine = Arc::new(MemoryEngine::with_provider(
            Arc::clone(&state.store),
            EmbeddingConfig {
                provider: "fake_vec".to_string(),
                model: "test-topic-v1".to_string(),
                dimensions: 4,
                ..EmbeddingConfig::default()
            },
            Arc::new(TopicEmbeddingProvider::new("test-topic-v1")),
            data_dir.clone(),
        ));
        state.with_memory_engine(engine)
    })
    .await?;

    let (_, admin) = server.mint_token("owner-admin", AgentRole::Admin).await?;
    let (_, hub_agent) = server.mint_token("worker-agent", AgentRole::Agent).await?;
    seed_project(&server, &admin, "alpha").await?;
    let (_, viewer_tok) = mint_member_token(
        &server,
        "Alex Viewer",
        "alex-viewer",
        &[("alpha", MemberRole::Viewer)],
    )
    .await?;

    // Seed one pinned memory and one ambient memory.
    let pinned_mem = server
        .post_expect_json(
            "/api/projects/alpha/memories",
            Some(&admin),
            json!({
                "title": "Never force push main",
                "body": "Always protect the default branch and open a draft PR.",
                "recall": "pinned",
                "kind": "workflow",
                "priority": 90,
            }),
            StatusCode::CREATED,
        )
        .await?;
    let pinned_id = pinned_mem["id"]
        .as_str()
        .context("pinned memory id")?
        .to_string();

    let ambient_mem = server
        .post_expect_json(
            "/api/projects/alpha/memories",
            Some(&admin),
            json!({
                "title": "Release archive signing checklist",
                "body": "Check the release certificate before running archive signing.",
                "recall": "ambient",
                "kind": "workflow",
                "concepts": ["signing", "release"],
                "priority": 70,
            }),
            StatusCode::CREATED,
        )
        .await?;
    let ambient_id = ambient_mem["id"]
        .as_str()
        .context("ambient memory id")?
        .to_string();

    // Embed memories so vector recall uses query_embedding_cache.
    let _ = server
        .post_expect_json(
            "/api/projects/alpha/memories/reindex",
            Some(&admin),
            json!({}),
            StatusCode::OK,
        )
        .await?;

    let run_id = claim_run_with(
        &server,
        ClaimRunSpec {
            project_slug: "alpha",
            agent_id: "worker-agent",
            scope_key: "channel:general",
            source: MessageSource::Web,
            author_id: "owner-admin",
            author_role: Some(AgentRole::Admin),
            profile: PermissionProfile::WorktreeEdit,
        },
    )
    .await?;
    let subagent_run_id = claim_run_with(
        &server,
        ClaimRunSpec {
            project_slug: "alpha",
            agent_id: "worker-agent",
            scope_key: "subagent:task-1",
            source: MessageSource::Web,
            author_id: "owner-admin",
            author_role: Some(AgentRole::Admin),
            profile: PermissionProfile::WorktreeEdit,
        },
    )
    .await?;

    // Turn 1: cold query with telemetry enabled.
    let query_text = "How do I troubleshoot release archive signing certificate errors?";
    let pre1: PreTurnHookResponse = serde_json::from_value(
        server
            .post_expect_json(
                "/api/projects/alpha/context/pre-turn",
                Some(&admin),
                json!({
                    "run_id": run_id,
                    "agent_id": "worker-agent",
                    "query": query_text,
                    "record_telemetry": true,
                }),
                StatusCode::OK,
            )
            .await?,
    )?;

    assert!(pre1.prompt_section.starts_with("[PROJECT MEMORY]"));
    assert!(pre1.prompt_section.contains("Never force push main"));
    assert!(
        pre1.prompt_section
            .contains("Release archive signing checklist")
    );

    let mem_inj = pre1
        .injections
        .iter()
        .find(|i| i.hook_id == MEMORY_RECALL_HOOK_ID)
        .context("expected memory.recall injection")?;
    let pinned_rev = mem_inj.meta["pinned_revision"]
        .as_str()
        .context("meta.pinned_revision")?
        .to_string();
    assert_ne!(pinned_rev, "");
    let injected_ids: Vec<String> = mem_inj.meta["injected_memory_ids"]
        .as_array()
        .context("meta.injected_memory_ids")?
        .iter()
        .filter_map(|v| v.as_str().map(ToString::to_string))
        .collect();
    assert!(injected_ids.contains(&ambient_id));
    assert_eq!(mem_inj.meta["pinned_count"].as_u64(), Some(1));
    assert_eq!(mem_inj.meta["ambient_count"].as_u64(), Some(1));

    let trace1 = pre1
        .traces
        .iter()
        .find(|t| t.hook_id == MEMORY_RECALL_HOOK_ID)
        .context("expected memory.recall trace")?;
    assert_eq!(trace1.status, HookRunStatus::Ok);
    assert!(!trace1.cache_hit, "first query should miss embedding cache");
    assert!(trace1.chars_injected > 0);
    assert_eq!(trace1.items.len(), 2);
    assert!(
        trace1
            .items
            .iter()
            .any(|it| it.item_id == pinned_id && it.kind == "pinned")
    );
    assert!(
        trace1
            .items
            .iter()
            .any(|it| it.item_id == ambient_id && it.kind == "ambient" && it.score.is_some())
    );

    // GET /api/runs/{id}/context-trace returns persisted trace for Owner AND Viewer.
    let run_trace_owner: RunContextTraceResponse = serde_json::from_value(
        server
            .get_json(&format!("/api/runs/{run_id}/context-trace"), Some(&admin))
            .await?,
    )?;
    assert_eq!(run_trace_owner.run_id, run_id);
    assert_eq!(run_trace_owner.project_slug, "alpha");
    // Both built-in PreTurn hooks record a trace: `memory.recall` injected, while
    // `skills.trigger` found no triggered skills and skipped (zero prompt clutter).
    assert_eq!(run_trace_owner.traces.len(), 2);
    let owner_memory_trace = run_trace_owner
        .traces
        .iter()
        .find(|t| t.hook_id == MEMORY_RECALL_HOOK_ID)
        .context("memory.recall run trace")?;
    assert_eq!(owner_memory_trace.items.len(), 2);
    assert!(
        run_trace_owner
            .traces
            .iter()
            .any(|t| t.hook_id == SKILL_TRIGGER_HOOK_ID && t.status == HookRunStatus::Skipped)
    );

    let run_trace_viewer: RunContextTraceResponse = serde_json::from_value(
        server
            .get_json(
                &format!("/api/runs/{run_id}/context-trace"),
                Some(&viewer_tok),
            )
            .await?,
    )?;
    assert_eq!(run_trace_viewer.traces.len(), 2);

    // Turn 2: repeat query confirms query_embedding_cache hit == true, and resume dedup skips pinned.
    let pre2: PreTurnHookResponse = serde_json::from_value(
        server
            .post_expect_json(
                "/api/projects/alpha/context/pre-turn",
                Some(&viewer_tok),
                json!({
                    "agent_id": "worker-agent",
                    "query": query_text,
                    "known_pinned_revision": pinned_rev,
                    "record_telemetry": false,
                }),
                StatusCode::OK,
            )
            .await?,
    )?;
    let trace2 = pre2
        .traces
        .iter()
        .find(|t| t.hook_id == MEMORY_RECALL_HOOK_ID)
        .context("expected second memory.recall trace")?;
    assert_eq!(trace2.status, HookRunStatus::Ok);
    assert!(
        trace2.cache_hit,
        "repeat query must record cache_hit == true from query_embedding_cache"
    );
    assert!(
        !pre2.prompt_section.contains("Never force push main"),
        "resumed turn with matching pinned_revision must omit pinned rules"
    );
    let mem_inj2 = pre2
        .injections
        .iter()
        .find(|i| i.hook_id == MEMORY_RECALL_HOOK_ID)
        .context("expected memory.recall injection on repeat turn")?;
    assert_eq!(
        mem_inj2.meta["pinned_revision"].as_str(),
        Some(pinned_rev.as_str())
    );

    // Subagent run trace: Hub Owner succeeds, non-admin member & non-admin agent receive 403!
    let _ = server
        .post_expect_json(
            "/api/projects/alpha/context/pre-turn",
            Some(&admin),
            json!({
                "run_id": subagent_run_id,
                "agent_id": "worker-agent",
                "query": query_text,
                "record_telemetry": true,
            }),
            StatusCode::OK,
        )
        .await?;

    let sub_owner: RunContextTraceResponse = serde_json::from_value(
        server
            .get_json(
                &format!("/api/runs/{subagent_run_id}/context-trace"),
                Some(&admin),
            )
            .await?,
    )?;
    assert_eq!(sub_owner.traces.len(), 2);

    let sub_member_resp = server
        .get(
            &format!("/api/runs/{subagent_run_id}/context-trace"),
            Some(&viewer_tok),
        )
        .await?;
    assert_eq!(sub_member_resp.status(), StatusCode::FORBIDDEN);

    let sub_agent_resp = server
        .get(
            &format!("/api/runs/{subagent_run_id}/context-trace"),
            Some(&hub_agent),
        )
        .await?;
    assert_eq!(sub_agent_resp.status(), StatusCode::FORBIDDEN);

    let _ = std::fs::remove_dir_all(&data_dir);
    Ok(())
}

// ---------------------------------------------------------------------------
// Test 3: Settings RBAC, disable toggle, PostTurn trusted_origin, SessionEvent HTTP E2E
// ---------------------------------------------------------------------------

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn hook_settings_rbac_post_turn_trusted_origin_and_session_event_http_e2e() -> Result<()> {
    let observer = Arc::new(FakeHook::full_lifecycle(
        "fake.observer",
        "OBSERVER",
        "observer active",
    ));
    let observer_for_state = Arc::clone(&observer);

    let server = TestServer::spawn_with(AuthConfig::fail_closed(), Vec::new(), move |state| {
        let _ = state
            .context_hooks
            .register(observer_for_state as Arc<dyn ContextHook>);
        state
    })
    .await?;

    let (_, admin) = server.mint_token("owner-admin", AgentRole::Admin).await?;
    let (_, hub_agent) = server.mint_token("worker-agent", AgentRole::Agent).await?;
    let (_, other_agent) = server.mint_token("other-agent", AgentRole::Agent).await?;
    seed_project(&server, &admin, "alpha").await?;
    let (_, viewer_tok) = mint_member_token(
        &server,
        "Sam Viewer",
        "sam-viewer",
        &[("alpha", MemberRole::Viewer)],
    )
    .await?;
    let (contrib_member_id, contrib_tok) = mint_member_token(
        &server,
        "Pat Contrib",
        "pat-contrib",
        &[("alpha", MemberRole::Contributor)],
    )
    .await?;

    // Seed a pinned memory so we can verify disabling memory.recall stops injection.
    let _ = server
        .post_expect_json(
            "/api/projects/alpha/memories",
            Some(&admin),
            json!({
                "title": "Workspace rule",
                "body": "Always run cargo fmt before pushing.",
                "recall": "pinned",
            }),
            StatusCode::CREATED,
        )
        .await?;

    // GET /api/projects/alpha/hooks/settings works for Owner and Viewer.
    let settings_owner: ProjectHooksSettingsResponse = serde_json::from_value(
        server
            .get_json("/api/projects/alpha/hooks/settings", Some(&admin))
            .await?,
    )?;
    assert_eq!(settings_owner.project_slug, "alpha");
    let ids: Vec<&str> = settings_owner
        .hooks
        .iter()
        .map(|h| h.hook_id.as_str())
        .collect();
    assert_eq!(
        ids,
        vec![
            SKILL_TRIGGER_HOOK_ID,
            MEMORY_RECALL_HOOK_ID,
            CHECKPOINT_HOOK_ID,
            AUTO_CAPTURE_HOOK_ID,
            "fake.observer"
        ]
    );

    let settings_viewer: ProjectHooksSettingsResponse = serde_json::from_value(
        server
            .get_json("/api/projects/alpha/hooks/settings", Some(&viewer_tok))
            .await?,
    )?;
    assert_eq!(settings_viewer.hooks.len(), 5);

    // PATCH RBAC & validation: 403 for member, 404 for unknown hook, 400 for out-of-range patch.
    assert_eq!(
        server
            .patch_status(
                "/api/projects/alpha/hooks/settings/memory.recall",
                Some(&contrib_tok),
                json!({ "enabled": false }),
            )
            .await?,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        server
            .patch_status(
                "/api/projects/alpha/hooks/settings/no.such.hook",
                Some(&admin),
                json!({ "enabled": false }),
            )
            .await?,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        server
            .patch_status(
                "/api/projects/alpha/hooks/settings/memory.recall",
                Some(&admin),
                json!({ "timeout_ms_override": 10 }),
            )
            .await?,
        StatusCode::BAD_REQUEST
    );

    // Owner disables memory.recall, sets overrides, then clears overrides via tri-state null.
    let patched_resp = server
        .patch_json(
            "/api/projects/alpha/hooks/settings/memory.recall",
            Some(&admin),
            json!({
                "enabled": false,
                "priority_override": 42,
                "timeout_ms_override": 1200,
                "char_budget_override": 2048,
            }),
        )
        .await?;
    assert_eq!(patched_resp.status(), StatusCode::OK);
    let patched: ProjectHookDescriptor = patched_resp.json().await?;
    assert_eq!(patched.hook_id, MEMORY_RECALL_HOOK_ID);
    assert!(!patched.setting.enabled);
    assert_eq!(patched.setting.priority_override, Some(42));
    assert_eq!(patched.setting.timeout_ms_override, Some(1_200));
    assert_eq!(patched.setting.char_budget_override, Some(2_048));

    let cleared_resp = server
        .patch_json(
            "/api/projects/alpha/hooks/settings/memory.recall",
            Some(&admin),
            json!({
                "priority_override": null,
                "timeout_ms_override": null,
                "char_budget_override": null,
            }),
        )
        .await?;
    assert_eq!(cleared_resp.status(), StatusCode::OK);
    let cleared: ProjectHookDescriptor = cleared_resp.json().await?;
    assert!(!cleared.setting.enabled);
    assert_eq!(cleared.setting.priority_override, None);
    assert_eq!(cleared.setting.timeout_ms_override, None);
    assert_eq!(cleared.setting.char_budget_override, None);

    // Pre-turn skips memory.recall (Disabled trace) while fake.observer still injects!
    let pre_disabled: PreTurnHookResponse = serde_json::from_value(
        server
            .post_expect_json(
                "/api/projects/alpha/context/pre-turn",
                Some(&admin),
                json!({ "query": "workspace rule" }),
                StatusCode::OK,
            )
            .await?,
    )?;
    assert!(!pre_disabled.prompt_section.contains("Workspace rule"));
    assert!(
        pre_disabled
            .prompt_section
            .contains("[OBSERVER]\nobserver active")
    );
    let disabled_trace = pre_disabled
        .traces
        .iter()
        .find(|t| t.hook_id == MEMORY_RECALL_HOOK_ID)
        .context("expected disabled trace for memory.recall")?;
    assert_eq!(disabled_trace.status, HookRunStatus::Disabled);
    assert_eq!(disabled_trace.chars_injected, 0);

    // POST /context/post-turn?sync=true fail-closed trusted_origin verification:
    // 1) Member spoofing trusted_origin: true -> server forces false!
    let post_member: PostTurnHookResponse = serde_json::from_value(
        server
            .post_expect_json(
                "/api/projects/alpha/context/post-turn?sync=true",
                Some(&contrib_tok),
                json!({
                    "trigger_summary": "member turn",
                    "response_summary": "done",
                    "success": true,
                    "trusted_origin": true,
                }),
                StatusCode::OK,
            )
            .await?,
    )?;
    assert!(post_member.accepted);
    assert_eq!(post_member.reports.len(), 2);
    assert!(
        post_member
            .reports
            .iter()
            .all(|report| report.captures_staged == 0),
        "untrusted member turn must stage 0 captures across all post-turn hooks"
    );
    assert!(
        !observer
            .recorded_post_contexts()
            .last()
            .context("member post context")?
            .trusted_origin,
        "spoofed trusted_origin from member must be ignored"
    );

    // 2) Non-admin Hub Agent token spoofing trusted_origin: true -> server forces false!
    let _ = server
        .post_expect_json(
            "/api/projects/alpha/context/post-turn?sync=true",
            Some(&hub_agent),
            json!({
                "trigger_summary": "agent turn",
                "response_summary": "done",
                "success": true,
                "trusted_origin": true,
            }),
            StatusCode::OK,
        )
        .await?;
    assert!(
        !observer
            .recorded_post_contexts()
            .last()
            .context("agent post context")?
            .trusted_origin,
        "non-dispatched non-admin agent cannot claim trusted_origin"
    );

    // 3) Discord-triggered run posted even by Hub Owner Admin -> server derives false!
    let discord_run_id = claim_run_with(
        &server,
        ClaimRunSpec {
            project_slug: "alpha",
            agent_id: "worker-agent",
            scope_key: "channel:discord-1",
            source: MessageSource::Discord,
            author_id: "external-user",
            author_role: None,
            profile: PermissionProfile::ReadReviewReply,
        },
    )
    .await?;
    let _ = server
        .post_expect_json(
            "/api/projects/alpha/context/post-turn?sync=true",
            Some(&admin),
            json!({
                "run_id": discord_run_id,
                "trigger_summary": "discord message",
                "response_summary": "done",
                "success": true,
                "trusted_origin": true,
            }),
            StatusCode::OK,
        )
        .await?;
    assert!(
        !observer
            .recorded_post_contexts()
            .last()
            .context("discord run post context")?
            .trusted_origin,
        "untrusted Discord run must derive trusted_origin == false"
    );

    // 4) Verified active owner-only WorktreeEdit dispatched run -> server derives true!
    let trusted_run_id = claim_run_with(
        &server,
        ClaimRunSpec {
            project_slug: "alpha",
            agent_id: "worker-agent",
            scope_key: "channel:owner-edit",
            source: MessageSource::Web,
            author_id: "owner-admin",
            author_role: Some(AgentRole::Admin),
            profile: PermissionProfile::WorktreeEdit,
        },
    )
    .await?;
    let dispatched_resp = server
        .client
        .post(server.url("/api/projects/alpha/context/post-turn?sync=true"))
        .bearer_auth(&hub_agent)
        .header(DISPATCHED_SESSION_HEADER, "1")
        .header(DISPATCHED_PROFILE_HEADER, "worktree_edit")
        .header(DISPATCHED_RUN_HEADER, &trusted_run_id)
        .json(&json!({
            "run_id": trusted_run_id,
            "agent_id": "worker-agent",
            "trigger_summary": "owner task",
            "response_summary": "fixed bug",
            "success": true,
            "trusted_origin": false,
        }))
        .send()
        .await?;
    assert_eq!(dispatched_resp.status(), StatusCode::OK);
    assert!(
        observer
            .recorded_post_contexts()
            .last()
            .context("trusted dispatched post context")?
            .trusted_origin,
        "active owner-only WorktreeEdit dispatched run must derive trusted_origin == true"
    );

    // 4b) Shared-admin `hub_token` dispatching `worker-agent`'s active owner-only WorktreeEdit run
    //     with dispatched headers -> server also derives trusted_origin == true!
    let shared_admin_dispatched = server
        .client
        .post(server.url("/api/projects/alpha/context/post-turn?sync=true"))
        .bearer_auth(&admin)
        .header(DISPATCHED_SESSION_HEADER, "1")
        .header(DISPATCHED_PROFILE_HEADER, "worktree_edit")
        .header(DISPATCHED_RUN_HEADER, &trusted_run_id)
        .json(&json!({
            "run_id": trusted_run_id,
            "agent_id": "worker-agent",
            "trigger_summary": "owner task via shared hub token",
            "response_summary": "fixed bug",
            "success": true,
            "trusted_origin": false,
        }))
        .send()
        .await?;
    assert_eq!(shared_admin_dispatched.status(), StatusCode::OK);
    assert!(
        observer
            .recorded_post_contexts()
            .last()
            .context("shared-admin dispatched post context")?
            .trusted_origin,
        "shared-admin token + active owner-only WorktreeEdit dispatched headers must derive trusted_origin == true"
    );

    // 4c) Mismatched non-admin agent sending another agent's dispatched run headers -> rejected!
    let mismatched_resp = server
        .client
        .post(server.url("/api/projects/alpha/context/post-turn?sync=true"))
        .bearer_auth(&other_agent)
        .header(DISPATCHED_SESSION_HEADER, "1")
        .header(DISPATCHED_PROFILE_HEADER, "worktree_edit")
        .header(DISPATCHED_RUN_HEADER, &trusted_run_id)
        .json(&json!({
            "agent_id": "other-agent",
            "trigger_summary": "spoofed run header",
            "response_summary": "done",
            "success": true,
            "trusted_origin": true,
        }))
        .send()
        .await?;
    assert_eq!(mismatched_resp.status(), StatusCode::FORBIDDEN);

    // 4d) Untrusted trigger (GitHub) with spoofed `worktree_edit` header -> false!
    let github_review_run_id = claim_run_with(
        &server,
        ClaimRunSpec {
            project_slug: "alpha",
            agent_id: "worker-agent",
            scope_key: "channel:github-review",
            source: MessageSource::GitHub,
            author_id: "external-gh",
            author_role: None,
            profile: PermissionProfile::ReadReviewReply,
        },
    )
    .await?;
    let gh_dispatched = server
        .client
        .post(server.url("/api/projects/alpha/context/post-turn?sync=true"))
        .bearer_auth(&hub_agent)
        .header(DISPATCHED_SESSION_HEADER, "1")
        .header(DISPATCHED_PROFILE_HEADER, "worktree_edit")
        .header(DISPATCHED_RUN_HEADER, &github_review_run_id)
        .json(&json!({
            "run_id": github_review_run_id,
            "agent_id": "worker-agent",
            "trigger_summary": "github webhook review",
            "response_summary": "done",
            "success": true,
            "trusted_origin": true,
        }))
        .send()
        .await?;
    assert_eq!(gh_dispatched.status(), StatusCode::OK);
    assert!(
        !observer
            .recorded_post_contexts()
            .last()
            .context("github dispatched post context")?
            .trusted_origin,
        "untrusted GitHub trigger must derive trusted_origin == false"
    );

    // 4e) Member-triggered WorktreeEdit run (with delegation grant) posted with shared-admin token
    //     + dispatched headers -> held by member_gate and derives trusted_origin == false!
    server
        .store
        .set_delegation_grant(&contrib_member_id, "alpha")
        .await?;
    let member_edit_run_id = claim_run_with(
        &server,
        ClaimRunSpec {
            project_slug: "alpha",
            agent_id: "worker-agent",
            scope_key: "channel:member-edit",
            source: MessageSource::Web,
            author_id: "pat-contrib",
            author_role: Some(AgentRole::Agent),
            profile: PermissionProfile::WorktreeEdit,
        },
    )
    .await?;
    let member_edit_resp = server
        .client
        .post(server.url("/api/projects/alpha/context/post-turn?sync=true"))
        .bearer_auth(&admin)
        .header(DISPATCHED_SESSION_HEADER, "1")
        .header(DISPATCHED_PROFILE_HEADER, "worktree_edit")
        .header(DISPATCHED_RUN_HEADER, &member_edit_run_id)
        .json(&json!({
            "run_id": member_edit_run_id,
            "agent_id": "worker-agent",
            "trigger_summary": "member-started worktree edit",
            "response_summary": "done",
            "success": true,
            "trusted_origin": true,
        }))
        .send()
        .await?;
    assert_eq!(member_edit_resp.status(), StatusCode::OK);
    assert!(
        !observer
            .recorded_post_contexts()
            .last()
            .context("member-started shared-admin post context")?
            .trusted_origin,
        "member-started WorktreeEdit run must derive trusted_origin == false even with shared-admin token"
    );

    // 4f) Terminal (`Succeeded`) WorktreeEdit run with dispatched headers -> false for BOTH scoped
    //     agent token AND shared-admin token!
    let _ = server
        .store
        .complete_dispatch_run(CompleteDispatchRun {
            run_id: trusted_run_id.clone(),
            run_state: DispatchRunState::Succeeded,
            session_state: SessionState::Idle,
            session_id: None,
            clear_session_id: false,
            last_dispatched_seq: None,
            human_triggered: true,
            summary: Some("finished".to_string()),
            error: None,
            expected_agent_id: None,
            expected_worker_id: Some("test-worker".to_string()),
            worktree_branch: None,
            usage: None,
        })
        .await?;
    for (label, tok) in [("scoped-agent", &hub_agent), ("shared-admin", &admin)] {
        let terminal_resp = server
            .client
            .post(server.url("/api/projects/alpha/context/post-turn?sync=true"))
            .bearer_auth(tok)
            .header(DISPATCHED_SESSION_HEADER, "1")
            .header(DISPATCHED_PROFILE_HEADER, "worktree_edit")
            .header(DISPATCHED_RUN_HEADER, &trusted_run_id)
            .json(&json!({
                "run_id": trusted_run_id,
                "agent_id": "worker-agent",
                "trigger_summary": "post after completion",
                "response_summary": "done",
                "success": true,
                "trusted_origin": true,
            }))
            .send()
            .await?;
        assert_eq!(terminal_resp.status(), StatusCode::OK, "{label}");
        assert!(
            !observer
                .recorded_post_contexts()
                .last()
                .context("terminal dispatched post context")?
                .trusted_origin,
            "terminal run ({label}) must derive trusted_origin == false"
        );
    }

    // 5) ReadReviewReply dispatched run -> server derives false even with spoofed true!
    let review_run_id = claim_run_with(
        &server,
        ClaimRunSpec {
            project_slug: "alpha",
            agent_id: "worker-agent",
            scope_key: "channel:owner-review",
            source: MessageSource::Web,
            author_id: "owner-admin",
            author_role: Some(AgentRole::Admin),
            profile: PermissionProfile::ReadReviewReply,
        },
    )
    .await?;
    let review_resp = server
        .client
        .post(server.url("/api/projects/alpha/context/post-turn?sync=true"))
        .bearer_auth(&hub_agent)
        .header(DISPATCHED_SESSION_HEADER, "1")
        .header(DISPATCHED_PROFILE_HEADER, "read_review_reply")
        .header(DISPATCHED_RUN_HEADER, &review_run_id)
        .json(&json!({
            "run_id": review_run_id,
            "agent_id": "worker-agent",
            "trigger_summary": "review task",
            "response_summary": "reviewed",
            "success": true,
            "trusted_origin": true,
        }))
        .send()
        .await?;
    assert_eq!(review_resp.status(), StatusCode::OK);
    assert!(
        !observer
            .recorded_post_contexts()
            .last()
            .context("review dispatched post context")?
            .trusted_origin,
        "ReadReviewReply dispatched run must derive trusted_origin == false"
    );

    // 6) Direct Hub Owner Admin call -> derives true even if body sends false, and default async
    //    (without ?sync=true) accepts immediately and completes in background!
    let count_before_async = observer.recorded_post_contexts().len();
    let notified = observer.post_notify.notified();
    let async_resp: PostTurnHookResponse = serde_json::from_value(
        server
            .post_expect_json(
                "/api/projects/alpha/context/post-turn",
                Some(&admin),
                json!({
                    "trigger_summary": "async owner turn",
                    "response_summary": "replied",
                    "success": true,
                    "trusted_origin": false,
                }),
                StatusCode::OK,
            )
            .await?,
    )?;
    assert!(async_resp.accepted);
    assert_eq!(async_resp.reports.len(), 0);
    assert_eq!(async_resp.traces.len(), 0);
    if observer.recorded_post_contexts().len() == count_before_async {
        tokio::time::timeout(Duration::from_secs(2), notified)
            .await
            .context("background post_turn did not execute")?;
    }
    let last_async = observer
        .recorded_post_contexts()
        .last()
        .cloned()
        .context("async post context")?;
    assert_eq!(last_async.trigger_summary, "async owner turn");
    assert!(last_async.trusted_origin);

    // Member attempting unauthorized query param on post-turn is rejected by member gate.
    assert_eq!(
        server
            .post_status(
                "/api/projects/alpha/context/post-turn?sync=true&project_slug=beta",
                Some(&contrib_tok),
                json!({ "trigger_summary": "bad query", "success": true }),
            )
            .await?,
        StatusCode::BAD_REQUEST
    );

    // Viewer attempting to write pre-turn telemetry on a run is rejected with 403.
    let viewer_run_id = claim_run_with(
        &server,
        ClaimRunSpec {
            project_slug: "alpha",
            agent_id: "worker-agent",
            scope_key: "channel:viewer-deny",
            source: MessageSource::Web,
            author_id: "owner-admin",
            author_role: Some(AgentRole::Admin),
            profile: PermissionProfile::WorktreeEdit,
        },
    )
    .await?;
    assert_eq!(
        server
            .post_status(
                "/api/projects/alpha/context/pre-turn",
                Some(&viewer_tok),
                json!({
                    "run_id": viewer_run_id,
                    "query": "workspace rule",
                    "record_telemetry": true,
                }),
            )
            .await?,
        StatusCode::FORBIDDEN
    );

    // POST /api/projects/alpha/context/session-event: Viewer -> 403, Contributor -> 200.
    assert_eq!(
        server
            .post_status(
                "/api/projects/alpha/context/session-event",
                Some(&viewer_tok),
                json!({ "kind": "rotated", "reason": "idle timeout" }),
            )
            .await?,
        StatusCode::FORBIDDEN
    );
    // Re-enable memory.recall first so both memory.recall and fake.observer receive the event.
    assert_eq!(
        server
            .patch_status(
                "/api/projects/alpha/hooks/settings/memory.recall",
                Some(&admin),
                json!({ "enabled": true }),
            )
            .await?,
        StatusCode::OK
    );
    let sess_resp: Value = server
        .post_expect_json(
            "/api/projects/alpha/context/session-event",
            Some(&contrib_tok),
            json!({
                "kind": "rotated",
                "session_id": "sess-99",
                "reason": "idle rotation",
                "trusted_origin": true,
            }),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(sess_resp["accepted"].as_bool(), Some(true));
    assert_eq!(sess_resp["dispatched_hooks"].as_u64(), Some(3));
    let events = observer.recorded_session_events();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].project_slug, "alpha");
    assert_eq!(events[0].kind, SessionLifecycleKind::Rotated);
    assert_eq!(events[0].session_id.as_deref(), Some("sess-99"));
    assert!(
        !events[0].trusted_origin,
        "invited member session-event must derive trusted_origin == false even when spoofed true"
    );

    // SessionLifecycleKind::Shutdown via HTTP is strictly Hub owner/admin only (403 for
    // Contributors/members and non-admin agents), AND project-scoped shutdown respects disabled
    // per-project hook toggles!
    assert_eq!(
        server
            .post_status(
                "/api/projects/alpha/context/session-event",
                Some(&contrib_tok),
                json!({ "kind": "shutdown", "reason": "member attempt" }),
            )
            .await?,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        server
            .post_status(
                "/api/projects/alpha/context/session-event",
                Some(&hub_agent),
                json!({ "kind": "shutdown", "reason": "non-admin agent attempt" }),
            )
            .await?,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        server
            .patch_status(
                "/api/projects/alpha/hooks/settings/fake.observer",
                Some(&admin),
                json!({ "enabled": false }),
            )
            .await?,
        StatusCode::OK
    );
    let admin_shutdown: Value = server
        .post_expect_json(
            "/api/projects/alpha/context/session-event",
            Some(&admin),
            json!({ "kind": "shutdown", "reason": "owner project shutdown" }),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(admin_shutdown["accepted"].as_bool(), Some(true));
    assert_eq!(
        admin_shutdown["dispatched_hooks"].as_u64(),
        Some(2),
        "only enabled memory.recall and memory.checkpoint should run; disabled fake.observer must be skipped"
    );
    assert_eq!(
        observer.recorded_session_events().len(),
        1,
        "disabled fake.observer must NOT receive project-scoped shutdown"
    );

    Ok(())
}

// ---------------------------------------------------------------------------
// Test 4: Mismatched dispatched agent fails closed to trusted_origin == false
// ---------------------------------------------------------------------------

#[tokio::test]
async fn post_turn_dispatched_mismatched_agent_and_untrusted_trigger_derive_false() -> Result<()> {
    let observer = Arc::new(FakeHook::full_lifecycle(
        "fake.observer",
        "OBSERVER",
        "observer active",
    ));
    let observer_for_state = Arc::clone(&observer);

    // No invited members so the request reaches `derive_post_turn_trusted_origin` directly.
    let server = TestServer::spawn_with(AuthConfig::fail_closed(), Vec::new(), move |state| {
        let _ = state
            .context_hooks
            .register(observer_for_state as Arc<dyn ContextHook>);
        state
    })
    .await?;

    let (_, admin) = server.mint_token("owner-admin", AgentRole::Admin).await?;
    let (_, hub_agent) = server.mint_token("worker-agent", AgentRole::Agent).await?;
    let (_, other_agent) = server.mint_token("other-agent", AgentRole::Agent).await?;
    seed_project(&server, &admin, "alpha").await?;

    let worker_run_id = claim_run_with(
        &server,
        ClaimRunSpec {
            project_slug: "alpha",
            agent_id: "worker-agent",
            scope_key: "channel:owner-edit",
            source: MessageSource::Web,
            author_id: "owner-admin",
            author_role: Some(AgentRole::Admin),
            profile: PermissionProfile::WorktreeEdit,
        },
    )
    .await?;

    // 1) Non-admin agent `other-agent` attaching `worker-agent`'s active WorktreeEdit run header
    //    without body `run_id` reaches `derive_post_turn_trusted_origin` and MUST derive false!
    let resp = server
        .client
        .post(server.url("/api/projects/alpha/context/post-turn?sync=true"))
        .bearer_auth(&other_agent)
        .header(DISPATCHED_SESSION_HEADER, "1")
        .header(DISPATCHED_PROFILE_HEADER, "worktree_edit")
        .header(DISPATCHED_RUN_HEADER, &worker_run_id)
        .json(&json!({
            "agent_id": "other-agent",
            "trigger_summary": "mismatched agent run header",
            "response_summary": "done",
            "success": true,
            "trusted_origin": true,
        }))
        .send()
        .await?;
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(
        !observer
            .recorded_post_contexts()
            .last()
            .context("mismatched agent post context")?
            .trusted_origin,
        "mismatched non-admin agent must derive trusted_origin == false"
    );

    // 2) Active `WorktreeEdit` run triggered by an untrusted external source (GitHub) with
    //    matching scoped agent + dispatched headers MUST derive false!
    let gh_edit_run_id = claim_run_with(
        &server,
        ClaimRunSpec {
            project_slug: "alpha",
            agent_id: "worker-agent",
            scope_key: "channel:gh-edit",
            source: MessageSource::GitHub,
            author_id: "external-gh",
            author_role: None,
            profile: PermissionProfile::WorktreeEdit,
        },
    )
    .await?;
    let gh_resp = server
        .client
        .post(server.url("/api/projects/alpha/context/post-turn?sync=true"))
        .bearer_auth(&hub_agent)
        .header(DISPATCHED_SESSION_HEADER, "1")
        .header(DISPATCHED_PROFILE_HEADER, "worktree_edit")
        .header(DISPATCHED_RUN_HEADER, &gh_edit_run_id)
        .json(&json!({
            "run_id": gh_edit_run_id,
            "agent_id": "worker-agent",
            "trigger_summary": "github webhook edit",
            "response_summary": "done",
            "success": true,
            "trusted_origin": true,
        }))
        .send()
        .await?;
    assert_eq!(gh_resp.status(), StatusCode::OK);
    assert!(
        !observer
            .recorded_post_contexts()
            .last()
            .context("github worktree edit post context")?
            .trusted_origin,
        "untrusted GitHub trigger on active WorktreeEdit run must derive trusted_origin == false"
    );

    Ok(())
}

// ---------------------------------------------------------------------------
// Test 5: Per-call `cache_hit` under concurrent Hub recalls (no global-counter race)
// ---------------------------------------------------------------------------

struct GatedEmbeddingProvider {
    gate_substring: String,
    entered: Arc<Notify>,
    release: Arc<Notify>,
}

#[async_trait]
impl EmbeddingProvider for GatedEmbeddingProvider {
    fn name(&self) -> &'static str {
        "fake_vec"
    }

    fn model(&self) -> &'static str {
        "test-gated-v1"
    }

    fn dimensions(&self) -> usize {
        4
    }

    async fn embed_batch(&self, texts: &[String]) -> BridgeResult<Vec<Vec<f32>>> {
        if texts.iter().any(|t| t.contains(&self.gate_substring)) {
            self.entered.notify_one();
            self.release.notified().await;
        }
        Ok(texts
            .iter()
            .map(|t| TopicEmbeddingProvider::embed_text(t))
            .collect())
    }

    async fn health_check(&self) -> EmbeddingHealth {
        EmbeddingHealth {
            available: true,
            provider: self.name().to_string(),
            model: Some(self.model().to_string()),
            dimensions: Some(4),
            reason: None,
        }
    }
}

async fn seed_concurrent_cache_projects(store: &dyn BridgeStore) -> Result<()> {
    for slug in ["proj-a", "proj-b", "proj-c"] {
        store
            .upsert_project(UpsertProject {
                slug: slug.to_string(),
                name: slug.to_string(),
                repo: None,
                default_branch: Some("main".to_string()),
                goal: None,
                codepaths: Some(Vec::new()),
                conventions: None,
                discord_channel_id: None,
                discord_webhook_url: None,
            })
            .await?;
        let _ = store
            .create_memory(CreateProjectMemory {
                project_slug: slug.to_string(),
                slug: Some("signing-rule".to_string()),
                title: "Release archive signing checklist".to_string(),
                body: "Check release certificate before signing archive.".to_string(),
                recall: MemoryRecallMode::Ambient,
                kind: "workflow".to_string(),
                concepts: vec!["signing".to_string()],
                priority: 80,
                author_id: "owner".to_string(),
                ..CreateProjectMemory::default()
            })
            .await?;
    }

    // Configure proj-c as lexical-only ("none") so it never touches query_embedding_cache.
    let _ = store
        .upsert_memory_settings(
            "proj-c",
            UpdateProjectMemorySettings {
                embedding_provider: Some(Some("none".to_string())),
                ..UpdateProjectMemorySettings::default()
            },
        )
        .await?;
    Ok(())
}

#[tokio::test]
async fn memory_recall_hook_cache_hit_is_per_call_under_concurrent_requests() -> Result<()> {
    let data_dir = std::env::temp_dir().join(format!("bridge-cache-hit-race-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&data_dir)?;

    let store: Arc<dyn BridgeStore> = Arc::new(SqliteStore::open_in_memory()?);
    seed_concurrent_cache_projects(store.as_ref()).await?;

    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let provider = Arc::new(GatedEmbeddingProvider {
        gate_substring: "cold-project-a-gate".to_string(),
        entered: Arc::clone(&entered),
        release: Arc::clone(&release),
    });
    let engine = Arc::new(MemoryEngine::with_provider(
        Arc::clone(&store),
        EmbeddingConfig {
            provider: "fake_vec".to_string(),
            model: "test-gated-v1".to_string(),
            dimensions: 4,
            ..EmbeddingConfig::default()
        },
        provider,
        data_dir.clone(),
    ));
    let _ = engine.reindex_project("proj-a").await?;
    let _ = engine.reindex_project("proj-b").await?;

    let hook = Arc::new(MemoryRecallHook::new(Arc::clone(&engine)));

    // 1. Warm proj-b's query embedding cache (first call must be cache_hit == false).
    let b_ctx = PreTurnContext {
        project_slug: "proj-b".to_string(),
        query: "warm proj-b archive signing certificate".to_string(),
        ..PreTurnContext::default()
    };
    let b_cold = hook
        .pre_turn(&b_ctx)
        .await?
        .context("expected proj-b cold injection")?;
    assert!(!b_cold.cache_hit, "proj-b first query must be a cache miss");

    // 2. Start proj-a's cold query and pause it mid-`embed_batch` (genuine cache miss).
    let hook_a = Arc::clone(&hook);
    let a_ctx = PreTurnContext {
        project_slug: "proj-a".to_string(),
        query: "cold-project-a-gate archive signing certificate".to_string(),
        ..PreTurnContext::default()
    };
    let a_ctx_clone = a_ctx.clone();
    let a_task = tokio::spawn(async move { hook_a.pre_turn(&a_ctx_clone).await });

    tokio::time::timeout(Duration::from_secs(2), entered.notified())
        .await
        .context("proj-a did not enter embed_batch")?;

    // 3. While proj-a is awaiting `embed_batch`, run proj-b's cached query to increment global
    //    `query_embedding_cache().stats().hits`!
    let hits_before_b = engine.query_embedding_cache().stats().hits;
    let b_warm = hook
        .pre_turn(&b_ctx)
        .await?
        .context("expected proj-b warm injection")?;
    assert!(
        b_warm.cache_hit,
        "proj-b repeat query must report cache_hit == true"
    );
    assert!(
        engine.query_embedding_cache().stats().hits > hits_before_b,
        "global cache hit counter must have incremented during proj-a's in-flight miss"
    );

    // 4. Lexical-only proj-c must report cache_hit == false regardless of global cache hits.
    let c_inj = hook
        .pre_turn(&PreTurnContext {
            project_slug: "proj-c".to_string(),
            query: "release archive signing checklist".to_string(),
            ..PreTurnContext::default()
        })
        .await?
        .context("expected lexical proj-c injection")?;
    assert!(
        !c_inj.cache_hit,
        "lexical-only project must NEVER report cache_hit == true"
    );

    // 5. Release proj-a: its genuine cache miss MUST report cache_hit == false!
    release.notify_one();
    let a_cold = tokio::time::timeout(Duration::from_secs(2), a_task)
        .await
        .context("proj-a task timed out")??
        .context("proj-a pre_turn error")?
        .context("expected proj-a cold injection")?;
    assert!(
        !a_cold.cache_hit,
        "concurrent proj-b cache hit must NEVER poison proj-a's genuine cache miss"
    );

    // 6. Repeat proj-a's query: now served from cache -> cache_hit == true!
    let a_warm = hook
        .pre_turn(&a_ctx)
        .await?
        .context("expected proj-a warm injection")?;
    assert!(
        a_warm.cache_hit,
        "proj-a repeat query must report cache_hit == true"
    );

    let _ = std::fs::remove_dir_all(&data_dir);
    Ok(())
}

// ---------------------------------------------------------------------------
// Test 6: Dispatched `/context/session-event` with shared-Admin `hub_token` on a member-enabled Hub
// ---------------------------------------------------------------------------

async fn post_dispatched_session_event(
    server: &TestServer,
    slug: &str,
    token: &str,
    run_id: &str,
    kind: &str,
    trusted_origin: bool,
) -> Result<reqwest::Response> {
    server
        .client
        .post(server.url(&format!("/api/projects/{slug}/context/session-event")))
        .bearer_auth(token)
        .header(DISPATCHED_SESSION_HEADER, "1")
        .header(DISPATCHED_PROFILE_HEADER, "worktree_edit")
        .header(DISPATCHED_RUN_HEADER, run_id)
        .json(&json!({
            "kind": kind,
            "run_id": run_id,
            "agent_id": "worker-agent",
            "session_id": "sess-dispatched-1",
            "reason": "subagent_handoff scope=channel:owner-edit",
            "trusted_origin": trusted_origin,
        }))
        .send()
        .await
        .map_err(Into::into)
}

async fn assert_member_held_dispatched_session_events(
    server: &TestServer,
    observer: &FakeHook,
    admin: &str,
    contrib_member_id: &str,
) -> Result<()> {
    server
        .store
        .set_delegation_grant(contrib_member_id, "alpha")
        .await?;
    let member_run_id = claim_run_with(
        server,
        ClaimRunSpec {
            project_slug: "alpha",
            agent_id: "worker-agent",
            scope_key: "channel:member-edit",
            source: MessageSource::Web,
            author_id: "pat-contrib",
            author_role: Some(AgentRole::Agent),
            profile: PermissionProfile::WorktreeEdit,
        },
    )
    .await?;
    let member_resp =
        post_dispatched_session_event(server, "alpha", admin, &member_run_id, "rotated", true)
            .await?;
    assert_eq!(member_resp.status(), StatusCode::OK);
    let last_member = observer
        .recorded_session_events()
        .last()
        .cloned()
        .context("member dispatched session event")?;
    assert_eq!(last_member.kind, SessionLifecycleKind::Rotated);
    assert!(
        !last_member.trusted_origin,
        "member-started shared-admin session-event must be held and derive trusted_origin == false"
    );

    let cross_project_resp =
        post_dispatched_session_event(server, "beta", admin, &member_run_id, "rotated", true)
            .await?;
    assert_eq!(
        cross_project_resp.status(),
        StatusCode::FORBIDDEN,
        "member-started shared-admin session-event must remain held to its own project"
    );

    let held_shutdown_resp =
        post_dispatched_session_event(server, "alpha", admin, &member_run_id, "shutdown", true)
            .await?;
    assert_eq!(
        held_shutdown_resp.status(),
        StatusCode::FORBIDDEN,
        "held member-started shared-admin session-event must not trigger owner-only shutdown"
    );
    Ok(())
}

#[tokio::test]
async fn session_event_dispatched_shared_admin_on_member_enabled_hub() -> Result<()> {
    let observer = Arc::new(FakeHook::full_lifecycle(
        "fake.observer",
        "OBSERVER",
        "observer active",
    ));
    let observer_for_state = Arc::clone(&observer);

    let server = TestServer::spawn_with(AuthConfig::fail_closed(), Vec::new(), move |state| {
        let _ = state
            .context_hooks
            .register(observer_for_state as Arc<dyn ContextHook>);
        state
    })
    .await?;

    let (_, admin) = server.mint_token("owner-admin", AgentRole::Admin).await?;
    let (_, hub_agent) = server.mint_token("worker-agent", AgentRole::Agent).await?;
    seed_project(&server, &admin, "alpha").await?;
    seed_project(&server, &admin, "beta").await?;
    let (contrib_member_id, _contrib_tok) = mint_member_token(
        &server,
        "Pat Contrib",
        "pat-contrib",
        &[("alpha", MemberRole::Contributor)],
    )
    .await?;

    // 1) Owner-started active WorktreeEdit run dispatched via shared-Admin `hub_token` (and
    //    scoped agent token) -> 200 OK + server derives `trusted_origin == true` even when
    //    body sends `false`.
    let owner_run_id = claim_run_with(
        &server,
        ClaimRunSpec {
            project_slug: "alpha",
            agent_id: "worker-agent",
            scope_key: "channel:owner-edit",
            source: MessageSource::Web,
            author_id: "owner-admin",
            author_role: Some(AgentRole::Admin),
            profile: PermissionProfile::WorktreeEdit,
        },
    )
    .await?;
    for (label, tok) in [("shared-admin", &admin), ("scoped-agent", &hub_agent)] {
        let resp =
            post_dispatched_session_event(&server, "alpha", tok, &owner_run_id, "handoff", false)
                .await?;
        assert_eq!(resp.status(), StatusCode::OK, "{label} owner session-event");
        let last = observer
            .recorded_session_events()
            .last()
            .cloned()
            .context("owner dispatched session event")?;
        assert_eq!(last.kind, SessionLifecycleKind::Handoff);
        assert!(
            last.trusted_origin,
            "{label} active owner-only WorktreeEdit session-event must derive trusted_origin == true"
        );
    }

    // 2) Member-started active WorktreeEdit run (with delegation grant) dispatched via
    //    shared-Admin `hub_token` -> 200 OK on `alpha`, held by `member_gate` (`trusted_origin == false`,
    //    cross-project `beta` -> 403, owner-only `shutdown` -> 403).
    assert_member_held_dispatched_session_events(&server, &observer, &admin, &contrib_member_id)
        .await?;

    // 3) Unknown run ID with shared-Admin `hub_token` + dispatched headers -> 403 Forbidden.
    let unknown_resp = post_dispatched_session_event(
        &server,
        "alpha",
        &admin,
        "drun-unknown-session-event",
        "rotated",
        true,
    )
    .await?;
    assert_eq!(
        unknown_resp.status(),
        StatusCode::FORBIDDEN,
        "unknown dispatched run ID must remain rejected on member-enabled Hub"
    );

    // 4) Terminal (`Succeeded`) owner-started run -> 200 OK but `trusted_origin == false`.
    let _ = server
        .store
        .complete_dispatch_run(CompleteDispatchRun {
            run_id: owner_run_id.clone(),
            run_state: DispatchRunState::Succeeded,
            session_state: SessionState::Idle,
            session_id: None,
            clear_session_id: false,
            last_dispatched_seq: None,
            human_triggered: true,
            summary: Some("finished".to_string()),
            error: None,
            expected_agent_id: None,
            expected_worker_id: Some("test-worker".to_string()),
            worktree_branch: None,
            usage: None,
        })
        .await?;
    let terminal_resp =
        post_dispatched_session_event(&server, "alpha", &admin, &owner_run_id, "handoff", true)
            .await?;
    assert_eq!(terminal_resp.status(), StatusCode::OK);
    assert!(
        !observer
            .recorded_session_events()
            .last()
            .context("terminal session event")?
            .trusted_origin,
        "terminal run must derive trusted_origin == false on session-event"
    );

    Ok(())
}
