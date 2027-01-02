//! Core `SqliteStore` integration & concurrency tests: projects, agents, items, leases,
//! 10-way concurrent claim race, and file-backed persistence.

use std::path::PathBuf;
use std::sync::Arc;

use bridge_core::{
    BridgeError, BridgeStore, ClaimItem, CreateItem, DEFAULT_AGENT_ONLINE_TTL_SECS, HubEvent,
    ItemFilter, ItemKind, ItemStatus, Priority, RegisterAgent, ReleaseItem, UpdateItem,
    UpsertProject, WorkItem, format_timestamp, now_utc,
};
use bridge_store::SqliteStore;
use jiff::SignedDuration;
use rusqlite::{Connection, params};
use tokio::sync::Barrier;
use tokio::sync::broadcast::error::TryRecvError;
use uuid::Uuid;

struct TempDbGuard(PathBuf);

impl TempDbGuard {
    fn new(prefix: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("bridge-store-{prefix}-{}", Uuid::new_v4()));
        Self(dir.join("bridge.db"))
    }
}

impl Drop for TempDbGuard {
    fn drop(&mut self) {
        if let Some(parent) = self.0.parent() {
            let _ = std::fs::remove_dir_all(parent);
        }
    }
}

fn task_input(project: &str, title: &str, status: Option<ItemStatus>) -> CreateItem {
    CreateItem {
        project_slug: project.to_string(),
        external_id: None,
        title: title.to_string(),
        kind: ItemKind::Task,
        status,
        priority: Priority::P2,
        description: String::new(),
        author_id: "coordinator".to_string(),
        author_model: None,
        pr_number: None,
        pr_url: None,
        branch: None,
        head_sha: None,
        checks_status: None,
        is_draft: false,
        is_fork: false,
        parent_id: None,
        blocked_by: Vec::new(),
        acceptance_criteria: Vec::new(),
        external_readonly: false,
        needs_human: false,
        milestone_id: None,
        from_github_sync: false,
        allow_checks_event: false,
    }
}

#[tokio::test]
async fn projects_context_upsert_and_agents_crud() {
    let store = SqliteStore::open_in_memory().expect("open in-memory store");

    let p1 = store
        .upsert_project(UpsertProject {
            slug: "penny".to_string(),
            name: "Penny".to_string(),
            repo: Some("org/penny".to_string()),
            default_branch: Some("develop".to_string()),
            goal: Some("Real-time billing platform".to_string()),
            codepaths: Some(vec!["/path/to/my-app".to_string()]),
            conventions: Some("Build in dev.sh".to_string()),
            discord_channel_id: Some("111222333".to_string()),
            discord_webhook_url: Some(
                "https://discord.com/api/webhooks/123456/secret-webhook-token".to_string(),
            ),
        })
        .await
        .expect("insert penny");
    assert_eq!(p1.default_branch, "develop");

    let p2 = store
        .upsert_project(UpsertProject {
            slug: "bridge".to_string(),
            name: "Bridge".to_string(),
            repo: None,
            default_branch: None,
            goal: None,
            codepaths: None,
            conventions: None,
            discord_channel_id: None,
            discord_webhook_url: None,
        })
        .await
        .expect("insert bridge");
    assert_eq!(p2.default_branch, "main");
    assert_eq!(p2.goal, "");
    assert_eq!(p2.codepaths, Vec::<String>::new());

    // Partial upsert preserves omitted optional fields (including non-main default_branch) and keeps original ID + created_at.
    let updated = store
        .upsert_project(UpsertProject {
            slug: "penny".to_string(),
            name: "Penny Engine".to_string(),
            repo: None,
            default_branch: None,
            goal: None,
            codepaths: None,
            conventions: Some("Use cargo nextest".to_string()),
            discord_channel_id: None,
            discord_webhook_url: None,
        })
        .await
        .expect("update penny");
    assert_eq!(updated.id, p1.id);
    assert_eq!(updated.created_at, p1.created_at);
    assert_eq!(updated.repo.as_deref(), Some("org/penny"));
    assert_eq!(updated.default_branch, "develop");
    assert_eq!(updated.goal, "Real-time billing platform");
    assert_eq!(updated.codepaths, vec!["/path/to/my-app"]);
    assert_eq!(updated.conventions, "Use cargo nextest");
    assert_eq!(updated.discord_channel_id.as_deref(), Some("111222333"));
    assert_eq!(
        updated.discord_webhook_url.as_deref(),
        Some("https://discord.com/api/webhooks/123456/secret-webhook-token")
    );

    // Blank default_branch on update also preserves the stored branch.
    let blank_branch = store
        .upsert_project(UpsertProject {
            slug: "penny".to_string(),
            name: "Penny Engine".to_string(),
            repo: None,
            default_branch: Some("   ".to_string()),
            goal: None,
            codepaths: None,
            conventions: None,
            discord_channel_id: None,
            discord_webhook_url: None,
        })
        .await
        .expect("update penny with blank default_branch");
    assert_eq!(blank_branch.default_branch, "develop");

    let slugs: Vec<String> = store
        .list_projects()
        .await
        .expect("list projects")
        .into_iter()
        .map(|p| p.slug)
        .collect();
    assert_eq!(slugs, vec!["bridge", "penny"]);
    assert_eq!(
        store.get_project("penny").await.expect("get"),
        Some(updated)
    );
    assert!(store.get_project("missing").await.expect("get").is_none());
}

