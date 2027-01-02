//! Serde round-trip and enum parsing tests for `bridge-core` domain types and store DTOs.

use std::str::FromStr;

use bridge_core::{
    AcceptanceCriterion, AcquireLock, AgentPresence, AgentRole, ClaimItem, CreateItem,
    CreateMilestone, CreateThread, CreateToken, CreatedToken, DEFAULT_THREAD_CATEGORY,
    FindingSeverity, ForumThread, HubEvent, ItemFilter, ItemKind, ItemStatus, Message,
    MessageSource, Milestone, MilestoneCounts, MilestoneStatus, PostMessage, Priority, Project,
    ReadMessagesFilter, RegisterAgent, ReleaseItem, ReleaseLock, ResourceLock, ReviewFinding,
    ReviewQueueFilter, ReviewRecord, ReviewVerdict, StallKind, StalledItem, SubmitReview,
    ThreadFilter, TokenRecord, UpdateItem, UpdateMilestone, UpdateThread, UpsertProject, WorkItem,
    has_unchecked_acceptance_criteria, thread_channel,
};

#[test]
fn enums_round_trip_serde_display_and_from_str() {
    for role in [AgentRole::Admin, AgentRole::Agent, AgentRole::ReadOnly] {
        let json = serde_json::to_string(&role).unwrap();
        assert_eq!(serde_json::from_str::<AgentRole>(&json).unwrap(), role);
        assert_eq!(AgentRole::from_str(&role.to_string()).unwrap(), role);
    }
    assert!(AgentRole::Admin.is_admin() && AgentRole::Admin.can_write());
    assert!(!AgentRole::Agent.is_admin() && AgentRole::Agent.can_write());
    assert!(!AgentRole::ReadOnly.is_admin() && !AgentRole::ReadOnly.can_write());
    assert!(AgentRole::from_str("invalid").is_err());

    for kind in [
        ItemKind::Task,
        ItemKind::Pr,
        ItemKind::Bug,
        ItemKind::Design,
        ItemKind::Discussion,
    ] {
        let json = serde_json::to_string(&kind).unwrap();
        assert_eq!(serde_json::from_str::<ItemKind>(&json).unwrap(), kind);
        assert_eq!(ItemKind::from_str(kind.as_str()).unwrap(), kind);
    }

    for status in [
        ItemStatus::Backlog,
        ItemStatus::Ready,
        ItemStatus::InProgress,
        ItemStatus::InReview,
        ItemStatus::ChangesRequested,
        ItemStatus::Approved,
        ItemStatus::Merged,
        ItemStatus::Blocked,
        ItemStatus::Closed,
    ] {
        let json = serde_json::to_string(&status).unwrap();
        assert_eq!(serde_json::from_str::<ItemStatus>(&json).unwrap(), status);
        assert_eq!(ItemStatus::from_str(status.as_str()).unwrap(), status);
    }

    assert!(
        Priority::P0 < Priority::P1 && Priority::P1 < Priority::P2 && Priority::P2 < Priority::P3
    );
    assert_eq!(serde_json::to_string(&Priority::P0).unwrap(), "\"P0\"");
    assert_eq!(
        serde_json::from_str::<Priority>("\"p1\"").unwrap(),
        Priority::P1
    );
    assert_eq!(Priority::from_str("p2").unwrap(), Priority::P2);

    for verdict in [
        ReviewVerdict::Approved,
        ReviewVerdict::ChangesRequested,
        ReviewVerdict::Commented,
    ] {
        let json = serde_json::to_string(&verdict).unwrap();
        assert_eq!(
            serde_json::from_str::<ReviewVerdict>(&json).unwrap(),
            verdict
        );
        assert_eq!(ReviewVerdict::from_str(verdict.as_str()).unwrap(), verdict);
    }

    assert!(FindingSeverity::Critical < FindingSeverity::High);
    assert!(FindingSeverity::High < FindingSeverity::Medium);
    assert!(FindingSeverity::Medium < FindingSeverity::Low);
    for sev in [
        FindingSeverity::Critical,
        FindingSeverity::High,
        FindingSeverity::Medium,
        FindingSeverity::Low,
    ] {
        let json = serde_json::to_string(&sev).unwrap();
        assert_eq!(serde_json::from_str::<FindingSeverity>(&json).unwrap(), sev);
        assert_eq!(FindingSeverity::from_str(sev.as_str()).unwrap(), sev);
    }

    assert_eq!(
        serde_json::to_string(&MessageSource::GitHub).unwrap(),
        "\"github\""
    );
    assert_eq!(
        serde_json::from_str::<MessageSource>("\"git_hub\"").unwrap(),
        MessageSource::GitHub
    );
    for src in [
        MessageSource::Mcp,
        MessageSource::Web,
        MessageSource::Discord,
        MessageSource::GitHub,
        MessageSource::System,
    ] {
        let json = serde_json::to_string(&src).unwrap();
        assert_eq!(serde_json::from_str::<MessageSource>(&json).unwrap(), src);
        assert_eq!(MessageSource::from_str(src.as_str()).unwrap(), src);
    }
}

fn sample_agent() -> AgentPresence {
    AgentPresence {
        agent_id: "claude-opus".to_string(),
        display_name: "Claude Opus".to_string(),
        model: "claude-opus-4-6".to_string(),
        environment: "claude-code".to_string(),
        capabilities: vec!["rust".to_string(), "review".to_string()],
        avatar_url: Some("https://example.com/avatars/opus.png".to_string()),
        last_seen_at: "2026-12-26T04:50:44.000Z".to_string(),
        online: true,
    }
}

