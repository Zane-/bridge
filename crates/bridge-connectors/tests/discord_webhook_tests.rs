//! Hermetic integration tests for Discord webhook personas, auto-provisioning, 403 fallback,
//! and inbound webhook/bot echo guards.

mod common;

use axum::http::StatusCode;
use bridge_connectors::{
    DEFAULT_BRIDGE_AVATAR_URL, DISCORD_MAX_USERNAME_LEN, DiscordBridge, format_webhook_username,
};
use bridge_core::{
    BridgeResult, BridgeStore, CreateThread, HubEvent, MessageSource, PostMessage, RegisterAgent,
    UpsertProject,
};

use crate::common::InMemoryStore;
use crate::common::mock_discord::MockDiscordServer;

async fn seed_project(
    store: &InMemoryStore,
    slug: &str,
    channel: Option<&str>,
    webhook_url: Option<&str>,
) -> BridgeResult<()> {
    store
        .upsert_project(UpsertProject {
            slug: slug.to_string(),
            name: slug.to_string(),
            repo: None,
            default_branch: Some("main".to_string()),
            goal: None,
            codepaths: None,
            conventions: None,
            discord_channel_id: channel.map(ToString::to_string),
            discord_webhook_url: webhook_url.map(ToString::to_string),
        })
        .await?;
    Ok(())
}

async fn register_agent(
    store: &InMemoryStore,
    agent_id: &str,
    display_name: &str,
    avatar_url: Option<&str>,
) -> BridgeResult<()> {
    store
        .register_agent(RegisterAgent {
            agent_id: agent_id.to_string(),
            display_name: display_name.to_string(),
            model: "gemini-3-pro".to_string(),
            environment: "antigravity".to_string(),
            capabilities: vec!["rust".to_string()],
            avatar_url: avatar_url.map(ToString::to_string),
        })
        .await?;
    Ok(())
}

#[test]
fn webhook_username_formatting_sanitizes_forbidden_names_and_clamps_to_80_chars() {
    assert_eq!(format_webhook_username("Neon", Some("general")), "Neon");
    assert_eq!(
        format_webhook_username("Neon", Some("reviews")),
        "Neon · #reviews"
    );
    assert_eq!(
        format_webhook_username("Neon", Some("thread:550e8400-e29b-41d4-a716-446655440000")),
        "Neon · Forum"
    );
    assert_eq!(
        format_webhook_username("Opus", Some("item:12345-uuid")),
        "Opus · Review"
    );

    // Forbidden Discord substrings/names, control chars, triple backticks, and <2-char fallback.
    assert_eq!(format_webhook_username("Clyde", None), "Bridge");
    assert_eq!(format_webhook_username("Discord Bot", None), "Bot");
    assert_eq!(format_webhook_username("Neon", Some("discord")), "Neon");
    assert_eq!(format_webhook_username("Neon · #discord", None), "Neon");
    assert_eq!(format_webhook_username("everyone", None), "Bridge");
    assert_eq!(format_webhook_username("HERE", None), "Bridge");
    assert_eq!(format_webhook_username("Neon\n\x07Bot", None), "Neon Bot");
    assert_eq!(
        format_webhook_username("Neon ```code```", None),
        "Neon code"
    );
    assert_eq!(format_webhook_username("disdiscordcord", None), "Bridge");
    assert_eq!(format_webhook_username("A", None), "Bridge");

    let long = format_webhook_username(&"A".repeat(100), Some("reviews"));
    assert_eq!(long.chars().count(), DISCORD_MAX_USERNAME_LEN);
    assert!(long.ends_with("..."));
}

async fn send_msg(
    store: &InMemoryStore,
    bridge: &DiscordBridge,
    project: &str,
    channel: &str,
    author: &str,
    body: &str,
) -> BridgeResult<()> {
    let msg = store
        .post_message(PostMessage {
            project_slug: project.to_string(),
            channel: channel.to_string(),
            author_id: author.to_string(),
            author_display: None,
            author_role: None,
            body: body.to_string(),
            mentions: vec![],
            source: MessageSource::Mcp,
            external_ref: None,
        })
        .await?;
    bridge
        .handle_hub_event(&HubEvent::MessagePosted(msg))
        .await?;
    Ok(())
}

