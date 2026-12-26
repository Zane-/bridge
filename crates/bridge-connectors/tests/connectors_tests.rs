//! Hermetic integration tests for `bridge-connectors` (GitHub CLI mock + loopback Axum Discord mock).

mod common;

use std::sync::Arc;
use std::time::Duration;

use bridge_connectors::github::GhStatusCheck;
use bridge_connectors::{
    CommandOutput, DiscordBridge, GitHubBridge, detect_author_model, format_cross_review_comment,
    is_bridge_mirror_message, parse_cross_review_comment, summarize_checks_status,
    truncate_discord_content,
};
use bridge_core::{BridgeStore, HubEvent, ItemStatus, MessageSource, ReviewVerdict};
use common::InMemoryStore;
use common::fake_runner::FakeCommandRunner;
use common::fixtures::{
    changes_requested_submit, initial_open_prs_json, penny_project, post_msg,
    pr_view_with_comments_json, sample_findings, sample_review, sample_thread,
    updated_open_prs_json,
};
use common::mock_discord::MockDiscordServer;
use tokio::sync::watch;

fn ok_out(stdout: String) -> CommandOutput {
    CommandOutput {
        status_code: 0,
        stdout,
        stderr: String::new(),
    }
}

#[test]
fn github_detect_author_model_heuristics() {
    assert_eq!(
        detect_author_model("Author: Claude Opus 4.6\n\nFixes race.", "task/P1.2-fix"),
        "Claude"
    );
    assert_eq!(
        detect_author_model("**Author:** Antigravity (Neon)\nDetails", "claude/misc"),
        "Antigravity"
    );
    assert_eq!(
        detect_author_model("<!-- claude-projects-attribution -->", "feat/other"),
        "Claude"
    );
    assert_eq!(detect_author_model("Body", "claude/refactor-oms"), "Claude");
    assert_eq!(detect_author_model("Body", "task/P6.198"), "Antigravity");
    assert_eq!(detect_author_model("Body", "chore/deps"), "Antigravity");
    assert_eq!(detect_author_model("Body", "feature/human"), "Unknown");
}

#[test]
fn github_summarize_checks_status_variants() {
    assert_eq!(summarize_checks_status(&[]), None);

    let green = GhStatusCheck {
        typename: Some("StatusContext".to_string()),
        context: Some("presubmit/local".to_string()),
        state: Some("SUCCESS".to_string()),
        ..GhStatusCheck::default()
    };
    assert_eq!(
        summarize_checks_status(std::slice::from_ref(&green)).as_deref(),
        Some("green")
    );

    let pending = GhStatusCheck {
        typename: Some("CheckRun".to_string()),
        name: Some("clippy".to_string()),
        status: Some("IN_PROGRESS".to_string()),
        ..GhStatusCheck::default()
    };
    assert_eq!(
        summarize_checks_status(&[green.clone(), pending]).as_deref(),
        Some("pending")
    );

    let failed = GhStatusCheck {
        typename: Some("StatusContext".to_string()),
        context: Some("presubmit/local".to_string()),
        state: Some("FAILURE".to_string()),
        ..GhStatusCheck::default()
    };
    assert_eq!(
        summarize_checks_status(&[green, failed]).as_deref(),
        Some("failed")
    );
}