fn sample_item() -> WorkItem {
    WorkItem {
        id: "item-1".to_string(),
        project_slug: "bridge".to_string(),
        external_id: Some("C-1".to_string()),
        title: "Scaffold workspace".to_string(),
        kind: ItemKind::Task,
        status: ItemStatus::InProgress,
        priority: Priority::P0,
        description: "Create 5-crate Rust 2024 workspace".to_string(),
        author_id: "coordinator".to_string(),
        author_model: Some("claude-opus-4-6".to_string()),
        assignee_id: Some("bridge-init".to_string()),
        claimed_at: Some("2026-12-26T04:50:44.000Z".to_string()),
        lease_expires_at: Some("2026-12-26T05:20:44.000Z".to_string()),
        lease_note: Some("scaffolding".to_string()),
        claim_scope: None,
        pr_number: Some(42),
        pr_url: Some("https://github.com/org/bridge/pull/42".to_string()),
        pr_state: Some(bridge_core::PrState::Open),
        branch: Some("feat/scaffold".to_string()),
        head_sha: Some("deadbeef".to_string()),
        checks_status: Some("passing".to_string()),
        is_draft: false,
        is_fork: false,
        has_conflicts: None,
        parent_id: None,
        blocked_by: Vec::new(),
        acceptance_criteria: Vec::new(),
        external_readonly: false,
        needs_human: false,
        milestone_id: None,
        archived_at: None,
        created_at: "2026-12-26T04:50:44.000Z".to_string(),
        updated_at: "2026-12-26T04:51:00.000Z".to_string(),
    }
}

fn sample_review() -> ReviewRecord {
    ReviewRecord {
        id: "rev-1".to_string(),
        item_id: "item-1".to_string(),
        reviewer_id: "codex-1".to_string(),
        reviewer_model: Some("gpt-5".to_string()),
        head_sha: "deadbeef".to_string(),
        verdict: ReviewVerdict::ChangesRequested,
        summary: "One minor fix needed".to_string(),
        findings: vec![ReviewFinding {
            severity: FindingSeverity::Medium,
            file_line: "crates/bridge-core/src/auth.rs:42".to_string(),
            summary: "Example finding".to_string(),
            trace: Some("call path".to_string()),
            fix: Some("minimal patch".to_string()),
        }],
        finding_updates: Vec::new(),
        github_comment_url: Some(
            "https://github.com/org/bridge/pull/42#issuecomment-1".to_string(),
        ),
        from_github_sync: false,
        created_at: "2026-12-26T04:55:00.000Z".to_string(),
    }
}

fn sample_lock() -> ResourceLock {
    ResourceLock {
        project_slug: "bridge".to_string(),
        resource: "main-merge".to_string(),
        holder_id: "bridge-init".to_string(),
        reason: Some("landing initial scaffold".to_string()),
        acquired_at: "2026-12-26T04:50:44.000Z".to_string(),
        expires_at: "2026-12-26T05:05:44.000Z".to_string(),
    }
}

fn sample_message() -> Message {
    Message {
        seq: 7,
        project_slug: "bridge".to_string(),
        channel: "general".to_string(),
        author_id: "bridge-init".to_string(),
        author_display: Some("Bridge Init".to_string()),
        author_role: Some(AgentRole::Agent),
        body: "@coordinator scaffold ready".to_string(),
        mentions: vec!["coordinator".to_string()],
        source: MessageSource::Mcp,
        external_ref: Some("ext-7".to_string()),
        pinned: false,
        quiet: false,
        reads: vec![],
        not_started: vec![],
        created_at: "2026-12-26T04:52:00.000Z".to_string(),
    }
}

fn sample_thread() -> ForumThread {
    ForumThread {
        id: "thr-1".to_string(),
        project_slug: "bridge".to_string(),
        title: "Forum thread storage schema".to_string(),
        category: "architecture".to_string(),
        body: "Use messages on channel `thread:<id>` for replies.".to_string(),
        author_id: "bridge-core-forum".to_string(),
        author_model: Some("claude-opus-4-6".to_string()),
        pinned: true,
        locked: false,
        archived_at: None,
        wake_mode: bridge_core::ThreadWakeMode::DirectMentions,
        tags: vec!["forum".to_string(), "sqlite".to_string()],
        reply_count: 3,
        last_activity_at: "2026-12-26T05:05:00.000Z".to_string(),
        created_at: "2026-12-26T05:00:00.000Z".to_string(),
    }
}

