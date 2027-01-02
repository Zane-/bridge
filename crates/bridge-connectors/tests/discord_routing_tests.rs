//! Integration tests for per-project Discord channel routing and new forum thread mirroring.

mod common;

use bridge_connectors::{DiscordBridge, is_bridge_mirror_message};
use bridge_core::{
    BridgeResult, BridgeStore, CreateItem, CreateThread, HubEvent, ItemKind, Message,
    MessageSource, PostMessage, Priority, ReviewVerdict, SubmitReview, UpdateThread, UpsertProject,
};

use crate::common::InMemoryStore;
use crate::common::mock_discord::MockDiscordServer;

async fn seed_project(
    store: &InMemoryStore,
    slug: &str,
    channel: Option<&str>,
) -> BridgeResult<()> {
    let _ = store
        .upsert_project(UpsertProject {
            slug: slug.to_string(),
            name: slug.to_string(),
            repo: None,
            default_branch: Some("main".to_string()),
            goal: None,
            codepaths: None,
            conventions: None,
            discord_channel_id: channel.map(ToString::to_string),
            discord_webhook_url: None,
        })
        .await?;
    Ok(())
}

async fn post_project_msg(
    store: &InMemoryStore,
    project: &str,
    channel: &str,
    author: &str,
    body: &str,
) -> BridgeResult<Message> {
    store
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
        .await
}

async fn seed_beta_pr_item(
    store: &InMemoryStore,
) -> bridge_core::BridgeResult<bridge_core::WorkItem> {
    store
        .create_item(CreateItem {
            project_slug: "beta".to_string(),
            external_id: None,
            title: "Beta PR".to_string(),
            kind: ItemKind::Pr,
            status: None,
            priority: Priority::P1,
            description: String::new(),
            author_id: "opus".to_string(),
            author_model: None,
            pr_number: Some(7),
            pr_url: None,
            branch: None,
            head_sha: Some("abcdef1234567".to_string()),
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
        })
        .await
}

#[tokio::test]
async fn discord_per_project_channels_route_outbound_events() {
    let mock = MockDiscordServer::spawn().await.unwrap();
    let store = InMemoryStore::new();
    seed_project(&store, "alpha", Some("chan-alpha"))
        .await
        .unwrap();
    seed_project(&store, "beta", Some("chan-beta"))
        .await
        .unwrap();
    seed_project(&store, "gamma", None).await.unwrap();

    // Empty global fallback: alpha & beta route to their channels; gamma skips cleanly.
    let bridge = DiscordBridge::new(
        store.clone(),
        String::new(),
        "bot-tok".to_string(),
        Some(mock.base_url()),
        15,
    );

    let msg_alpha = post_project_msg(&store, "alpha", "general", "opus", "Alpha status")
        .await
        .unwrap();
    let msg_beta = post_project_msg(&store, "beta", "reviews", "neon", "Beta status")
        .await
        .unwrap();
    let msg_gamma = post_project_msg(&store, "gamma", "general", "opus", "No discord channel")
        .await
        .unwrap();

    // Review on beta item resolves beta's channel via store.get_item().
    let beta_item = seed_beta_pr_item(&store).await.unwrap();
    let beta_review = store
        .submit_review(SubmitReview {
            item_id: beta_item.id.clone(),
            reviewer_id: "neon".to_string(),
            reviewer_model: Some("gemini-3-pro".to_string()),
            head_sha: "abcdef1234567".to_string(),
            verdict: ReviewVerdict::Approved,
            summary: "Beta looks great".to_string(),
            findings: vec![],
            github_comment_url: None,
            from_github_sync: false,
        })
        .await
        .unwrap();

    assert!(
        bridge
            .handle_hub_event(&HubEvent::MessagePosted(msg_alpha))
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        bridge
            .handle_hub_event(&HubEvent::MessagePosted(msg_beta))
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        bridge
            .handle_hub_event(&HubEvent::MessagePosted(msg_gamma))
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        bridge
            .handle_hub_event(&HubEvent::ReviewSubmitted(beta_review))
            .await
            .unwrap()
            .is_some()
    );

    let posts = mock.recorded_posts();
    assert_eq!(posts.len(), 3);
    assert_eq!(posts[0].channel_id, "chan-alpha");
    assert_eq!(posts[1].channel_id, "chan-beta");
    assert_eq!(posts[2].channel_id, "chan-beta");
    assert!(posts[2].content.contains("CROSS-REVIEW: APPROVED"));
}

