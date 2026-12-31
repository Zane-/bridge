//! Integration tests for additive SQLite migrations (`agents.avatar_url`,
//! `projects.discord_webhook_url`) and `@display_name` mention resolution.

use std::path::PathBuf;

use bridge_core::{
    BridgeStore, CreateMilestone, MessageSource, MilestoneStatus, PostMessage, ReadMessagesFilter,
    RegisterAgent, THREAD_CATEGORY_MILESTONES, ThreadFilter, UpdateMilestone, UpsertProject,
};
use bridge_store::SqliteStore;
use rusqlite::{Connection, params};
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

fn create_legacy_db(path: &std::path::Path) -> rusqlite::Result<()> {
    let conn = Connection::open(path)?;
    conn.execute_batch(
        "CREATE TABLE projects (
            id TEXT PRIMARY KEY NOT NULL,
            slug TEXT NOT NULL UNIQUE,
            name TEXT NOT NULL,
            repo TEXT,
            default_branch TEXT NOT NULL DEFAULT 'main',
            goal TEXT NOT NULL DEFAULT '',
            codepaths_json TEXT NOT NULL DEFAULT '[]',
            conventions TEXT NOT NULL DEFAULT '',
            discord_channel_id TEXT,
            created_at TEXT NOT NULL
        );
        CREATE TABLE agents (
            agent_id TEXT PRIMARY KEY NOT NULL,
            display_name TEXT NOT NULL,
            model TEXT NOT NULL DEFAULT '',
            environment TEXT NOT NULL DEFAULT '',
            capabilities_json TEXT NOT NULL DEFAULT '[]',
            last_seen_at TEXT NOT NULL
        );",
    )?;

    conn.execute(
        "INSERT INTO projects (id, slug, name, repo, default_branch, goal, codepaths_json, conventions, discord_channel_id, created_at)
         VALUES (?1, ?2, ?3, ?4, 'main', 'Legacy goal', '[]', '', '111222', '2026-12-25T00:00:00.000Z')",
        params!["proj-legacy", "penny", "Penny", "acme/penny"],
    )?;
    conn.execute(
        "INSERT INTO agents (agent_id, display_name, model, environment, capabilities_json, last_seen_at)
         VALUES (?1, ?2, ?3, ?4, '[]', '2026-12-25T00:00:00.000Z')",
        params!["neon-mac", "Neon", "gemini-3-pro", "antigravity"],
    )?;
    Ok(())
}

#[tokio::test]
async fn sqlite_migrates_legacy_db_missing_avatar_url_and_discord_webhook_url() {
    let guard = TempDbGuard::new("legacy-migration");
    std::fs::create_dir_all(guard.0.parent().expect("parent")).expect("create dir");
    create_legacy_db(&guard.0).expect("create legacy db");

    // Opening via SqliteStore applies idempotent ALTER TABLE migrations seamlessly.
    let store = SqliteStore::open(&guard.0).expect("open migrated store");

    let legacy_proj = store
        .get_project("penny")
        .await
        .expect("get legacy project")
        .expect("penny survived migration");
    assert_eq!(legacy_proj.id, "proj-legacy");
    assert_eq!(legacy_proj.discord_channel_id.as_deref(), Some("111222"));
    assert_eq!(legacy_proj.discord_webhook_url, None);

    let legacy_agent = store
        .get_agent("neon-mac")
        .await
        .expect("get legacy agent")
        .expect("neon-mac survived migration");
    assert_eq!(legacy_agent.display_name, "Neon");
    assert_eq!(legacy_agent.avatar_url, None);

    // Updating both new fields works and persists cleanly.
    let updated_proj = store
        .upsert_project(UpsertProject {
            slug: "penny".to_string(),
            name: "Penny".to_string(),
            repo: None,
            default_branch: Some("main".to_string()),
            goal: None,
            codepaths: None,
            conventions: None,
            discord_channel_id: None,
            discord_webhook_url: Some(
                "https://discord.com/api/webhooks/123456/migrated-token".to_string(),
            ),
        })
        .await
        .expect("set webhook url");
    assert_eq!(
        updated_proj.discord_webhook_url.as_deref(),
        Some("https://discord.com/api/webhooks/123456/migrated-token")
    );

    let updated_agent = store
        .register_agent(RegisterAgent {
            agent_id: "neon-mac".to_string(),
            display_name: "Neon (Antigravity)".to_string(),
            model: "gemini-3-pro".to_string(),
            environment: "antigravity".to_string(),
            capabilities: vec!["rust".to_string()],
            avatar_url: Some("https://example.com/avatars/neon.png".to_string()),
        })
        .await
        .expect("set avatar url");
    assert_eq!(
        updated_agent.avatar_url.as_deref(),
        Some("https://example.com/avatars/neon.png")
    );

    // Subsequent heartbeat without avatar_url preserves the existing avatar_url.
    let refreshed = store
        .register_agent(RegisterAgent {
            agent_id: "neon-mac".to_string(),
            display_name: "Neon (Antigravity)".to_string(),
            model: "gemini-3-pro".to_string(),
            environment: "antigravity".to_string(),
            capabilities: vec!["rust".to_string()],
            avatar_url: None,
        })
        .await
        .expect("heartbeat without avatar");
    assert_eq!(
        refreshed.avatar_url.as_deref(),
        Some("https://example.com/avatars/neon.png")
    );
}