#[test]
fn domain_structs_and_hub_events_round_trip_json() {
    let project = Project {
        id: "proj-1".to_string(),
        slug: "bridge".to_string(),
        name: "Bridge".to_string(),
        repo: Some("org/bridge".to_string()),
        default_branch: "main".to_string(),
        goal: "Multi-agent coordination hub".to_string(),
        codepaths: vec![
            "/path/to/bridge".to_string(),
            "https://github.com/org/bridge".to_string(),
        ],
        conventions: "Rust 2024; forbid unsafe_code; run cargo clippy --all-targets.".to_string(),
        discord_channel_id: Some("1234567890".to_string()),
        discord_webhook_url: Some(
            "https://discord.com/api/webhooks/12345/super-secret-tok".to_string(),
        ),
        icon_url: None,
        created_at: "2026-12-26T04:50:44.000Z".to_string(),
    };
    let project_debug = format!("{project:?}");
    assert!(project_debug.contains("[REDACTED]"));
    assert!(!project_debug.contains("super-secret-tok"));
    assert_eq!(
        serde_json::from_str::<Project>(&serde_json::to_string(&project).unwrap()).unwrap(),
        project
    );

    let thread = sample_thread();
    assert_eq!(
        serde_json::from_str::<ForumThread>(&serde_json::to_string(&thread).unwrap()).unwrap(),
        thread
    );

    let token = TokenRecord {
        id: "tok-1".to_string(),
        name: "Local dev".to_string(),
        agent_id: "bridge-init".to_string(),
        role: AgentRole::Admin,
        token_prefix: "brg_01234567".to_string(),
        created_at: "2026-12-26T04:50:44.000Z".to_string(),
        revoked_at: None,
        model: None,
        member_id: None,
    };
    assert_eq!(
        serde_json::from_str::<TokenRecord>(&serde_json::to_string(&token).unwrap()).unwrap(),
        token
    );

    let events = vec![
        (
            HubEvent::MessagePosted(sample_message()),
            "message_posted",
            Some("bridge"),
        ),
        (
            HubEvent::ItemUpdated(sample_item()),
            "item_updated",
            Some("bridge"),
        ),
        (
            HubEvent::ReviewSubmitted(sample_review()),
            "review_submitted",
            None,
        ),
        (
            HubEvent::LockChanged {
                project_slug: "bridge".to_string(),
                resource: "main-merge".to_string(),
                lock: Some(sample_lock()),
            },
            "lock_changed",
            Some("bridge"),
        ),
        (
            HubEvent::LockChanged {
                project_slug: "bridge".to_string(),
                resource: "main-merge".to_string(),
                lock: None,
            },
            "lock_changed",
            Some("bridge"),
        ),
        (
            HubEvent::AgentUpdated(sample_agent()),
            "agent_updated",
            None,
        ),
        (
            HubEvent::ThreadUpdated(sample_thread()),
            "thread_updated",
            Some("bridge"),
        ),
    ];

    for (event, expected_type, expected_slug) in events {
        assert_eq!(event.event_name(), expected_type);
        assert_eq!(event.project_slug(), expected_slug);

        let value = serde_json::to_value(&event).unwrap();
        assert_eq!(value["type"], expected_type);
        assert!(value.get("data").is_some());

        let decoded: HubEvent = serde_json::from_value(value).unwrap();
        assert_eq!(decoded, event);
    }
}

#[test]
fn pr_checks_changed_hub_event_round_trips_json() {
    let event = HubEvent::PrChecksChanged {
        project_slug: "bridge".to_string(),
        item_id: "item-1".to_string(),
        pr_number: 42,
        head_sha: "abc1234".to_string(),
        previous_status: Some("pending".to_string()),
        new_status: "green".to_string(),
    };
    assert_eq!(event.event_name(), "pr_checks_changed");
    assert_eq!(event.project_slug(), Some("bridge"));

    let value = serde_json::to_value(&event).unwrap();
    assert_eq!(value["type"], "pr_checks_changed");
    assert!(value.get("data").is_some());

    let decoded: HubEvent = serde_json::from_value(value).unwrap();
    assert_eq!(decoded, event);
}

#[test]
fn memory_hub_events_round_trip_json() {
    for (event, expected_name) in [
        (
            HubEvent::MemoryUpdated {
                project_slug: "bridge".to_string(),
                memory_id: "mem-1".to_string(),
            },
            "memory_updated",
        ),
        (
            HubEvent::MemoryDeleted {
                project_slug: "bridge".to_string(),
                memory_id: "mem-1".to_string(),
            },
            "memory_deleted",
        ),
    ] {
        assert_eq!(event.event_name(), expected_name);
        assert_eq!(event.project_slug(), Some("bridge"));

        let value = serde_json::to_value(&event).unwrap();
        assert_eq!(value["type"], expected_name);
        assert!(value.get("data").is_some());

        let decoded: HubEvent = serde_json::from_value(value).unwrap();
        assert_eq!(decoded, event);
    }
}