#[tokio::test]
async fn discord_per_project_channels_poll_inbound_independently() {
    let mock = MockDiscordServer::spawn().await.unwrap();
    let store = InMemoryStore::new();
    seed_project(&store, "alpha", Some("chan-alpha"))
        .await
        .unwrap();
    seed_project(&store, "beta", Some("chan-beta"))
        .await
        .unwrap();

    let bridge = DiscordBridge::new(
        store.clone(),
        String::new(),
        "bot-tok".to_string(),
        Some(mock.base_url()),
        15,
    );

    mock.push_message_in_channel("chan-alpha", "10", "u1", "zane", None, "Old alpha");
    mock.push_message_in_channel("chan-beta", "20", "u1", "zane", None, "Old beta");
    let seeded = bridge.poll_once().await.unwrap();
    assert!(seeded.seeded);
    assert_eq!(seeded.ingested, 0);

    mock.push_message_in_channel("chan-alpha", "11", "u1", "zane", None, "Hello @opus alpha");
    mock.push_message_in_channel("chan-beta", "21", "u1", "zane", None, "Hello @neon beta");
    let polled = bridge.poll_once().await.unwrap();
    assert!(!polled.seeded);
    assert_eq!(polled.ingested, 2);

    let msgs = store.all_messages();
    assert_eq!(msgs.len(), 2);
    assert_eq!(msgs[0].project_slug, "alpha");
    assert_eq!(msgs[0].channel, "general");
    assert_eq!(msgs[0].body, "Hello @opus alpha");
    assert_eq!(msgs[1].project_slug, "beta");
    assert_eq!(msgs[1].channel, "general");
    assert_eq!(msgs[1].body, "Hello @neon beta");
}

#[tokio::test]
async fn discord_new_thread_mirrors_once_and_ignores_pin_lock_updates() {
    let mock = MockDiscordServer::spawn().await.unwrap();
    let store = InMemoryStore::new();
    seed_project(&store, "penny", Some("chan-penny"))
        .await
        .unwrap();

    let bridge = DiscordBridge::new(
        store.clone(),
        "chan-fallback".to_string(),
        "bot-tok".to_string(),
        Some(mock.base_url()),
        15,
    );

    let created = store
        .create_thread(CreateThread {
            project_slug: "penny".to_string(),
            title: "RFC: Per-project Discord channels".to_string(),
            body: "Hey @opus please check this proposal".to_string(),
            category: Some("rfcs".to_string()),
            author_id: "zane".to_string(),
            author_model: None,
            tags: vec!["discord".to_string()],
            pinned: false,
        })
        .await
        .unwrap();

    assert!(
        bridge
            .handle_hub_event(&HubEvent::ThreadUpdated(created.clone()))
            .await
            .unwrap()
            .is_some()
    );

    // Pin/lock edit produces another ThreadUpdated (still reply_count == 0) -> must NOT re-mirror.
    let updated = store
        .update_thread(
            &created.id,
            UpdateThread {
                pinned: Some(true),
                locked: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(
        bridge
            .handle_hub_event(&HubEvent::ThreadUpdated(updated))
            .await
            .unwrap()
            .is_none()
    );

    // ThreadUpdated with reply_count > 0 also must NOT mirror as a new thread.
    let mut with_reply = created;
    with_reply.id = "fresh-thread-with-replies".to_string();
    with_reply.reply_count = 1;
    assert!(
        bridge
            .handle_hub_event(&HubEvent::ThreadUpdated(with_reply))
            .await
            .unwrap()
            .is_none()
    );

    let posts = mock.recorded_posts();
    assert_eq!(posts.len(), 1);
    assert_eq!(posts[0].channel_id, "chan-penny");
    assert_eq!(
        posts[0].content,
        "**[Forum · #rfcs] New thread by zane:** RFC: Per-project Discord channels\nHey @opus please check this proposal"
    );
    assert!(is_bridge_mirror_message(&posts[0].content));
}

#[tokio::test]
async fn discord_skips_internal_subagent_channel_messages() {
    let mock = MockDiscordServer::spawn().await.unwrap();
    let store = InMemoryStore::new();
    seed_project(&store, "alpha", Some("chan-alpha"))
        .await
        .unwrap();

    let bridge = DiscordBridge::new(
        store.clone(),
        "chan-global".to_string(),
        "bot-secret".to_string(),
        Some(mock.base_url()),
        15,
    );

    let internal = post_project_msg(
        &store,
        "alpha",
        "subagent:sub-1234abcd",
        "worker-1",
        "Internal delegated subagent output",
    )
    .await
    .unwrap();
    assert!(
        bridge
            .handle_hub_event(&HubEvent::MessagePosted(internal))
            .await
            .unwrap()
            .is_none()
    );
    assert!(mock.recorded_posts().is_empty());
}