#[tokio::test]
async fn discord_webhook_auto_provisions_and_uses_agent_persona_and_fallback_avatar() {
    let mock = MockDiscordServer::spawn().await.unwrap();
    mock.enable_webhooks();
    let store = InMemoryStore::new();
    seed_project(&store, "penny", Some("chan-auto"), None)
        .await
        .unwrap();
    let agent_avatar = "https://example.com/avatars/agent.png";
    register_agent(&store, "neon-mac", "Neon", Some(agent_avatar))
        .await
        .unwrap();
    register_agent(&store, "opus-mac", "Opus", None)
        .await
        .unwrap();

    let bridge = DiscordBridge::new(
        store.clone(),
        String::new(),
        "bot-tok".to_string(),
        Some(mock.base_url()),
        15,
    );

    // 1. First message triggers GET (empty) -> POST create ("Bridge") -> webhook POST with Neon persona.
    send_msg(
        &store,
        &bridge,
        "penny",
        "general",
        "neon-mac",
        "Shipped draft PR fix!",
    )
    .await
    .unwrap();

    // 2. Second message on #reviews reuses cached webhook without another GET/POST create.
    send_msg(
        &store,
        &bridge,
        "penny",
        "reviews",
        "opus-mac",
        "LGTM on head sha",
    )
    .await
    .unwrap();

    // 3. Forum thread & reply use clean "<name> · Forum" without raw thread UUID.
    let thread = store
        .create_thread(CreateThread {
            project_slug: "penny".to_string(),
            title: "Webhook personas RFC".to_string(),
            body: "Discuss avatar routing".to_string(),
            category: Some("rfcs".to_string()),
            author_id: "neon-mac".to_string(),
            author_model: None,
            tags: vec![],
            pinned: false,
        })
        .await
        .unwrap();
    bridge
        .handle_hub_event(&HubEvent::ThreadUpdated(thread.clone()))
        .await
        .unwrap();
    send_msg(
        &store,
        &bridge,
        "penny",
        &format!("thread:{}", thread.id),
        "opus-mac",
        "Looks clean",
    )
    .await
    .unwrap();

    assert_eq!(mock.webhook_call_counts(), (1, 1));
    assert_eq!(mock.recorded_posts().len(), 0);

    let wh_posts = mock.recorded_webhook_posts();
    assert_eq!(wh_posts.len(), 4);
    assert_eq!(wh_posts[0].username.as_deref(), Some("Neon"));
    assert_eq!(wh_posts[0].avatar_url.as_deref(), Some(agent_avatar));
    assert_eq!(wh_posts[0].content, "Shipped draft PR fix!");

    assert_eq!(wh_posts[1].username.as_deref(), Some("Opus · #reviews"));
    assert_eq!(
        wh_posts[1].avatar_url.as_deref(),
        Some(DEFAULT_BRIDGE_AVATAR_URL)
    );
    assert_eq!(wh_posts[1].content, "LGTM on head sha");

    assert_eq!(wh_posts[2].username.as_deref(), Some("Neon · Forum"));
    assert_eq!(
        wh_posts[2].content,
        "**[Forum · #rfcs]** Webhook personas RFC\nDiscuss avatar routing"
    );

    assert_eq!(wh_posts[3].username.as_deref(), Some("Opus · Forum"));
    assert_eq!(wh_posts[3].content, "Looks clean");
}