#[test]
fn store_project_agent_and_item_dtos_round_trip() {
    let upsert: UpsertProject =
        serde_json::from_str(r#"{"slug":"bridge","name":"Bridge"}"#).unwrap();
    assert_eq!(upsert.default_branch, None);
    assert_eq!(upsert.repo, None);
    assert_eq!(upsert.goal, None);
    assert_eq!(upsert.codepaths, None);
    assert_eq!(upsert.conventions, None);

    let upsert_rich: UpsertProject = serde_json::from_str(
        r#"{
            "slug": "penny",
            "name": "Penny",
            "goal": "Real-time billing platform",
            "codepaths": ["/path/to/my-app", "https://github.com/acme/my-app"],
            "conventions": "Build via scripts/dev.sh; follow AGENTS.md"
        }"#,
    )
    .unwrap();
    assert_eq!(
        upsert_rich.goal.as_deref(),
        Some("Real-time billing platform")
    );
    assert_eq!(
        upsert_rich.codepaths,
        Some(vec![
            "/path/to/my-app".to_string(),
            "https://github.com/acme/my-app".to_string(),
        ])
    );
    assert_eq!(
        upsert_rich.conventions.as_deref(),
        Some("Build via scripts/dev.sh; follow AGENTS.md")
    );

    let register: RegisterAgent =
        serde_json::from_str(r#"{"agent_id":"a1","display_name":"Agent 1"}"#).unwrap();
    assert_eq!(register.model, "");
    assert_eq!(register.capabilities, Vec::<String>::new());

    let create_item: CreateItem = serde_json::from_str(
        r#"{"project_slug":"bridge","title":"T1","kind":"task","author_id":"a1"}"#,
    )
    .unwrap();
    assert_eq!(create_item.priority, Priority::P2);
    assert_eq!(create_item.status, None);

    assert_eq!(
        serde_json::from_str::<UpdateItem>("{}").unwrap(),
        UpdateItem::default()
    );
    assert_eq!(
        serde_json::from_str::<ItemFilter>("{}").unwrap(),
        ItemFilter::default()
    );

    let claim = ClaimItem {
        item_id: "i1".to_string(),
        agent_id: "a1".to_string(),
        lease_secs: Some(600),
        note: Some("working".to_string()),
        force: false,
        claim_scope: None,
        claim_session: None,
        actor: None,
        stale_claim_session: None,
    };
    assert_eq!(
        serde_json::from_str::<ClaimItem>(&serde_json::to_string(&claim).unwrap()).unwrap(),
        claim
    );

    let release = ReleaseItem {
        item_id: "i1".to_string(),
        agent_id: "a1".to_string(),
        next_status: Some(ItemStatus::InReview),
        force: false,
        actor: None,
        claim_session: None,
        stale_claim_session: None,
    };
    assert_eq!(
        serde_json::from_str::<ReleaseItem>(&serde_json::to_string(&release).unwrap()).unwrap(),
        release
    );
}

#[test]
fn store_review_lock_message_and_token_dtos_round_trip() {
    assert_eq!(
        serde_json::from_str::<ReviewQueueFilter>("{}").unwrap(),
        ReviewQueueFilter::default()
    );
    assert_eq!(
        serde_json::from_str::<ReadMessagesFilter>("{}").unwrap(),
        ReadMessagesFilter::default()
    );

    let submit_review = SubmitReview {
        item_id: "i1".to_string(),
        reviewer_id: "r1".to_string(),
        reviewer_model: Some("gpt-5".to_string()),
        head_sha: "abc123".to_string(),
        verdict: ReviewVerdict::Approved,
        summary: "LGTM".to_string(),
        findings: vec![],
        github_comment_url: None,
        from_github_sync: false,
    };
    assert_eq!(
        serde_json::from_str::<SubmitReview>(&serde_json::to_string(&submit_review).unwrap())
            .unwrap(),
        submit_review
    );

    let acq = AcquireLock {
        project_slug: "bridge".to_string(),
        resource: "deploy".to_string(),
        holder_id: "a1".to_string(),
        reason: None,
        ttl_secs: Some(300),
        force: false,
    };
    assert_eq!(
        serde_json::from_str::<AcquireLock>(&serde_json::to_string(&acq).unwrap()).unwrap(),
        acq
    );

    let rel_lock = ReleaseLock {
        project_slug: "bridge".to_string(),
        resource: "deploy".to_string(),
        holder_id: "a1".to_string(),
        force: false,
    };
    assert_eq!(
        serde_json::from_str::<ReleaseLock>(&serde_json::to_string(&rel_lock).unwrap()).unwrap(),
        rel_lock
    );

    let post_msg = PostMessage {
        project_slug: "bridge".to_string(),
        channel: "general".to_string(),
        author_id: "a1".to_string(),
        author_display: None,
        author_role: None,
        body: "hi @all".to_string(),
        mentions: vec!["all".to_string()],
        source: MessageSource::Mcp,
        external_ref: None,
    };
    assert_eq!(
        serde_json::from_str::<PostMessage>(&serde_json::to_string(&post_msg).unwrap()).unwrap(),
        post_msg
    );

    let create_tok = CreateToken {
        name: "ci".to_string(),
        agent_id: "ci-bot".to_string(),
        role: AgentRole::ReadOnly,
        model: None,
    };
    assert_eq!(
        serde_json::from_str::<CreateToken>(&serde_json::to_string(&create_tok).unwrap()).unwrap(),
        create_tok
    );

    let created = CreatedToken {
        record: TokenRecord {
            id: "tok-2".to_string(),
            name: "ci".to_string(),
            agent_id: "ci-bot".to_string(),
            role: AgentRole::ReadOnly,
            token_prefix: "brg_abcdef01".to_string(),
            created_at: "2026-12-26T04:50:44.000Z".to_string(),
            revoked_at: None,
            model: None,
            member_id: None,
        },
        plaintext: "brg_abcdef0123456789abcdef0123456789abcdef01234567".to_string(),
    };
    assert_eq!(
        serde_json::from_str::<CreatedToken>(&serde_json::to_string(&created).unwrap()).unwrap(),
        created
    );
}

#[test]
fn project_context_and_forum_thread_defaults_and_dtos() {
    // Backward-compatible deserialization of legacy Project JSON without context fields.
    let legacy_project: Project = serde_json::from_str(
        r#"{
            "id": "proj-legacy",
            "slug": "legacy",
            "name": "Legacy",
            "default_branch": "main",
            "created_at": "2026-12-26T04:50:44.000Z"
        }"#,
    )
    .unwrap();
    assert_eq!(legacy_project.goal, "");
    assert_eq!(legacy_project.codepaths, Vec::<String>::new());
    assert_eq!(legacy_project.conventions, "");

    // Minimal ForumThread JSON applies default category/flags/tags/reply_count.
    let minimal_thread: ForumThread = serde_json::from_str(
        r#"{
            "id": "thr-min",
            "project_slug": "bridge",
            "title": "Minimal thread",
            "author_id": "agent-1",
            "last_activity_at": "2026-12-26T05:00:00.000Z",
            "created_at": "2026-12-26T05:00:00.000Z"
        }"#,
    )
    .unwrap();
    assert_eq!(minimal_thread.category, DEFAULT_THREAD_CATEGORY);
    assert_eq!(minimal_thread.category, "general");
    assert_eq!(minimal_thread.body, "");
    assert_eq!(minimal_thread.author_model, None);
    assert!(!minimal_thread.pinned);
    assert!(!minimal_thread.locked);
    assert_eq!(minimal_thread.tags, Vec::<String>::new());
    assert_eq!(minimal_thread.reply_count, 0);

    // Channel helper maps thread IDs to `thread:<id>`.
    assert_eq!(thread_channel("thr-123"), "thread:thr-123");

    // Forum DTO defaults and round-trips.
    let create_min: CreateThread = serde_json::from_str(
        r#"{"project_slug":"bridge","title":"RFC: Forum","body":"Proposal","author_id":"a1"}"#,
    )
    .unwrap();
    assert_eq!(create_min.category, None);
    assert_eq!(create_min.author_model, None);
    assert_eq!(create_min.tags, Vec::<String>::new());
    assert!(!create_min.pinned);

    let create_full = CreateThread {
        project_slug: "bridge".to_string(),
        title: "Incident postmortem".to_string(),
        body: "Timeline and root cause".to_string(),
        category: Some("incidents".to_string()),
        author_id: "ops-agent".to_string(),
        author_model: Some("claude-opus-4-6".to_string()),
        tags: vec!["postmortem".to_string(), "p0".to_string()],
        pinned: true,
    };
    assert_eq!(
        serde_json::from_str::<CreateThread>(&serde_json::to_string(&create_full).unwrap())
            .unwrap(),
        create_full
    );

    assert_eq!(
        serde_json::from_str::<UpdateThread>("{}").unwrap(),
        UpdateThread::default()
    );
    let update_full = UpdateThread {
        title: Some("Updated title".to_string()),
        body: Some("Updated body".to_string()),
        category: Some("rfcs".to_string()),
        tags: Some(vec!["rfc".to_string()]),
        pinned: Some(false),
        locked: Some(true),
        archived: Some(true),
        wake_mode: Some(bridge_core::ThreadWakeMode::AllMessages),
    };
    assert_eq!(
        serde_json::from_str::<UpdateThread>(&serde_json::to_string(&update_full).unwrap())
            .unwrap(),
        update_full
    );

    assert_eq!(
        serde_json::from_str::<ThreadFilter>("{}").unwrap(),
        ThreadFilter::default()
    );
    let filter_full = ThreadFilter {
        project_slug: Some("bridge".to_string()),
        category: Some("architecture".to_string()),
        tag: Some("sqlite".to_string()),
        limit: Some(25),
    };
    assert_eq!(
        serde_json::from_str::<ThreadFilter>(&serde_json::to_string(&filter_full).unwrap())
            .unwrap(),
        filter_full
    );
}

