//! Integration & unit tests for scalable FTS5 + fuzzy search (`GET /api/search`).

#![allow(clippy::expect_used, clippy::unwrap_used)]

mod common;

use anyhow::Result;
use bridge_core::{
    AgentRole, BridgeStore, ChatSearchHit, ChatSearchQuery, CreateThread, MessageSource,
    PostMessage, RegisterAgent, SearchHitKind, SearchScope, UpsertProject, thread_channel,
};
use bridge_server::AuthConfig;
use bridge_store::SqliteStore;
use reqwest::StatusCode;
use serde_json::{Value, json};

use crate::common::TestServer;

#[allow(clippy::too_many_lines)]
async fn setup_store_with_sample_data() -> SqliteStore {
    let store = SqliteStore::open_in_memory().expect("open sqlite");
    for slug in ["bridge", "penny"] {
        store
            .upsert_project(UpsertProject {
                slug: slug.to_string(),
                name: slug.to_string(),
                repo: None,
                default_branch: Some("main".to_string()),
                goal: None,
                codepaths: None,
                conventions: None,
                discord_channel_id: None,
                discord_webhook_url: None,
            })
            .await
            .expect("upsert project");
    }
    store
        .register_agent(RegisterAgent {
            agent_id: "neon-mac".to_string(),
            display_name: "Neon".to_string(),
            model: "gemini-neon".to_string(),
            environment: "antigravity".to_string(),
            avatar_url: None,
            capabilities: vec![],
        })
        .await
        .expect("register agent");

    store
        .post_message(PostMessage {
            project_slug: "bridge".to_string(),
            channel: "general".to_string(),
            author_id: "neon-mac".to_string(),
            author_display: Some("Neon".to_string()),
            author_role: Some(AgentRole::Agent),
            body: "Added 120fps keyboard tracking with react-native-keyboard-controller"
                .to_string(),
            mentions: vec![],
            source: MessageSource::Web,
            external_ref: None,
        })
        .await
        .expect("post channel msg");

    // Work-item message that must NEVER leak into chat search.
    store
        .post_message(PostMessage {
            project_slug: "bridge".to_string(),
            channel: "item:work-123".to_string(),
            author_id: "neon-mac".to_string(),
            author_display: Some("Neon".to_string()),
            author_role: Some(AgentRole::Agent),
            body: "Secret work-item keyboard note".to_string(),
            mentions: vec![],
            source: MessageSource::Web,
            external_ref: None,
        })
        .await
        .expect("post item msg");

    // Separate project message for isolation testing.
    store
        .post_message(PostMessage {
            project_slug: "penny".to_string(),
            channel: "general".to_string(),
            author_id: "zane".to_string(),
            author_display: None,
            author_role: Some(AgentRole::Admin),
            body: "Penny keyboard shortcut audit".to_string(),
            mentions: vec![],
            source: MessageSource::Web,
            external_ref: None,
        })
        .await
        .expect("post penny msg");

    let thread = store
        .create_thread(CreateThread {
            project_slug: "bridge".to_string(),
            title: "Auto-Routing Session Dispatcher Architecture".to_string(),
            category: Some("architecture".to_string()),
            body: "Let's eliminate mega sessions using isolated bridge_worktree_edit sandboxes."
                .to_string(),
            author_id: "zane".to_string(),
            author_model: None,
            tags: vec!["dispatch".to_string(), "worktree".to_string()],
            pinned: true,
        })
        .await
        .expect("create thread");

    store
        .post_message(PostMessage {
            project_slug: "bridge".to_string(),
            channel: thread_channel(&thread.id),
            author_id: "neon-mac".to_string(),
            author_display: Some("Neon".to_string()),
            author_role: Some(AgentRole::Agent),
            body: "Shipped PR #8 with isolated worktrees and hardened sandbox rules!".to_string(),
            mentions: vec![],
            source: MessageSource::Web,
            external_ref: None,
        })
        .await
        .expect("post thread reply");

    store
}