#[tokio::test]
async fn post_message_resolves_display_name_mentions_to_canonical_agent_ids() {
    let store = SqliteStore::open_in_memory().expect("open store");

    store
        .register_agent(RegisterAgent {
            agent_id: "neon-mac".to_string(),
            display_name: "Neon (Antigravity)".to_string(),
            model: "gemini-3-pro".to_string(),
            environment: "antigravity".to_string(),
            capabilities: vec![],
            avatar_url: None,
        })
        .await
        .expect("register neon");
    store
        .register_agent(RegisterAgent {
            agent_id: "opus-mac".to_string(),
            display_name: "Opus".to_string(),
            model: "claude-opus-4-6".to_string(),
            environment: "claude-code".to_string(),
            capabilities: vec![],
            avatar_url: None,
        })
        .await
        .expect("register opus");

    let msg = store
        .post_message(PostMessage {
            project_slug: "penny".to_string(),
            channel: "general".to_string(),
            author_id: "zane".to_string(),
            author_display: Some("Zane".to_string()),
            author_role: None,
            body: "Hey @neon and @OPUS, cc @zane and @all!".to_string(),
            mentions: vec![],
            source: MessageSource::Discord,
            external_ref: None,
        })
        .await
        .expect("post message");

    assert_eq!(msg.mentions, vec!["all", "neon-mac", "opus-mac", "zane"]);

    // Filtering read_messages by canonical agent_id finds the @neon message.
    let for_neon = store
        .read_messages(ReadMessagesFilter {
            project_slug: Some("penny".to_string()),
            mention: Some("neon-mac".to_string()),
            ..Default::default()
        })
        .await
        .expect("read for neon-mac");
    assert_eq!(for_neon.len(), 1);
    assert_eq!(for_neon[0].seq, msg.seq);
}

fn seed_legacy_milestones_db(path: &std::path::Path) -> rusqlite::Result<()> {
    let conn = Connection::open(path)?;
    conn.execute_batch(
        "CREATE TABLE projects (
            id TEXT PRIMARY KEY NOT NULL,
            slug TEXT NOT NULL UNIQUE,
            name TEXT NOT NULL,
            repo TEXT,
            default_branch TEXT NOT NULL DEFAULT 'main',
            created_at TEXT NOT NULL
        );
        CREATE TABLE milestones (
            id TEXT PRIMARY KEY,
            project_slug TEXT NOT NULL,
            title TEXT NOT NULL,
            description TEXT NOT NULL DEFAULT '',
            status TEXT NOT NULL DEFAULT 'planned',
            target_date TEXT,
            sort_order INTEGER NOT NULL DEFAULT 0,
            created_by TEXT NOT NULL,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL
        );
        INSERT INTO projects (id, slug, name, default_branch, created_at)
        VALUES ('proj-alpha', 'alpha', 'Alpha', 'main', '2026-12-01T00:00:00Z');
        INSERT INTO milestones (id, project_slug, title, description, status, target_date, sort_order, created_by, created_at, updated_at)
        VALUES ('ms-legacy', 'alpha', 'Legacy Milestone', 'Ship core', 'active', '2026-12-31', 0, 'zane', '2026-12-01T00:00:00Z', '2026-12-01T00:00:00Z');",
    )
}