#[tokio::test]
async fn project_upsert_normalizes_blank_repo_and_discord_channel_to_null() {
    let store = SqliteStore::open_in_memory().expect("open in-memory store");
    let upsert = |slug: &str, name: &str, repo: Option<&str>, discord: Option<&str>| {
        store.upsert_project(UpsertProject {
            slug: slug.to_string(),
            name: name.to_string(),
            repo: repo.map(str::to_string),
            default_branch: None,
            goal: None,
            codepaths: None,
            conventions: None,
            discord_channel_id: discord.map(str::to_string),
            discord_webhook_url: None,
        })
    };

    // Inserting blank/whitespace repo and discord_channel_id stores NULL (None).
    let blank = upsert("blank", "Blank", Some("   "), Some("   "))
        .await
        .expect("insert blank project");
    assert_eq!(blank.repo, None);
    assert_eq!(blank.discord_channel_id, None);
    assert_eq!(
        store.get_project("blank").await.expect("get blank"),
        Some(blank)
    );

    // Inserting padded values trims them; updating with None preserves them.
    let seeded = upsert("app", "App", Some("  org/app  "), Some("  123456  "))
        .await
        .expect("insert app");
    assert_eq!(seeded.repo.as_deref(), Some("org/app"));
    assert_eq!(seeded.discord_channel_id.as_deref(), Some("123456"));

    let preserved = upsert("app", "App Renamed", None, None)
        .await
        .expect("preserve app fields");
    assert_eq!(preserved.repo.as_deref(), Some("org/app"));
    assert_eq!(preserved.discord_channel_id.as_deref(), Some("123456"));

    // Updating with empty strings clears both fields to NULL (None), not "".
    let cleared = upsert("app", "App Renamed", Some(""), Some(""))
        .await
        .expect("clear app fields");
    assert_eq!(cleared.repo, None);
    assert_eq!(cleared.discord_channel_id, None);
    let reloaded = store
        .get_project("app")
        .await
        .expect("reload cleared app")
        .expect("app exists");
    assert_eq!(reloaded.repo, None);
    assert_eq!(reloaded.discord_channel_id, None);

    // Re-set and clear with whitespace-only strings as well.
    upsert("app", "App Renamed", Some("org/app"), Some("123456"))
        .await
        .expect("re-set app fields");
    let ws_cleared = upsert("app", "App Renamed", Some("  \t "), Some("  \t "))
        .await
        .expect("whitespace-clear app fields");
    assert_eq!(ws_cleared.repo, None);
    assert_eq!(ws_cleared.discord_channel_id, None);
}

#[tokio::test]
async fn agents_register_list_and_case_insensitive_get() {
    let store = SqliteStore::open_in_memory().expect("open in-memory store");

    store
        .register_agent(RegisterAgent {
            agent_id: "neon".to_string(),
            display_name: "Neon".to_string(),
            model: "gemini-2.5-pro".to_string(),
            environment: "antigravity".to_string(),
            capabilities: vec!["rust".to_string(), "review".to_string()],
            avatar_url: Some("https://example.com/neon.png".to_string()),
        })
        .await
        .expect("register neon");
    store
        .register_agent(RegisterAgent {
            agent_id: "claude-opus".to_string(),
            display_name: "Claude Opus".to_string(),
            model: "claude-opus-4-6".to_string(),
            environment: "claude-code".to_string(),
            capabilities: vec!["rust".to_string()],
            avatar_url: None,
        })
        .await
        .expect("register opus");

    let agents = store.list_agents().await.expect("list agents");
    let ids: Vec<&str> = agents.iter().map(|a| a.agent_id.as_str()).collect();
    assert_eq!(ids, vec!["claude-opus", "neon"]);
    assert!(agents.iter().all(|a| a.online));
    let fetched_neon = store
        .get_agent("NEON")
        .await
        .expect("get neon")
        .expect("neon exists");
    assert_eq!(
        fetched_neon.avatar_url.as_deref(),
        Some("https://example.com/neon.png")
    );
}