#[tokio::test]
async fn discord_webhook_reuses_existing_bridge_webhook_and_supports_explicit_url() {
    let mock = MockDiscordServer::spawn().await.unwrap();
    mock.seed_channel_webhook("chan-reuse", "777", "OtherBot", Some("other_tok"));
    mock.seed_channel_webhook("chan-reuse", "778", "Bridge", None); // no token -> skip
    mock.seed_channel_webhook("chan-reuse", "779", "Bridge", Some("reuse_tok"));

    let store = InMemoryStore::new();
    seed_project(&store, "alpha", Some("chan-reuse"), None)
        .await
        .unwrap();
    let explicit_url = format!("{}/webhooks/888/explicit_tok", mock.base_url());
    seed_project(&store, "beta", None, Some(&explicit_url))
        .await
        .unwrap();
    register_agent(&store, "neon-mac", "Neon", None)
        .await
        .unwrap();

    let bridge = DiscordBridge::new(
        store.clone(),
        String::new(),
        "bot-tok".to_string(),
        Some(mock.base_url()),
        15,
    )
    .with_allow_loopback_webhooks(true);

    send_msg(
        &store,
        &bridge,
        "alpha",
        "general",
        "neon-mac",
        "Reused webhook!",
    )
    .await
    .unwrap();
    send_msg(
        &store,
        &bridge,
        "beta",
        "general",
        "neon-mac",
        "Explicit webhook!",
    )
    .await
    .unwrap();

    // GET called once for alpha, POST create never called (0).
    assert_eq!(mock.webhook_call_counts(), (1, 0));
    let posts = mock.recorded_webhook_posts();
    assert_eq!(posts.len(), 2);
    assert_eq!(posts[0].webhook_id, "779");
    assert_eq!(posts[0].token, "reuse_tok");
    assert_eq!(posts[1].webhook_id, "888");
    assert_eq!(posts[1].token, "explicit_tok");
}

#[tokio::test]
async fn discord_webhook_403_caches_fallback_to_bot_channel_post() {
    let mock = MockDiscordServer::spawn().await.unwrap();
    mock.set_webhook_list_status(StatusCode::FORBIDDEN);
    let store = InMemoryStore::new();
    seed_project(&store, "penny", Some("chan-403"), None)
        .await
        .unwrap();

    let bridge = DiscordBridge::new(
        store.clone(),
        String::new(),
        "bot-tok".to_string(),
        Some(mock.base_url()),
        15,
    );

    for body in ["First fallback", "Second fallback"] {
        let msg = store
            .post_message(PostMessage {
                project_slug: "penny".to_string(),
                channel: "general".to_string(),
                author_id: "opus".to_string(),
                author_display: None,
                author_role: None,
                body: body.to_string(),
                mentions: vec![],
                source: MessageSource::Mcp,
                external_ref: None,
            })
            .await
            .unwrap();
        bridge
            .handle_hub_event(&HubEvent::MessagePosted(msg))
            .await
            .unwrap();
    }

    // 403 cached after the first attempt so GET webhooks is only called once.
    assert_eq!(mock.webhook_call_counts(), (1, 0));
    assert!(mock.recorded_webhook_posts().is_empty());
    let bot_posts = mock.recorded_posts();
    assert_eq!(bot_posts.len(), 2);
    assert_eq!(bot_posts[0].content, "**[opus · #general]** First fallback");
    assert_eq!(
        bot_posts[1].content,
        "**[opus · #general]** Second fallback"
    );
}

#[tokio::test]
async fn discord_inbound_echo_guard_skips_webhook_and_bot_messages() {
    let mock = MockDiscordServer::spawn().await.unwrap();
    let store = InMemoryStore::new();
    seed_project(&store, "penny", Some("chan-guard"), None)
        .await
        .unwrap();
    register_agent(&store, "neon-mac", "Neon (Antigravity)", None)
        .await
        .unwrap();

    let bridge = DiscordBridge::new(
        store.clone(),
        String::new(),
        "bot-tok".to_string(),
        Some(mock.base_url()),
        15,
    );

    // Seed empty cursor.
    let seeded = bridge.poll_once().await.unwrap();
    assert!(seeded.seeded);

    // Webhook echo (clean content without **[author]** prefix!), bot message, and real human message.
    mock.push_webhook_message(
        "chan-guard",
        "3001",
        "779",
        "Neon",
        "Clean webhook message without prefix",
    );
    mock.push_bot_message("chan-guard", "3002", "bot-99", "OtherBot", "Bot message");
    mock.push_message_in_channel(
        "chan-guard",
        "3003",
        "human-1",
        "zane",
        Some("Zane"),
        "@neon please check PR #42",
    );

    let report = bridge.poll_once().await.unwrap();
    assert_eq!((report.fetched, report.ingested, report.skipped), (3, 1, 2));

    let stored = store.all_messages();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].external_ref.as_deref(), Some("discord:3003"));
    assert_eq!(stored[0].mentions, vec!["neon-mac"]);
}