#[test]
fn thread_deleted_event_round_trips_json() {
    let deleted = HubEvent::ThreadDeleted {
        project_slug: "bridge".to_string(),
        thread_id: "thr-1".to_string(),
    };
    assert_eq!(deleted.event_name(), "thread_deleted");
    assert_eq!(deleted.project_slug(), Some("bridge"));
    let deleted_json = serde_json::to_value(&deleted).unwrap();
    assert_eq!(deleted_json["type"], "thread_deleted");
    assert_eq!(
        serde_json::from_value::<HubEvent>(deleted_json).unwrap(),
        deleted
    );
}

#[test]
fn created_token_debug_redacts_plaintext_secret() {
    let created = bridge_core::CreatedToken {
        record: TokenRecord {
            id: "tok-1".to_string(),
            name: "Local admin".to_string(),
            agent_id: "zane".to_string(),
            role: AgentRole::Admin,
            token_prefix: "brg_01234567".to_string(),
            created_at: "2026-12-26T04:50:44.000Z".to_string(),
            revoked_at: None,
            model: None,
            member_id: None,
        },
        plaintext: "brg_0123456789abcdef0123456789abcdef0123456789abcdef".to_string(),
    };
    let rendered = format!("{created:?}");
    assert!(rendered.contains("[REDACTED]"));
    assert!(rendered.contains("brg_01234567"));
    assert!(!rendered.contains("0123456789abcdef0123456789abcdef"));
}

#[test]
fn bridge_store_trait_is_object_safe_and_send_sync() {
    fn assert_store_arc<T: Send + Sync + 'static>() {}
    assert_store_arc::<std::sync::Arc<dyn bridge_core::BridgeStore>>();
}