#[tokio::test]
async fn fts5_and_fuzzy_search_cover_channels_threads_replies_seq_and_isolation() {
    let store = setup_store_with_sample_data().await;

    // 1. FTS5 prefix + multi-word search scoped to bridge excludes item:* and penny project.
    let kb_hits = store
        .search_chat(ChatSearchQuery {
            project_slug: Some("bridge".to_string()),
            query: "keyb track".to_string(),
            scope: SearchScope::All,
            limit: 25,
        })
        .await
        .expect("search keyb track");
    assert_eq!(kb_hits.len(), 1);
    assert_eq!(kb_hits[0].kind, SearchHitKind::ChannelMessage);
    assert_eq!(kb_hits[0].channel.as_deref(), Some("general"));
    assert_eq!(kb_hits[0].author_display.as_deref(), Some("Neon"));

    // 2. Scope=threads finds both thread OP and thread reply, excluding channel messages and thread_op dupes.
    let wt_hits = store
        .search_chat(ChatSearchQuery {
            project_slug: Some("bridge".to_string()),
            query: "worktree".to_string(),
            scope: SearchScope::Threads,
            limit: 25,
        })
        .await
        .expect("search worktree in threads");
    assert!(
        wt_hits.iter().any(|h| h.kind == SearchHitKind::Thread),
        "expected thread OP hit: {wt_hits:?}"
    );
    assert!(
        wt_hits
            .iter()
            .any(|h| h.kind == SearchHitKind::ThreadReply && h.thread_title.is_some()),
        "expected thread reply hit with resolved thread_title: {wt_hits:?}"
    );
    assert!(
        wt_hits
            .iter()
            .all(|h| h.kind != SearchHitKind::ChannelMessage)
    );

    // 3. Fuzzy typo fallback ("kbrd" -> "keyboard") still finds channel message.
    let fuzzy_hits = store
        .search_chat(ChatSearchQuery {
            project_slug: Some("bridge".to_string()),
            query: "kbrd".to_string(),
            scope: SearchScope::Channels,
            limit: 25,
        })
        .await
        .expect("fuzzy search kbrd");
    assert_eq!(fuzzy_hits.len(), 1);
    assert_eq!(fuzzy_hits[0].kind, SearchHitKind::ChannelMessage);

    // 4. Direct O(1) #seq lookup finds exact message.
    let first_seq = kb_hits[0].seq.expect("has seq");
    let seq_hits = store
        .search_chat(ChatSearchQuery {
            project_slug: Some("bridge".to_string()),
            query: format!("#{first_seq}"),
            scope: SearchScope::All,
            limit: 10,
        })
        .await
        .expect("seq search");
    assert_eq!(seq_hits.len(), 1);
    assert_eq!(seq_hits[0].seq, Some(first_seq));
}

#[tokio::test]
async fn api_search_endpoint_requires_auth_and_returns_ranked_json() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    let (_, admin_tok) = server.mint_token("zane", AgentRole::Admin).await?;

    let _ = server
        .post_expect_json(
            "/api/projects",
            Some(&admin_tok),
            json!({ "slug": "bridge", "name": "Bridge" }),
            StatusCode::OK,
        )
        .await?;

    let _ = server
        .post_expect_json(
            "/api/threads",
            Some(&admin_tok),
            json!({
                "project_slug": "bridge",
                "title": "Auto-Routing Session Dispatcher Architecture",
                "category": "architecture",
                "body": "Eliminate mega sessions cleanly."
            }),
            StatusCode::CREATED,
        )
        .await?;

    let _ = server
        .post_expect_json(
            "/api/messages",
            Some(&admin_tok),
            json!({
                "project_slug": "bridge",
                "channel": "general",
                "body": "Dispatcher smoke test looks green!"
            }),
            StatusCode::CREATED,
        )
        .await?;

    // Unauthenticated request rejected.
    let unauth = server
        .client
        .get(format!(
            "{}/api/search?project=bridge&q=dispatcher",
            server.base_url
        ))
        .send()
        .await?;
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    // Authenticated request scoped to threads finds the thread hit.
    let resp = server
        .client
        .get(format!(
            "{}/api/search?project=bridge&q=dispatcher&scope=threads",
            server.base_url
        ))
        .bearer_auth(&admin_tok)
        .send()
        .await?;
    assert_eq!(resp.status(), StatusCode::OK);
    let payload: Value = resp.json().await?;
    let hits: Vec<ChatSearchHit> = serde_json::from_value(payload["hits"].clone())?;
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].kind, SearchHitKind::Thread);
    assert_eq!(
        hits[0].thread_title.as_deref(),
        Some("Auto-Routing Session Dispatcher Architecture")
    );

    // Authenticated request with scope=all returns both thread and channel message.
    let all_resp: Value = server
        .client
        .get(format!(
            "{}/api/search?project=bridge&q=dispatcher&scope=all",
            server.base_url
        ))
        .bearer_auth(&admin_tok)
        .send()
        .await?
        .json()
        .await?;
    let all_hits: Vec<ChatSearchHit> = serde_json::from_value(all_resp["hits"].clone())?;
    assert_eq!(all_hits.len(), 2);
    assert!(all_hits.iter().any(|h| h.kind == SearchHitKind::Thread));
    assert!(
        all_hits
            .iter()
            .any(|h| h.kind == SearchHitKind::ChannelMessage)
    );
    Ok(())
}