#[tokio::test]
async fn touch_agent_unregistered_returns_none_and_inserts_nothing() {
    let store = SqliteStore::open_in_memory().expect("open in-memory store");
    let mut rx = store.subscribe();

    assert!(
        store
            .touch_agent("zane-admin")
            .await
            .expect("touch unregistered")
            .is_none()
    );
    assert!(
        store
            .touch_agent("   ")
            .await
            .expect("touch blank")
            .is_none()
    );

    assert!(
        store.list_agents().await.expect("list agents").is_empty(),
        "touch_agent must never insert a phantom agent row"
    );
    assert!(matches!(rx.try_recv(), Err(TryRecvError::Empty)));
}

#[tokio::test]
async fn touch_agent_offline_transitions_online_and_emits_event_only_on_transition() {
    let guard = TempDbGuard::new("touch-agent");
    let store = SqliteStore::open(&guard.0).expect("open file store");

    store
        .register_agent(RegisterAgent {
            agent_id: "opus-mac".to_string(),
            display_name: "Tuppence".to_string(),
            model: "claude-opus-4-6".to_string(),
            environment: "claude-code".to_string(),
            capabilities: vec!["rust".to_string()],
            avatar_url: None,
        })
        .await
        .expect("register opus-mac");

    let mut rx = store.subscribe();

    // Touching an already-online agent refreshes last_seen_at without emitting AgentUpdated.
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    let still_online = store
        .touch_agent("opus-mac")
        .await
        .expect("touch online")
        .expect("agent exists");
    assert!(still_online.online);
    assert!(matches!(rx.try_recv(), Err(TryRecvError::Empty)));

    // Backdate last_seen_at strictly past the online TTL window via SQLite.
    let stale_ts = format_timestamp(
        now_utc()
            .checked_sub(SignedDuration::from_secs(
                DEFAULT_AGENT_ONLINE_TTL_SECS + 60,
            ))
            .expect("compute stale timestamp"),
    );
    {
        let conn = Connection::open(&guard.0).expect("open raw sqlite");
        conn.execute(
            "UPDATE agents SET last_seen_at = ?1 WHERE agent_id = ?2",
            params![&stale_ts, "opus-mac"],
        )
        .expect("backdate last_seen_at");
    }

    let before = store
        .get_agent("opus-mac")
        .await
        .expect("get offline agent")
        .expect("agent exists");
    assert!(!before.online, "backdated agent should report offline");
    assert_eq!(before.last_seen_at, stale_ts);

    // Touching an offline agent (case-insensitive) updates last_seen_at, flips online=true,
    // and emits exactly one HubEvent::AgentUpdated.
    let woke = store
        .touch_agent("OPUS-MAC")
        .await
        .expect("touch offline agent")
        .expect("agent exists");
    assert_eq!(woke.agent_id, "opus-mac");
    assert_eq!(woke.display_name, "Tuppence");
    assert!(woke.online);
    assert!(woke.last_seen_at > stale_ts);

    let event = rx
        .try_recv()
        .expect("offline->online transition must emit AgentUpdated");
    assert_eq!(event, HubEvent::AgentUpdated(woke.clone()));
    assert!(matches!(rx.try_recv(), Err(TryRecvError::Empty)));

    // Subsequent touch while already online updates last_seen_at and does NOT emit again.
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    let refreshed_again = store
        .touch_agent("opus-mac")
        .await
        .expect("touch already-online agent")
        .expect("agent exists");
    assert!(refreshed_again.online);
    assert!(refreshed_again.last_seen_at > woke.last_seen_at);
    assert!(matches!(rx.try_recv(), Err(TryRecvError::Empty)));

    let persisted = store
        .get_agent("opus-mac")
        .await
        .expect("get persisted agent")
        .expect("agent exists");
    assert!(persisted.online);
    assert_eq!(persisted.last_seen_at, refreshed_again.last_seen_at);
}