#[tokio::test]
async fn github_sync_open_prs_upserts_and_reopens_on_sha_advance() {
    let store = InMemoryStore::new();
    let initial = initial_open_prs_json();
    let runner = FakeCommandRunner::new(vec![
        Ok(ok_out(initial.clone())),
        Ok(ok_out(initial)),
        Ok(ok_out(updated_open_prs_json())),
    ]);
    let bridge = GitHubBridge::new(store.clone(), runner.clone());

    let r1 = bridge
        .sync_open_prs("penny", "org/penny", None)
        .await
        .unwrap();
    assert_eq!((r1.fetched, r1.created, r1.updated), (2, 2, 0));

    let pr101 = store.find_item_by_pr("penny", 101).await.unwrap().unwrap();
    assert_eq!(pr101.author_model.as_deref(), Some("Claude"));
    assert_eq!(pr101.checks_status.as_deref(), Some("green"));
    assert_eq!(pr101.status, ItemStatus::InReview);
    assert_eq!(pr101.external_id.as_deref(), Some("GH-101"));

    let pr102 = store.find_item_by_pr("penny", 102).await.unwrap().unwrap();
    assert_eq!(pr102.author_model.as_deref(), Some("Antigravity"));
    assert_eq!(pr102.checks_status, None);
    assert_eq!(pr102.status, ItemStatus::InProgress);

    let expected_args = [
        "pr",
        "list",
        "--repo",
        "org/penny",
        "--state",
        "open",
        "--limit",
        "50",
        "--json",
        "number,title,url,headRefName,headRefOid,isDraft,body,statusCheckRollup",
    ];
    assert_eq!(runner.calls()[0].program, "gh");
    assert_eq!(runner.calls()[0].args, expected_args);

    let r2 = bridge
        .sync_open_prs("penny", "org/penny", None)
        .await
        .unwrap();
    assert_eq!((r2.unchanged, r2.updated), (2, 0));

    store
        .submit_review(changes_requested_submit(&pr101.id, "aaaa1111bbbb2222"))
        .await
        .unwrap();

    let r3 = bridge
        .sync_open_prs("penny", "org/penny", None)
        .await
        .unwrap();
    assert_eq!(
        (r3.updated, r3.unchanged, r3.reopened_for_review),
        (1, 1, 1)
    );

    let refreshed = store.get_item(&pr101.id).await.unwrap().unwrap();
    assert_eq!(refreshed.status, ItemStatus::InReview);
    assert_eq!(refreshed.head_sha.as_deref(), Some("eeee5555ffff6666"));
    assert_eq!(refreshed.checks_status.as_deref(), Some("pending"));
    assert!(refreshed.title.contains("addressed review"));
}

#[tokio::test]
async fn github_sync_specific_pr_imports_current_head_cross_review_without_duplicating() {
    let store = InMemoryStore::new();
    let pr_json = pr_view_with_comments_json();
    let runner = FakeCommandRunner::new(vec![Ok(ok_out(pr_json.clone())), Ok(ok_out(pr_json))]);
    let bridge = GitHubBridge::new(store.clone(), runner);

    let r1 = bridge
        .sync_open_prs("penny", "org/penny", Some(&[42]))
        .await
        .unwrap();
    assert_eq!((r1.created, r1.reviews_imported), (1, 1));

    let item = store.find_item_by_pr("penny", 42).await.unwrap().unwrap();
    assert_eq!(item.status, ItemStatus::Approved);
    let reviews = store.list_reviews(&item.id).await.unwrap();
    assert_eq!(reviews.len(), 1);
    assert_eq!(reviews[0].reviewer_id, "opus");
    assert_eq!(reviews[0].verdict, ReviewVerdict::Approved);

    let r2 = bridge
        .sync_open_prs("penny", "org/penny", Some(&[42]))
        .await
        .unwrap();
    assert_eq!(r2.reviews_imported, 0);
    assert_eq!(store.list_reviews(&item.id).await.unwrap().len(), 1);
}

#[tokio::test]
async fn github_format_parse_and_post_cross_review_via_stdin() {
    let review = sample_review(ReviewVerdict::ChangesRequested, sample_findings());

    let formatted = format_cross_review_comment(&review);
    assert!(
        formatted.starts_with("CROSS-REVIEW: CHANGES REQUESTED (reviewer: neon, head: 1a2b3c4)")
    );
    assert!(
        formatted.contains("1. **[CRITICAL]** `src/auth.rs:42` — Non-constant-time token check")
    );
    assert!(formatted.contains("   - **Trace:** verify() compares byte slices with =="));
    assert!(formatted.contains("   - **Fix:** Use subtle::ConstantTimeEq"));
    assert!(formatted.contains("2. **[LOW]** `src/lib.rs:9` — Clarify doc comment"));

    let parsed = parse_cross_review_comment(&formatted).unwrap();
    assert_eq!(parsed.verdict, ReviewVerdict::ChangesRequested);
    assert_eq!(parsed.reviewer_id.as_deref(), Some("neon"));
    assert_eq!(parsed.head_sha.as_deref(), Some("1a2b3c4"));
    assert_eq!(parsed.summary, review.summary);

    let runner = FakeCommandRunner::new(vec![
        Ok(ok_out(
            "https://github.com/org/penny/pull/1518#issuecomment-777\n".to_string(),
        )),
        Ok(CommandOutput {
            status_code: 1,
            stdout: String::new(),
            stderr: "HTTP 403 forbidden".to_string(),
        }),
    ]);

    let bridge = GitHubBridge::new(InMemoryStore::new(), runner.clone());
    let url = bridge
        .post_cross_review("org/penny", 1518, &review)
        .await
        .unwrap();
    assert_eq!(
        url,
        "https://github.com/org/penny/pull/1518#issuecomment-777"
    );

    let calls = runner.calls();
    assert_eq!(calls[0].program, "gh");
    assert_eq!(
        calls[0].args,
        [
            "pr",
            "comment",
            "1518",
            "--repo",
            "org/penny",
            "--body-file",
            "-"
        ]
    );
    assert_eq!(calls[0].stdin.as_deref(), Some(formatted.as_str()));

    let err = bridge
        .post_cross_review("org/penny", 1518, &review)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("HTTP 403 forbidden"));
}