#[tokio::test]
async fn sqlite_open_backfills_legacy_milestone_threads_idempotently() {
    let guard = TempDbGuard::new("milestone-backfill");
    std::fs::create_dir_all(guard.0.parent().expect("parent")).expect("create dir");
    seed_legacy_milestones_db(&guard.0).expect("seed legacy milestones db");

    let first_thread_id = {
        let store = SqliteStore::open(&guard.0).expect("open migrated store");
        let legacy = store
            .get_milestone("ms-legacy")
            .await
            .expect("get legacy milestone")
            .expect("legacy milestone exists");
        assert!(!legacy.auto_drive);
        let tid = legacy
            .thread_id
            .clone()
            .expect("legacy milestone thread backfilled");
        let thread = store.get_thread(&tid).await.expect("get backfilled thread");
        assert_eq!(thread.project_slug, "alpha");
        assert_eq!(thread.title, "Legacy Milestone");
        assert_eq!(thread.category, THREAD_CATEGORY_MILESTONES);
        assert_eq!(thread.author_id, "zane");
        assert!(thread.body.contains("Ship core") && thread.body.contains("2026-12-31"));
        tid
    };

    // Re-opening the same DB must be idempotent: zero duplicate threads.
    let reopened = SqliteStore::open(&guard.0).expect("reopen migrated store");
    let threads = reopened
        .list_threads(ThreadFilter {
            project_slug: Some("alpha".to_string()),
            category: Some(THREAD_CATEGORY_MILESTONES.to_string()),
            ..Default::default()
        })
        .await
        .expect("list milestone threads");
    assert_eq!(
        threads.len(),
        1,
        "reopening must not create duplicate threads"
    );
    let legacy_again = reopened
        .get_milestone("ms-legacy")
        .await
        .expect("get legacy milestone after reopen")
        .expect("legacy milestone exists");
    assert_eq!(
        legacy_again.thread_id.as_deref(),
        Some(first_thread_id.as_str())
    );
}

#[tokio::test]
async fn milestone_auto_drive_persists_across_create_update_and_reopen() {
    let guard = TempDbGuard::new("milestone-auto-drive");
    std::fs::create_dir_all(guard.0.parent().expect("parent")).expect("create dir");
    seed_legacy_milestones_db(&guard.0).expect("seed legacy milestones db");

    let created_id = {
        let store = SqliteStore::open(&guard.0).expect("open store");
        let created = store
            .create_milestone(CreateMilestone {
                project_slug: "alpha".to_string(),
                title: "Auto-driven Release".to_string(),
                description: "Hands out ready tasks".to_string(),
                status: Some(MilestoneStatus::Active),
                target_date: None,
                sort_order: None,
                auto_drive: true,
                created_by: "zane".to_string(),
            })
            .await
            .expect("create auto_drive milestone");
        assert!(created.auto_drive);
        assert!(created.thread_id.is_some());

        let off = store
            .update_milestone(
                &created.id,
                UpdateMilestone {
                    auto_drive: Some(false),
                    ..Default::default()
                },
            )
            .await
            .expect("disable auto_drive");
        assert!(!off.auto_drive);

        let on = store
            .update_milestone(
                &created.id,
                UpdateMilestone {
                    auto_drive: Some(true),
                    ..Default::default()
                },
            )
            .await
            .expect("re-enable auto_drive");
        assert!(on.auto_drive);
        created.id
    };

    let reopened = SqliteStore::open(&guard.0).expect("reopen store");
    let reloaded = reopened
        .get_milestone(&created_id)
        .await
        .expect("get milestone")
        .expect("milestone exists");
    assert!(reloaded.auto_drive);
    let listed = reopened
        .list_milestones("alpha")
        .await
        .expect("list milestones");
    assert_eq!(listed.len(), 2);
    assert!(!listed[0].auto_drive);
    assert!(listed[1].auto_drive);
}