#[tokio::test]
async fn touch_agent_concurrent_offline_race_emits_single_agent_updated_event() {
    let guard = TempDbGuard::new("touch-race");
    let store = Arc::new(SqliteStore::open(&guard.0).expect("open file store"));

    store
        .register_agent(RegisterAgent {
            agent_id: "opus-mac".to_string(),
            display_name: "Tuppence".to_string(),
            model: "claude-opus-4-6".to_string(),
            environment: "claude-code".to_string(),
            capabilities: vec![],
            avatar_url: None,
        })
        .await
        .expect("register opus-mac");

    {
        let conn = Connection::open(&guard.0).expect("open raw sqlite");
        conn.execute(
            "UPDATE agents SET last_seen_at = ?1 WHERE agent_id = ?2",
            params!["2020-01-01T00:00:00.000Z", "opus-mac"],
        )
        .expect("backdate last_seen_at");
    }

    let mut rx = store.subscribe();
    let callers = 8_usize;
    let barrier = Arc::new(Barrier::new(callers));
    let mut handles = Vec::with_capacity(callers);

    for _ in 0..callers {
        let store = Arc::clone(&store);
        let barrier = Arc::clone(&barrier);
        handles.push(tokio::spawn(async move {
            barrier.wait().await;
            store.touch_agent("opus-mac").await
        }));
    }

    for handle in handles {
        let presence = handle
            .await
            .expect("task joined")
            .expect("touch succeeded")
            .expect("agent exists");
        assert!(presence.online);
    }

    let mut agent_events = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        agent_events.push(ev);
    }
    assert_eq!(
        agent_events.len(),
        1,
        "atomic transaction must emit exactly one AgentUpdated on concurrent offline touch"
    );
    assert!(matches!(agent_events[0], HubEvent::AgentUpdated(_)));
}

#[tokio::test]
async fn work_items_crud_filtering_and_pr_uniqueness() {
    let store = SqliteStore::open_in_memory().expect("open store");

    let mut pr_input = task_input("bridge", "Build SQLite store", None);
    pr_input.priority = Priority::P1;
    pr_input.pr_number = Some(101);
    pr_input.head_sha = Some("sha-101".to_string());
    let item1 = store.create_item(pr_input).await.expect("create item1");
    assert_eq!(item1.status, ItemStatus::Ready);

    // Duplicate (project_slug, pr_number) is rejected by the partial unique index.
    let mut dup_input = task_input("bridge", "Duplicate PR", Some(ItemStatus::InReview));
    dup_input.kind = ItemKind::Pr;
    dup_input.pr_number = Some(101);
    assert!(matches!(
        store.create_item(dup_input).await,
        Err(BridgeError::InvalidInput(_))
    ));

    // Multiple items with pr_number = None are permitted; P0 sorts before P1.
    let mut bug_input = task_input("bridge", "Critical fix", Some(ItemStatus::Backlog));
    bug_input.kind = ItemKind::Bug;
    bug_input.priority = Priority::P0;
    let item2 = store.create_item(bug_input).await.expect("create item2");

    let by_pr = store
        .find_item_by_pr("bridge", 101)
        .await
        .expect("find by pr")
        .expect("item exists");
    assert_eq!(by_pr.id, item1.id);

    let patched = store
        .update_item(
            &item1.id,
            UpdateItem {
                title: Some("Build SQLite store v2".to_string()),
                head_sha: Some("sha-102".to_string()),
                ..Default::default()
            },
        )
        .await
        .expect("update item");
    assert_eq!(patched.title, "Build SQLite store v2");
    assert_eq!(patched.head_sha.as_deref(), Some("sha-102"));
    assert_eq!(patched.priority, Priority::P1);

    let all = store
        .list_items(ItemFilter {
            project_slug: Some("bridge".to_string()),
            ..Default::default()
        })
        .await
        .expect("list items");
    let order: Vec<&str> = all.iter().map(|i| i.id.as_str()).collect();
    assert_eq!(order, vec![item2.id.as_str(), item1.id.as_str()]);

    let bugs = store
        .list_items(ItemFilter {
            kind: Some(ItemKind::Bug),
            limit: Some(1),
            ..Default::default()
        })
        .await
        .expect("list bugs");
    assert_eq!(bugs.len(), 1);
    assert_eq!(bugs[0].id, item2.id);

    assert!(matches!(
        store.update_item("missing-id", UpdateItem::default()).await,
        Err(BridgeError::NotFound(_))
    ));
}