#[test]
fn discord_debug_redacts_secret_and_truncates_utf8_cleanly() {
    let bridge = DiscordBridge::new(
        InMemoryStore::new(),
        "chan-99".to_string(),
        "super-secret-discord-token-xyz".to_string(),
        None,
        15,
    );

    let debug_str = format!("{bridge:?}");
    assert!(debug_str.contains("[REDACTED]"));
    assert!(!debug_str.contains("super-secret-discord-token-xyz"));
    assert_eq!(bridge.api_base(), "https://discord.com/api/v10");

    let truncated = truncate_discord_content(&"🚀".repeat(2_050), 2_000);
    assert_eq!(truncated.chars().count(), 2_000);
    assert!(truncated.ends_with("..."));

    assert!(is_bridge_mirror_message("**[opus · #general]** Hello"));
    assert!(is_bridge_mirror_message(
        "**[CROSS-REVIEW: APPROVED]** item-1 @ abc1234 by neon"
    ));
    assert!(!is_bridge_mirror_message("@neon please review PR #42"));
}

#[tokio::test]
async fn discord_outbound_mirrors_events_honors_429_and_avoids_echo_loop() {
    let mock = MockDiscordServer::spawn().await.unwrap();
    let store = InMemoryStore::new();
    mock.queue_post_429_json(0.02);
    mock.queue_post_429_header(0.02);

    let bridge = Arc::new(DiscordBridge::new(
        store.clone(),
        "chan-42".to_string(),
        "secret-bot-token".to_string(),
        Some(mock.base_url()),
        15,
    ));

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let task_bridge = Arc::clone(&bridge);
    let outbound = tokio::spawn(async move { task_bridge.run_outbound_until(shutdown_rx).await });
    tokio::time::sleep(Duration::from_millis(20)).await;

    store
        .post_message(post_msg(
            "opus",
            "Shipped PR #101 @neon",
            MessageSource::Mcp,
            None,
        ))
        .await
        .unwrap();

    // Must NEVER echo back to Discord.
    store
        .post_message(post_msg(
            "zane",
            "Checking from phone",
            MessageSource::Discord,
            Some("discord:500"),
        ))
        .await
        .unwrap();

    store.broadcast(HubEvent::ReviewSubmitted(sample_review(
        ReviewVerdict::Approved,
        Vec::new(),
    )));
    store.broadcast(HubEvent::ThreadUpdated(sample_thread()));
    // Subsequent update to the same thread (e.g. pin/lock) must NOT re-mirror.
    let mut pinned = sample_thread();
    pinned.pinned = true;
    store.broadcast(HubEvent::ThreadUpdated(pinned));

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while mock.recorded_posts().len() < 3 && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(60)).await;
    let _ = shutdown_tx.send(true);
    outbound.await.unwrap().unwrap();

    let posts = mock.recorded_posts();
    assert_eq!(posts.len(), 3);
    assert_eq!(posts[0].channel_id, "chan-42");
    assert_ne!(posts[0].assigned_id, "");
    assert_eq!(
        posts[0].authorization.as_deref(),
        Some("Bot secret-bot-token")
    );
    assert_eq!(
        posts[0].content,
        "**[opus · #general]** Shipped PR #101 @neon"
    );
    assert_eq!(
        posts[1].content,
        "**[CROSS-REVIEW: APPROVED]** item-42 @ 1a2b3c4 by neon — Verified locking semantics and error handling."
    );
    assert_eq!(
        posts[2].content,
        "**[Forum · #architecture] New thread by opus:** Architecture\nDiscuss"
    );
}