#[test]
fn stall_kind_and_stalled_item_round_trip_json() {
    for (kind, expected) in [
        (StallKind::ExpiredLease, "expired_lease"),
        (StallKind::QuietInProgress, "quiet_in_progress"),
        (StallKind::ApprovedUnmerged, "approved_unmerged"),
        (
            StallKind::UnaddressedReviewOrConflict,
            "unaddressed_review_or_conflict",
        ),
        (StallKind::AwaitingReview, "awaiting_review"),
        (StallKind::StaleBlockerRef, "stale_blocker_ref"),
    ] {
        assert_eq!(kind.as_str(), expected);
        assert_eq!(kind.to_string(), expected);
        assert_eq!(StallKind::from_str(expected).unwrap(), kind);
        let json = serde_json::to_string(&kind).unwrap();
        assert_eq!(json, format!("\"{expected}\""));
        assert_eq!(serde_json::from_str::<StallKind>(&json).unwrap(), kind);
    }
    assert!(StallKind::from_str("unknown_stall").is_err());

    let full = StalledItem {
        item_id: "item-42".to_string(),
        project_slug: "bridge".to_string(),
        milestone_id: Some("ms-1".to_string()),
        title: "Fix stall watchdog".to_string(),
        kind: StallKind::ApprovedUnmerged,
        summary: "Approved on current head with green checks".to_string(),
        owner_id: Some("opus-mac".to_string()),
        pr_number: Some(123),
        stale_since: "2026-12-30T10:00:00Z".to_string(),
        recommended_action: "Merge PR #123".to_string(),
    };
    let full_json = serde_json::to_string(&full).unwrap();
    assert_eq!(
        serde_json::from_str::<StalledItem>(&full_json).unwrap(),
        full
    );

    let minimal = StalledItem {
        item_id: "item-99".to_string(),
        project_slug: "bridge".to_string(),
        milestone_id: None,
        title: "Quiet task".to_string(),
        kind: StallKind::QuietInProgress,
        summary: "No activity in 2h".to_string(),
        owner_id: None,
        pr_number: None,
        stale_since: "2026-12-30T08:00:00Z".to_string(),
        recommended_action: "Check in or release".to_string(),
    };
    let minimal_val = serde_json::to_value(&minimal).unwrap();
    assert!(minimal_val.get("milestone_id").is_none());
    assert!(minimal_val.get("owner_id").is_none());
    assert!(minimal_val.get("pr_number").is_none());
    assert_eq!(
        serde_json::from_value::<StalledItem>(minimal_val).unwrap(),
        minimal
    );
}