#[tokio::test]
async fn item_claim_renewal_expiry_and_force() {
    let store = SqliteStore::open_in_memory().expect("open store");
    let item = store
        .create_item(task_input(
            "bridge",
            "Lease test",
            Some(ItemStatus::Backlog),
        ))
        .await
        .expect("create item");

    // Claiming promotes Backlog -> InProgress.
    let claimed = store
        .claim_item(ClaimItem {
            item_id: item.id.clone(),
            agent_id: "agent-a".to_string(),
            lease_secs: Some(600),
            note: Some("starting".to_string()),
            force: false,
            claim_scope: None,
            claim_session: None,
            actor: None,
            stale_claim_session: None,
        })
        .await
        .expect("agent-a claims");
    assert_eq!(claimed.status, ItemStatus::InProgress);
    assert_eq!(claimed.assignee_id.as_deref(), Some("agent-a"));
    assert_eq!(claimed.lease_note.as_deref(), Some("starting"));

    // Another agent receives AlreadyClaimed while lease is live.
    let conflict = store
        .claim_item(ClaimItem {
            item_id: item.id.clone(),
            agent_id: "agent-b".to_string(),
            lease_secs: Some(600),
            note: None,
            force: false,
            claim_scope: None,
            claim_session: None,
            actor: None,
            stale_claim_session: None,
        })
        .await;
    assert!(matches!(
        conflict,
        Err(BridgeError::AlreadyClaimed { ref holder, .. }) if holder == "agent-a"
    ));

    // Same agent renews with ttl = 0 -> immediately expired so agent-b can claim without force.
    let renewed = store
        .claim_item(ClaimItem {
            item_id: item.id.clone(),
            agent_id: "agent-a".to_string(),
            lease_secs: Some(0),
            note: Some("expiring now".to_string()),
            force: false,
            claim_scope: None,
            claim_session: None,
            actor: None,
            stale_claim_session: None,
        })
        .await
        .expect("agent-a renews");
    assert_eq!(renewed.lease_note.as_deref(), Some("expiring now"));

    let claimed_b = store
        .claim_item(ClaimItem {
            item_id: item.id.clone(),
            agent_id: "agent-b".to_string(),
            lease_secs: Some(600),
            note: Some("took over expired lease".to_string()),
            force: false,
            claim_scope: None,
            claim_session: None,
            actor: None,
            stale_claim_session: None,
        })
        .await
        .expect("agent-b claims expired item");
    assert_eq!(claimed_b.assignee_id.as_deref(), Some("agent-b"));

    // Force overrides an active lease held by another agent.
    let forced = store
        .claim_item(ClaimItem {
            item_id: item.id.clone(),
            agent_id: "admin-1".to_string(),
            lease_secs: Some(300),
            note: Some("override".to_string()),
            force: true,
            claim_scope: None,
            claim_session: None,
            actor: None,
            stale_claim_session: None,
        })
        .await
        .expect("force claim");
    assert_eq!(forced.assignee_id.as_deref(), Some("admin-1"));
}

#[tokio::test]
async fn item_release_enforcement_and_status_transition() {
    let store = SqliteStore::open_in_memory().expect("open store");
    let item = store
        .create_item(task_input(
            "bridge",
            "Release test",
            Some(ItemStatus::Ready),
        ))
        .await
        .expect("create item");

    store
        .claim_item(ClaimItem {
            item_id: item.id.clone(),
            agent_id: "agent-a".to_string(),
            lease_secs: Some(600),
            note: Some("working".to_string()),
            force: false,
            claim_scope: None,
            claim_session: None,
            actor: None,
            stale_claim_session: None,
        })
        .await
        .expect("claim");

    // Non-holder cannot release without force.
    assert!(matches!(
        store
            .release_item(ReleaseItem {
                item_id: item.id.clone(),
                agent_id: "agent-b".to_string(),
                next_status: Some(ItemStatus::Ready),
                force: false,
                actor: None,
                claim_session: None,
                stale_claim_session: None,
            })
            .await,
        Err(BridgeError::Forbidden)
    ));

    // Holder releases and transitions to InReview.
    let released = store
        .release_item(ReleaseItem {
            item_id: item.id.clone(),
            agent_id: "agent-a".to_string(),
            next_status: Some(ItemStatus::InReview),
            force: false,
            actor: None,
            claim_session: None,
            stale_claim_session: None,
        })
        .await
        .expect("release");
    assert_eq!(released.status, ItemStatus::InReview);
    assert!(released.assignee_id.is_none());
    assert!(released.lease_expires_at.is_none());
    assert!(released.lease_note.is_none());

    // Claiming an InReview item preserves InReview status, and force release clears it.
    let review_claim = store
        .claim_item(ClaimItem {
            item_id: item.id.clone(),
            agent_id: "reviewer-1".to_string(),
            lease_secs: Some(300),
            note: None,
            force: false,
            claim_scope: None,
            claim_session: None,
            actor: None,
            stale_claim_session: None,
        })
        .await
        .expect("claim in review");
    assert_eq!(review_claim.status, ItemStatus::InReview);

    let forced_release = store
        .release_item(ReleaseItem {
            item_id: item.id.clone(),
            agent_id: "admin-1".to_string(),
            next_status: None,
            force: true,
            actor: None,
            claim_session: None,
            stale_claim_session: None,
        })
        .await
        .expect("force release");
    assert!(forced_release.assignee_id.is_none());
    assert_eq!(forced_release.status, ItemStatus::InReview);
}