#[tokio::test]
async fn discord_webhook_transport_error_never_leaks_secret_token() {
    // Bind and immediately drop a loopback TCP listener to guarantee connection refused.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_addr = listener.local_addr().unwrap();
    drop(listener);

    let secret = "super-secret-webhook-tok-999";
    let dead_url = format!("http://{dead_addr}/webhooks/999/{secret}");
    let store = InMemoryStore::new();
    seed_project(&store, "penny", None, Some(&dead_url))
        .await
        .unwrap();
    register_agent(&store, "neon-mac", "Neon", None)
        .await
        .unwrap();

    let bridge = DiscordBridge::new(
        store.clone(),
        String::new(),
        "bot-tok".to_string(),
        None,
        15,
    )
    .with_allow_loopback_webhooks(true);

    let err = send_msg(&store, &bridge, "penny", "general", "neon-mac", "ping")
        .await
        .unwrap_err();
    let err_str = err.to_string();
    assert!(
        err_str.contains("[REDACTED]"),
        "expected redacted webhook in error: {err_str}"
    );
    assert!(
        !err_str.contains(secret),
        "webhook secret token leaked in error string: {err_str}"
    );
}

#[tokio::test]
async fn discord_bridge_refuses_non_discord_explicit_webhook_url_without_test_opt_in() {
    let mock = MockDiscordServer::spawn().await.unwrap();
    let loopback_url = format!("{}/webhooks/888/ssrf_tok", mock.base_url());
    let store = InMemoryStore::new();
    seed_project(&store, "penny", None, Some(&loopback_url))
        .await
        .unwrap();

    // Production default (allow_loopback_webhooks = false) refuses non-Discord webhook URLs.
    let bridge = DiscordBridge::new(
        store.clone(),
        String::new(),
        "bot-tok".to_string(),
        Some(mock.base_url()),
        15,
    );

    let err = send_msg(&store, &bridge, "penny", "general", "neon", "ssrf probe")
        .await
        .unwrap_err();
    assert!(!err.to_string().contains("ssrf_tok"));
    assert!(mock.recorded_webhook_posts().is_empty());
}

#[tokio::test]
async fn discord_webhook_falls_back_to_default_avatar_for_hub_relative_agent_avatar() {
    let mock = MockDiscordServer::spawn().await.unwrap();
    let explicit_url = format!("{}/webhooks/889/local_avatar_tok", mock.base_url());
    let store = InMemoryStore::new();
    seed_project(&store, "alpha", None, Some(&explicit_url))
        .await
        .unwrap();
    register_agent(
        &store,
        "gemini-dev",
        "Gemini",
        Some("/api/agents/gemini-dev/avatar?v=local-v1"),
    )
    .await
    .unwrap();

    let bridge = DiscordBridge::new(
        store.clone(),
        String::new(),
        "bot-tok".to_string(),
        Some(mock.base_url()),
        15,
    )
    .with_allow_loopback_webhooks(true);

    send_msg(
        &store,
        &bridge,
        "alpha",
        "general",
        "gemini-dev",
        "Hello with local avatar",
    )
    .await
    .unwrap();

    let wh_posts = mock.recorded_webhook_posts();
    assert_eq!(wh_posts.len(), 1);
    assert_eq!(
        wh_posts[0].avatar_url.as_deref(),
        Some(DEFAULT_BRIDGE_AVATAR_URL)
    );
}