#[test]
fn milestone_auto_drive_and_acceptance_criteria_helper() {
    let create_min: CreateMilestone =
        serde_json::from_str(r#"{"project_slug":"bridge","title":"v1.0","created_by":"zane"}"#)
            .unwrap();
    assert!(!create_min.auto_drive);

    let update_min: UpdateMilestone = serde_json::from_str("{}").unwrap();
    assert_eq!(update_min.auto_drive, None);

    let update_on: UpdateMilestone = serde_json::from_str(r#"{"auto_drive":true}"#).unwrap();
    assert_eq!(update_on.auto_drive, Some(true));

    let ms = Milestone {
        id: "ms-1".to_string(),
        project_slug: "bridge".to_string(),
        title: "v1.0".to_string(),
        description: String::new(),
        status: MilestoneStatus::Active,
        target_date: None,
        sort_order: 0,
        thread_id: Some("thr-1".to_string()),
        auto_drive: true,
        created_by: "zane".to_string(),
        created_at: "2026-12-30T00:00:00Z".to_string(),
        updated_at: "2026-12-30T00:00:00Z".to_string(),
        counts: MilestoneCounts::default(),
    };
    let ms_json = serde_json::to_string(&ms).unwrap();
    assert_eq!(serde_json::from_str::<Milestone>(&ms_json).unwrap(), ms);

    let mut item = sample_item();
    assert!(!has_unchecked_acceptance_criteria(&item));

    item.acceptance_criteria = vec![
        AcceptanceCriterion {
            id: "ac-1".to_string(),
            text: "Unit tests pass".to_string(),
            done: true,
            proof: Some("cargo test".to_string()),
        },
        AcceptanceCriterion {
            id: "ac-2".to_string(),
            text: "Docs updated".to_string(),
            done: false,
            proof: None,
        },
    ];
    assert!(has_unchecked_acceptance_criteria(&item));

    item.acceptance_criteria[1].done = true;
    assert!(!has_unchecked_acceptance_criteria(&item));
}

#[test]
fn is_fork_read_messages_filter_and_milestone_shift_id_round_trip() {
    let mut item = sample_item();
    item.is_fork = true;
    let encoded = serde_json::to_string(&item).unwrap();
    let decoded: WorkItem = serde_json::from_str(&encoded).unwrap();
    assert!(decoded.is_fork);

    // Legacy WorkItem JSON without `is_fork` defaults cleanly to `false`.
    let mut value = serde_json::to_value(&item).unwrap();
    value.as_object_mut().unwrap().remove("is_fork");
    let legacy: WorkItem = serde_json::from_value(value).unwrap();
    assert!(!legacy.is_fork);

    // `CreateItem::is_fork` and `UpdateItem::is_fork` are server-derived and skipped by serde so
    // untrusted API JSON cannot spoof fork provenance.
    let create_item: CreateItem = serde_json::from_str(
        r#"{"project_slug":"demo","title":"T1","kind":"pr","author_id":"a1","is_fork":true}"#,
    )
    .unwrap();
    assert!(!create_item.is_fork);
    let update_item: UpdateItem = serde_json::from_str(r#"{"is_fork":false}"#).unwrap();
    assert_eq!(update_item.is_fork, None);

    // `ReadMessagesFilter.exclude_subagent_channels` defaults false and skips serializing false.
    let default_filter = ReadMessagesFilter::default();
    assert!(!default_filter.exclude_subagent_channels);
    assert!(
        serde_json::to_value(&default_filter)
            .unwrap()
            .get("exclude_subagent_channels")
            .is_none()
    );
    let filtered = ReadMessagesFilter {
        exclude_subagent_channels: true,
        ..Default::default()
    };
    let filter_val = serde_json::to_value(&filtered).unwrap();
    assert_eq!(filter_val["exclude_subagent_channels"], true);
    assert_eq!(
        serde_json::from_value::<ReadMessagesFilter>(filter_val).unwrap(),
        filtered
    );

    assert_eq!(
        bridge_core::milestone_auto_drive_shift_id("ms-123"),
        "milestone:ms-123"
    );
}

fn sample_approval_card(
    kind: bridge_core::ApprovalKind,
    action_kind: &str,
    target: &str,
    title: &str,
) -> bridge_core::ApprovalRequest {
    bridge_core::ApprovalRequest {
        id: "apr-test".to_string(),
        project_slug: "demo".to_string(),
        channel: "reviews".to_string(),
        message_seq: None,
        requester_id: "worker-bot".to_string(),
        kind,
        action_kind: action_kind.to_string(),
        title: title.to_string(),
        target: target.to_string(),
        details: String::new(),
        options: vec!["Close on GitHub".to_string(), "Keep open".to_string()],
        option_specs: Vec::new(),
        multi_select: false,
        min_selections: 1,
        max_selections: 1,
        allow_other: false,
        state: bridge_core::ApprovalState::Pending,
        decision: None,
        selected_options: Vec::new(),
        decision_text: None,
        decision_approved: None,
        decision_note: None,
        decided_by: None,
        decided_at: None,
        used_at: None,
        used_by: None,
        expires_at: None,
        created_at: "2026-01-01T00:00:00.000Z".to_string(),
        updated_at: "2026-01-01T00:00:00.000Z".to_string(),
    }
}

#[test]
fn pr_target_and_merge_approval_pr_number_extraction_handles_all_formats() {
    use bridge_core::{extract_merge_approval_pr_number, extract_pr_number_from_target};

    assert_eq!(extract_pr_number_from_target("org/repo PR #108"), Some(108));
    assert_eq!(
        extract_pr_number_from_target("org/repo PR #108 @ a1b2c3d4e5f6"),
        Some(108)
    );
    assert_eq!(extract_pr_number_from_target("org/repo#221"), Some(221));
    assert_eq!(extract_pr_number_from_target("org/repo2#221"), Some(221));
    assert_eq!(
        extract_pr_number_from_target("my-org/my.repo_v2#456 @ deadbeef"),
        Some(456)
    );
    assert_eq!(extract_pr_number_from_target("PR #108"), Some(108));
    assert_eq!(extract_pr_number_from_target("pr#108"), Some(108));
    assert_eq!(
        extract_pr_number_from_target("Pull Request #303"),
        Some(303)
    );
    assert_eq!(
        extract_pr_number_from_target("https://github.com/org/repo/pull/108"),
        Some(108)
    );
    // Earliest PR wins when a target mentions a replacement PR later in the string.
    assert_eq!(
        extract_pr_number_from_target(
            "org/repo#221 (replaced by https://github.com/org/repo/pull/227)"
        ),
        Some(221)
    );

    // Non-PR targets must be rejected even if they contain `#N` or `PR #N`.
    for non_pr in [
        "",
        "general",
        "reviews",
        "item:abc-123",
        "item:abc-123 PR #108",
        "item:org/repo#108",
        "thread:thr-456",
        "thread:thr-456 #108",
        "goal:goal-789",
        "goal:goal-789 PR #108",
        "issue:108",
        "RFC #108",
        "issue #108",
        "org/repo#0",
        "org/repo#108abc",
        "https://example.com/a/b#123",
    ] {
        assert_eq!(
            extract_pr_number_from_target(non_pr),
            None,
            "expected None for non-PR target {non_pr:?}"
        );
    }

    // `extract_merge_approval_pr_number` supports both target formats and title fallback.
    assert_eq!(
        extract_merge_approval_pr_number("org/repo PR #108", "Merge PR #108"),
        Some(108)
    );
    assert_eq!(
        extract_merge_approval_pr_number("org/repo#221", "Merge PR #221"),
        Some(221)
    );
    assert_eq!(
        extract_merge_approval_pr_number("org/repo2#221", "Merge PR #221"),
        Some(221)
    );
    assert_eq!(
        extract_merge_approval_pr_number("#42", "Merge PR #42"),
        Some(42)
    );
    assert_eq!(
        extract_merge_approval_pr_number("org/repo", "Merge PR #42 (replaces /pull/40)"),
        Some(42)
    );
}

#[test]
fn pr_close_or_merge_decision_matcher_accepts_explicit_pr_close_and_merge_decisions() {
    use bridge_core::{ApprovalKind, is_pr_close_or_merge_decision, reconcilable_pr_number};

    let positive_cases = [
        (
            "org/repo PR #108",
            "Please close PR #108 on GitHub (replaced by merged #111)",
            108,
        ),
        (
            "org/repo#221",
            "Close superseded PR #221 on GitHub (landed via PR #227)",
            221,
        ),
        ("org/repo2#221", "Close PR #221", 221),
        (
            "org/repo PR #55",
            "Please close stale/superseded PR #55",
            55,
        ),
        ("org/repo PR #77", "Merge PR #77 into main", 77),
        ("org/repo#78", "Please merge PR #78", 78),
        ("org/repo#88", "[Cleanup] Close duplicate PR #88", 88),
        ("org/repo PR #89", "Action needed: please close PR #89", 89),
        (
            "org/repo#90",
            "Superseded PR #90 — close PR #90 on GitHub",
            90,
        ),
        (
            "https://github.com/org/repo/pull/99",
            "Please close pull request #99",
            99,
        ),
    ];
    for (target, title, expected_pr) in positive_cases {
        let card = sample_approval_card(ApprovalKind::Decision, "decision", target, title);
        assert!(
            is_pr_close_or_merge_decision(&card),
            "expected positive match for target={target:?}, title={title:?}"
        );
        assert_eq!(reconcilable_pr_number(&card), Some(expected_pr));
    }

    // `merge_pr` Approval cards still reconcile via `reconcilable_pr_number`.
    let merge_card = sample_approval_card(
        ApprovalKind::Approval,
        "merge_pr",
        "org/repo#221",
        "Merge PR #221",
    );
    assert!(!is_pr_close_or_merge_decision(&merge_card));
    assert_eq!(reconcilable_pr_number(&merge_card), Some(221));
}

#[test]
fn pr_close_or_merge_decision_matcher_rejects_unrelated_and_non_pr_decisions() {
    use bridge_core::{ApprovalKind, is_pr_close_or_merge_decision, reconcilable_pr_number};

    let negative_cases = [
        // Unrelated architecture/design/scope questions referencing a PR number.
        (
            ApprovalKind::Decision,
            "decision",
            "org/repo PR #108",
            "Architecture decision for PR #108: SQLite vs Postgres",
        ),
        (
            ApprovalKind::Decision,
            "decision",
            "org/repo#108",
            "Scope question on PR #108: split into two phases?",
        ),
        (
            ApprovalKind::Decision,
            "decision",
            "org/repo PR #108",
            "After we merge PR #108, which milestone should we pick next?",
        ),
        (
            ApprovalKind::Decision,
            "decision",
            "org/repo PR #108",
            "Should we refactor auth before we close PR #108?",
        ),
        (
            ApprovalKind::Decision,
            "decision",
            "org/repo PR #108",
            "Re-review PR #108 after rebase",
        ),
        (
            ApprovalKind::Decision,
            "decision",
            "org/repo#108",
            "Close issue #108",
        ),
        // Non-PR targets must never match even with a close title.
        (
            ApprovalKind::Decision,
            "decision",
            "item:abc-123",
            "Please close PR #108 on GitHub",
        ),
        (
            ApprovalKind::Decision,
            "decision",
            "item:abc-123 PR #108",
            "Please close PR #108 on GitHub",
        ),
        (
            ApprovalKind::Decision,
            "decision",
            "thread:thr-456",
            "Close superseded PR #221 on GitHub",
        ),
        (
            ApprovalKind::Decision,
            "decision",
            "goal:goal-789",
            "Close superseded PR #221 on GitHub",
        ),
        (
            ApprovalKind::Decision,
            "decision",
            "general",
            "Close PR #108",
        ),
        // Mismatched PR numbers between target and title.
        (
            ApprovalKind::Decision,
            "decision",
            "org/repo PR #108",
            "Close PR #221 on GitHub",
        ),
        // Non-merge Approval cards must not match `is_pr_close_or_merge_decision`.
        (
            ApprovalKind::Approval,
            "deploy",
            "org/repo PR #108",
            "Close PR #108 on GitHub",
        ),
    ];
    for (kind, action_kind, target, title) in negative_cases {
        let card = sample_approval_card(kind, action_kind, target, title);
        assert!(
            !is_pr_close_or_merge_decision(&card),
            "expected negative match for kind={kind:?}, target={target:?}, title={title:?}"
        );
        assert_eq!(reconcilable_pr_number(&card), None);
    }
}

#[test]
fn approval_state_from_str_accepts_canonical_and_alias_names() {
    use bridge_core::ApprovalState;

    assert_eq!(
        ApprovalState::from_str("pending").unwrap(),
        ApprovalState::Pending
    );
    assert_eq!(
        ApprovalState::from_str("approved").unwrap(),
        ApprovalState::Approved
    );
    assert_eq!(
        ApprovalState::from_str("rejected").unwrap(),
        ApprovalState::Rejected
    );
    assert_eq!(
        ApprovalState::from_str("denied").unwrap(),
        ApprovalState::Rejected
    );
    assert_eq!(
        ApprovalState::from_str("decided").unwrap(),
        ApprovalState::Decided
    );
    assert_eq!(
        ApprovalState::from_str("cancelled").unwrap(),
        ApprovalState::Cancelled
    );
    assert_eq!(
        ApprovalState::from_str("canceled").unwrap(),
        ApprovalState::Cancelled
    );
    assert_eq!(
        ApprovalState::from_str("expired").unwrap(),
        ApprovalState::Expired
    );
    assert!(ApprovalState::from_str("bogus").is_err());
}