#[tokio::test]
async fn ten_way_concurrent_claim_race_allows_exactly_one_winner() {
    let store = Arc::new(SqliteStore::open_in_memory().expect("open store"));
    let item = store
        .create_item(task_input(
            "bridge",
            "Contested item",
            Some(ItemStatus::Ready),
        ))
        .await
        .expect("create item");

    let contenders = 10_usize;
    let barrier = Arc::new(Barrier::new(contenders));
    let mut handles = Vec::with_capacity(contenders);

    for idx in 0..contenders {
        let store = Arc::clone(&store);
        let barrier = Arc::clone(&barrier);
        let item_id = item.id.clone();
        handles.push(tokio::spawn(async move {
            let agent_id = format!("racer-{idx}");
            barrier.wait().await;
            let res = store
                .claim_item(ClaimItem {
                    item_id,
                    agent_id: agent_id.clone(),
                    lease_secs: Some(600),
                    note: Some("racing".to_string()),
                    force: false,
                    claim_scope: None,
                    claim_session: None,
                    actor: None,
                    stale_claim_session: None,
                })
                .await;
            (agent_id, res)
        }));
    }

    let mut winners: Vec<(String, WorkItem)> = Vec::new();
    let mut losers: Vec<String> = Vec::new();
    let mut unexpected: Vec<BridgeError> = Vec::new();
    for handle in handles {
        let (agent_id, outcome) = handle.await.expect("task joined");
        match outcome {
            Ok(claimed) => winners.push((agent_id, claimed)),
            Err(BridgeError::AlreadyClaimed { holder, .. }) => losers.push(holder),
            Err(other) => unexpected.push(other),
        }
    }

    assert_eq!(unexpected, Vec::<BridgeError>::new());
    assert_eq!(winners.len(), 1, "exactly one agent must win the race");
    assert_eq!(
        losers.len(),
        9,
        "exactly nine agents must get AlreadyClaimed"
    );
    let winner_id = &winners[0].0;
    assert_eq!(
        winners[0].1.assignee_id.as_deref(),
        Some(winner_id.as_str())
    );
    assert!(losers.iter().all(|holder| holder == winner_id));
}

#[tokio::test]
async fn file_backed_sqlite_persists_across_reopen() {
    let guard = TempDbGuard::new("persist");
    {
        let store = SqliteStore::open(&guard.0).expect("open file store");
        store
            .upsert_project(UpsertProject {
                slug: "bridge".to_string(),
                name: "Bridge".to_string(),
                repo: Some("org/bridge".to_string()),
                default_branch: Some("main".to_string()),
                goal: Some("Coordinate agents".to_string()),
                codepaths: Some(vec!["/path/to/bridge".to_string()]),
                conventions: Some("Rust 2024".to_string()),
                discord_channel_id: Some("999888777".to_string()),
                discord_webhook_url: None,
            })
            .await
            .expect("upsert project");
    }

    let reopened = SqliteStore::open(&guard.0).expect("reopen file store");
    let project = reopened
        .get_project("bridge")
        .await
        .expect("get project")
        .expect("persisted project exists");
    assert_eq!(project.goal, "Coordinate agents");
    assert_eq!(project.conventions, "Rust 2024");
    assert_eq!(project.discord_channel_id.as_deref(), Some("999888777"));
}