#[tokio::test]
async fn discord_inbound_seeds_history_ingests_human_mentions_and_deduplicates() {
    let mock = MockDiscordServer::spawn().await.unwrap();
    let store = InMemoryStore::new();
    store.upsert_project(penny_project()).await.unwrap();

    mock.push_message("100", "u1", "zane", Some("Zane"), "Old history 1");
    mock.push_message("101", "u1", "zane", Some("Zane"), "Old history 2");
    mock.push_message("102", "u1", "zane", Some("Zane"), "Old history 3");

    let bridge = DiscordBridge::new(
        store.clone(),
        "chan-99".to_string(),
        "bot-tok".to_string(),
        Some(mock.base_url()),
        15,
    );

    let seed = bridge.poll_once().await.unwrap();
    assert!(seed.seeded);
    assert_eq!(
        (seed.ingested, seed.last_message_id.as_deref()),
        (0, Some("102"))
    );
    assert_eq!(store.all_messages().len(), 0);

    let empty = bridge.poll_once().await.unwrap();
    assert_eq!(empty.fetched, 0);
    let gets = mock.recorded_gets();
    assert_eq!(gets[0].after, None);
    assert_eq!(gets[1].channel_id, "chan-99");
    assert_eq!(gets[1].authorization.as_deref(), Some("Bot bot-tok"));
    assert_eq!(gets[1].after.as_deref(), Some("102"));
    assert_eq!(gets[1].limit, Some(25));

    let _ = bridge
        .send_channel_message("**[opus · #general]** Outbound mirror")
        .await
        .unwrap();
    mock.push_message(
        "1005",
        "bot",
        "bridge-bot",
        None,
        "**[claude · #reviews]** Prior mirror",
    );
    mock.push_message(
        "1006",
        "u1",
        "zane",
        Some("Zane"),
        "@neon @opus please review PR #42",
    );
    mock.push_message("1007", "u1", "zane", Some("Zane"), "Thanks!");
    mock.queue_get_429_json(0.02);

    let mut live_rx = store.subscribe();
    let ingest = bridge.poll_once().await.unwrap();
    assert_eq!((ingest.ingested, ingest.skipped), (2, 2));
    assert_eq!(ingest.last_message_id.as_deref(), Some("1007"));

    let stored = store.all_messages();
    assert_eq!(stored.len(), 2);
    assert_eq!(stored[0].project_slug, "penny");
    assert_eq!(stored[0].channel, "general");
    assert_eq!(stored[0].author_id, "zane");
    assert_eq!(stored[0].source, MessageSource::Discord);
    assert_eq!(stored[0].external_ref.as_deref(), Some("discord:1006"));
    assert_eq!(stored[0].mentions, vec!["neon", "opus"]);

    assert!(matches!(
        live_rx.try_recv(),
        Ok(HubEvent::MessagePosted(ref m)) if m.external_ref.as_deref() == Some("discord:1006")
    ));

    // Pre-existing external_ref is deduplicated cleanly during poll_once.
    store
        .post_message(post_msg(
            "zane",
            "Already persisted",
            MessageSource::Discord,
            Some("discord:1008"),
        ))
        .await
        .unwrap();
    mock.push_message("1008", "u1", "zane", Some("Zane"), "Already persisted");
    let dedup = bridge.poll_once().await.unwrap();
    assert_eq!((dedup.fetched, dedup.ingested, dedup.skipped), (1, 0, 1));
    assert_eq!(store.all_messages().len(), 3);
}

#[tokio::test]
async fn discord_inbound_empty_channel_ingests_first_message_after_seed() {
    let mock = MockDiscordServer::spawn().await.unwrap();
    let store = InMemoryStore::new();
    let bridge = DiscordBridge::new(
        store.clone(),
        "chan-empty".to_string(),
        "bot-tok".to_string(),
        Some(mock.base_url()),
        15,
    )
    .with_default_project("bridge");

    let seed = bridge.poll_once().await.unwrap();
    assert!(seed.seeded);
    assert_eq!(seed.last_message_id, None);

    mock.push_message("2001", "u1", "zane", None, "First message @neon");
    let next = bridge.poll_once().await.unwrap();
    assert!(!next.seeded);
    assert_eq!(
        (next.ingested, next.last_message_id.as_deref()),
        (1, Some("2001"))
    );

    let msgs = store.all_messages();
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].project_slug, "bridge");
    assert_eq!(msgs[0].mentions, vec!["neon"]);
}