#[tokio::test]
async fn work_item_is_fork_persists_on_create_update_and_pr_change() {
    let store = SqliteStore::open_in_memory().expect("open store");
    let mut input = task_input("demo", "Fork PR", Some(ItemStatus::InReview));
    input.kind = ItemKind::Pr;
    input.pr_number = Some(42);
    input.is_fork = true;
    input.from_github_sync = true;

    let created = store.create_item(input).await.expect("create fork item");
    assert!(created.is_fork);

    let fetched = store
        .get_item(&created.id)
        .await
        .expect("get item")
        .expect("item exists");
    assert!(fetched.is_fork);

    let cleared = store
        .update_item(
            &created.id,
            UpdateItem {
                is_fork: Some(false),
                from_github_sync: true,
                ..Default::default()
            },
        )
        .await
        .expect("update is_fork false");
    assert!(!cleared.is_fork);

    let marked_fork = store
        .update_item(
            &created.id,
            UpdateItem {
                is_fork: Some(true),
                from_github_sync: true,
                ..Default::default()
            },
        )
        .await
        .expect("update is_fork true");
    assert!(marked_fork.is_fork);

    // Changing pr_number without supplying is_fork resets stale fork provenance.
    let reassigned = store
        .update_item(
            &created.id,
            UpdateItem {
                pr_number: Some(43),
                from_github_sync: true,
                ..Default::default()
            },
        )
        .await
        .expect("reassign pr_number");
    assert!(!reassigned.is_fork);
}

#[tokio::test]
async fn agent_local_avatar_store_roundtrip_preserves_across_reregister_and_clears() {
    let store = SqliteStore::open_in_memory().expect("open store");
    let png_bytes: Vec<u8> = vec![
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52,
    ];

    // Setting an avatar for an unknown agent fails with NotFound.
    assert!(matches!(
        store
            .set_agent_avatar("missing-agent", Some(png_bytes.clone()))
            .await,
        Err(BridgeError::NotFound(_))
    ));

    store
        .register_agent(RegisterAgent {
            agent_id: "gemini-dev".to_string(),
            display_name: "Gemini".to_string(),
            model: "gemini-3-pro".to_string(),
            environment: "antigravity".to_string(),
            capabilities: vec!["code".to_string()],
            avatar_url: Some("https://example.com/old.png".to_string()),
        })
        .await
        .expect("register agent");

    // Non-raster payloads (e.g. SVG) are rejected.
    assert!(matches!(
        store
            .set_agent_avatar("gemini-dev", Some(b"<svg></svg>".to_vec()))
            .await,
        Err(BridgeError::InvalidInput(_))
    ));

    let mut rx = store.subscribe();
    let updated = store
        .set_agent_avatar("GEMINI-DEV", Some(png_bytes.clone()))
        .await
        .expect("set local agent avatar");
    let local_url = updated.avatar_url.as_deref().expect("local avatar url set");
    assert!(
        local_url.starts_with("/api/agents/gemini-dev/avatar?v="),
        "unexpected avatar url: {local_url}"
    );
    assert!(matches!(rx.try_recv(), Ok(HubEvent::AgentUpdated(_))));

    let stored = store
        .get_agent_avatar("gemini-dev")
        .await
        .expect("get avatar")
        .expect("avatar stored");
    assert_eq!(stored.agent_id, "gemini-dev");
    assert_eq!(stored.content_type, "image/png");
    assert_eq!(stored.data, png_bytes);

    // Re-registering without an avatar preserves the hub-stored local avatar.
    let refreshed = store
        .register_agent(RegisterAgent {
            agent_id: "gemini-dev".to_string(),
            display_name: "Gemini".to_string(),
            model: "gemini-3-pro".to_string(),
            environment: "antigravity".to_string(),
            capabilities: vec!["code".to_string()],
            avatar_url: None,
        })
        .await
        .expect("re-register agent");
    assert_eq!(refreshed.avatar_url.as_deref(), Some(local_url));

    // Clearing removes both the blob and any external URL.
    let cleared = store
        .set_agent_avatar("gemini-dev", None)
        .await
        .expect("clear avatar");
    assert_eq!(cleared.avatar_url, None);
    assert!(
        store
            .get_agent_avatar("gemini-dev")
            .await
            .expect("get cleared avatar")
            .is_none()
    );
}
