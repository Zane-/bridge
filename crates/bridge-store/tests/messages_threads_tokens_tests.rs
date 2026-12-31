//! Integration tests for `SqliteStore`: messages, mention filtering, `external_ref` dedup,
//! and project forum threads with atomic reply counting and locked enforcement.

use bridge_core::{
    AgentRole, BridgeError, BridgeStore, CreateThread, CreateToken, HubEvent, MessageSource,
    PostMessage, ReadMessagesFilter, ThreadFilter, UpdateThread, thread_channel,
};
use bridge_store::SqliteStore;

fn msg_input(
    channel: &str,
    author: &str,
    body: &str,
    source: MessageSource,
    external_ref: Option<&str>,
) -> PostMessage {
    PostMessage {
        project_slug: "bridge".to_string(),
        channel: channel.to_string(),
        author_id: author.to_string(),
        author_display: None,
        author_role: None,
        body: body.to_string(),
        mentions: vec![],
        source,
        external_ref: external_ref.map(ToString::to_string),
    }
}

#[tokio::test]
async fn messages_seq_ordering_and_external_ref_dedup() {
    let store = SqliteStore::open_in_memory().expect("open store");
    assert_eq!(store.latest_seq().await.expect("initial latest_seq"), 0);

    let m1 = store
        .post_message(msg_input(
            "general",
            "zane",
            "First message",
            MessageSource::Discord,
            Some("discord:1001"),
        ))
        .await
        .expect("post m1");
    assert_eq!(m1.seq, 1);
    assert!(
        store
            .message_exists_by_external_ref(MessageSource::Discord, "discord:1001")
            .await
            .expect("exists")
    );
    assert!(
        !store
            .message_exists_by_external_ref(MessageSource::GitHub, "discord:1001")
            .await
            .expect("wrong source")
    );

    // Same (source, external_ref) is idempotent and returns original seq without duplicating.
    let dup = store
        .post_message(msg_input(
            "general",
            "zane",
            "retry",
            MessageSource::Discord,
            Some("discord:1001"),
        ))
        .await
        .expect("dedup post");
    assert_eq!(dup.seq, m1.seq);
    assert_eq!(dup.body, m1.body);
    assert_eq!(store.latest_seq().await.expect("seq unchanged"), 1);

    // Same external_ref from a different source fails with InvalidInput.
    let cross_src = store
        .post_message(msg_input(
            "general",
            "bot",
            "collision",
            MessageSource::GitHub,
            Some("discord:1001"),
        ))
        .await;
    assert!(matches!(cross_src, Err(BridgeError::InvalidInput(_))));

    let m2 = store
        .post_message(msg_input(
            "general",
            "opus",
            "second",
            MessageSource::Mcp,
            None,
        ))
        .await
        .expect("post m2");
    let m3 = store
        .post_message(msg_input(
            "reviews",
            "neon",
            "third",
            MessageSource::Mcp,
            None,
        ))
        .await
        .expect("post m3");
    assert_eq!((m2.seq, m3.seq), (2, 3));
    assert_eq!(store.latest_seq().await.expect("latest_seq"), 3);

    let after_1: Vec<i64> = store
        .read_messages(ReadMessagesFilter {
            project_slug: Some("bridge".to_string()),
            since: Some(1),
            ..Default::default()
        })
        .await
        .expect("since 1")
        .into_iter()
        .map(|m| m.seq)
        .collect();
    assert_eq!(after_1, vec![2, 3]);

    // Without `since`, `limit` returns the latest N messages in ascending seq order.
    let latest_two: Vec<i64> = store
        .read_messages(ReadMessagesFilter {
            project_slug: Some("bridge".to_string()),
            limit: Some(2),
            ..Default::default()
        })
        .await
        .expect("latest 2")
        .into_iter()
        .map(|m| m.seq)
        .collect();
    assert_eq!(latest_two, vec![2, 3]);
}

#[tokio::test]
async fn messages_before_cursor_pagination() {
    let store = SqliteStore::open_in_memory().expect("open store");

    for body in ["m1", "m2", "m3", "m4", "m5"] {
        store
            .post_message(msg_input("general", "neon", body, MessageSource::Mcp, None))
            .await
            .expect("post message");
    }

    // Backward cursor pagination via `before` returns the newest N messages strictly below cursor
    // in ascending seq order.
    let page_one: Vec<i64> = store
        .read_messages(ReadMessagesFilter {
            project_slug: Some("bridge".to_string()),
            channel: Some("general".to_string()),
            before: Some(5),
            limit: Some(2),
            ..Default::default()
        })
        .await
        .expect("before 5")
        .into_iter()
        .map(|m| m.seq)
        .collect();
    assert_eq!(page_one, vec![3, 4]);

    let page_two: Vec<i64> = store
        .read_messages(ReadMessagesFilter {
            project_slug: Some("bridge".to_string()),
            channel: Some("general".to_string()),
            before: Some(3),
            limit: Some(5),
            ..Default::default()
        })
        .await
        .expect("before 3")
        .into_iter()
        .map(|m| m.seq)
        .collect();
    assert_eq!(page_two, vec![1, 2]);
}

#[tokio::test]
async fn messages_read_receipts_ack_is_idempotent_and_skips_self() {
    let store = SqliteStore::open_in_memory().expect("open store");
    let mut rx = store.subscribe();

    let m1 = store
        .post_message(msg_input(
            "general",
            "zane",
            "Please check PR 418",
            MessageSource::Web,
            None,
        ))
        .await
        .expect("post m1");
    let _ = rx.try_recv();

    // Self-ack is ignored.
    let self_ack = store
        .ack_messages("zane", &[m1.seq])
        .await
        .expect("self ack");
    assert_eq!(self_ack.len(), 0);

    // First ack from neon-mac records timestamp and broadcasts HubEvent::MessageUpdated.
    let neon_ack = store
        .ack_messages("neon-mac", &[m1.seq])
        .await
        .expect("neon ack");
    assert_eq!(neon_ack.len(), 1);
    assert_eq!(neon_ack[0].reads.len(), 1);
    assert_eq!(neon_ack[0].reads[0].reader_id, "neon-mac");
    let first_ts = neon_ack[0].reads[0].read_at.clone();
    assert!(matches!(
        rx.try_recv(),
        Ok(HubEvent::MessageUpdated(m)) if m.seq == m1.seq && m.reads.len() == 1
    ));

    // Repeated ack from neon-mac is a no-op and preserves original timestamp.
    let repeat_ack = store
        .ack_messages("neon-mac", &[m1.seq])
        .await
        .expect("repeat ack");
    assert_eq!(repeat_ack.len(), 0);

    // Second reader (opus-mac) appends cleanly and persists on read_messages.
    let opus_ack = store
        .ack_messages("opus-mac", &[m1.seq])
        .await
        .expect("opus ack");
    assert_eq!(opus_ack.len(), 1);
    assert_eq!(opus_ack[0].reads.len(), 2);

    let loaded = store
        .read_messages(ReadMessagesFilter {
            project_slug: Some("bridge".to_string()),
            channel: Some("general".to_string()),
            ..Default::default()
        })
        .await
        .expect("read back");
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].reads.len(), 2);
    assert_eq!(loaded[0].reads[0].reader_id, "neon-mac");
    assert_eq!(loaded[0].reads[0].read_at, first_ts);
    assert_eq!(loaded[0].reads[1].reader_id, "opus-mac");

    let delta = store
        .list_message_reads_since(Some("bridge"), Some(&first_ts), 50)
        .await
        .expect("list reads since");
    assert_eq!(delta.len(), 2);
    assert_eq!(delta[0].seq, m1.seq);
    assert_eq!(delta[0].reader_id, "neon-mac");
    assert_eq!(delta[1].reader_id, "opus-mac");
}

#[tokio::test]
async fn messages_mention_extraction_and_filtering() {
    let store = SqliteStore::open_in_memory().expect("open store");

    let mut m1_in = msg_input(
        "general",
        "zane",
        "Hey @Neon and @Opus, ignore mail@example.com",
        MessageSource::Web,
        None,
    );
    m1_in.mentions = vec!["@Coordinator".to_string(), "neon".to_string()];
    let m1 = store.post_message(m1_in).await.expect("post m1");
    assert_eq!(m1.mentions, vec!["coordinator", "neon", "opus"]);

    let m2 = store
        .post_message(msg_input(
            "general",
            "opus",
            "@all status check",
            MessageSource::Mcp,
            None,
        ))
        .await
        .expect("post m2");
    assert_eq!(m2.mentions, vec!["all"]);

    store
        .post_message(msg_input(
            "general",
            "neon",
            "No mentions here",
            MessageSource::Mcp,
            None,
        ))
        .await
        .expect("post m3");

    // Filtering by handle matches explicit handle AND @all messages.
    let for_opus: Vec<i64> = store
        .read_messages(ReadMessagesFilter {
            project_slug: Some("bridge".to_string()),
            mention: Some("Opus".to_string()),
            ..Default::default()
        })
        .await
        .expect("read mentions")
        .into_iter()
        .map(|m| m.seq)
        .collect();
    assert_eq!(for_opus, vec![m1.seq, m2.seq]);
}

#[tokio::test]
async fn a_quiet_post_mentions_nobody() {
    let store = SqliteStore::open_in_memory().expect("open store");
    let mut input = msg_input(
        "general",
        "neon",
        "@opus thanks, @all this is done",
        MessageSource::Mcp,
        Some("ack-1"),
    );
    input.mentions = vec!["opus".to_string()];
    let quiet = store
        .post_quiet_message(input.clone(), None)
        .await
        .expect("quiet post");
    assert_eq!(quiet.mentions, [] as [String; 0]);
    assert_eq!(quiet.body, input.body);

    let read = |mention: Option<&str>| {
        store.read_messages(ReadMessagesFilter {
            mention: mention.map(ToString::to_string),
            ..Default::default()
        })
    };
    assert_eq!(read(None).await.expect("read").len(), 1);
    assert_eq!(read(Some("opus")).await.expect("read").len(), 0);

    // Posting it again under the same reference doesn't add the mentions.
    let again = store.post_message(input).await.expect("post again");
    assert_eq!(again.seq, quiet.seq);
    assert_eq!(again.mentions, [] as [String; 0]);
}

#[tokio::test]
async fn forum_threads_crud_ordering_and_filtering() {
    let store = SqliteStore::open_in_memory().expect("open store");

    let t1 = store
        .create_thread(CreateThread {
            project_slug: "bridge".to_string(),
            title: "Architecture RFC".to_string(),
            body: "Initial proposal".to_string(),
            category: Some("Architecture".to_string()),
            author_id: "opus".to_string(),
            author_model: Some("claude-opus-4-6".to_string()),
            tags: vec!["SQLite".to_string(), "RFC".to_string(), "rfc".to_string()],
            pinned: false,
        })
        .await
        .expect("create t1");
    assert_eq!(t1.category, "architecture");
    assert_eq!(t1.tags, vec!["rfc", "sqlite"]);
    assert_eq!(t1.reply_count, 0);

    let t2 = store
        .create_thread(CreateThread {
            project_slug: "bridge".to_string(),
            title: "Pinned rules".to_string(),
            body: "Read first".to_string(),
            category: None,
            author_id: "zane".to_string(),
            author_model: None,
            tags: vec!["rules".to_string()],
            pinned: true,
        })
        .await
        .expect("create t2");
    assert_eq!(t2.category, "general");

    let listed = store
        .list_threads(ThreadFilter {
            project_slug: Some("bridge".to_string()),
            ..Default::default()
        })
        .await
        .expect("list threads");
    assert_eq!(listed[0].id, t2.id);
    assert_eq!(listed[1].id, t1.id);

    let filtered = store
        .list_threads(ThreadFilter {
            project_slug: Some("bridge".to_string()),
            category: Some("architecture".to_string()),
            tag: Some("sqlite".to_string()),
            limit: None,
        })
        .await
        .expect("filter threads");
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].id, t1.id);

    assert!(matches!(
        store.get_thread("no-such-thread").await,
        Err(BridgeError::NotFound(_))
    ));
}

#[tokio::test]
async fn forum_threads_reply_counts_dedup_and_locked_enforcement() {
    let store = SqliteStore::open_in_memory().expect("open store");
    let mut rx = store.subscribe();

    let thread = store
        .create_thread(CreateThread {
            project_slug: "bridge".to_string(),
            title: "Forum replies".to_string(),
            body: "Discuss".to_string(),
            category: None,
            author_id: "opus".to_string(),
            author_model: None,
            tags: vec![],
            pinned: false,
        })
        .await
        .expect("create thread");
    assert!(matches!(rx.try_recv(), Ok(HubEvent::ThreadUpdated(t)) if t.id == thread.id));

    let reply = store
        .post_message(msg_input(
            &thread_channel(&thread.id),
            "neon",
            "Sounds great!",
            MessageSource::Mcp,
            Some("reply-1"),
        ))
        .await
        .expect("post thread reply");

    let fetched = store.get_thread(&thread.id).await.expect("get thread");
    assert_eq!(fetched.reply_count, 1);
    assert_eq!(fetched.last_activity_at, reply.created_at);
    assert!(matches!(rx.try_recv(), Ok(HubEvent::MessagePosted(m)) if m.seq == reply.seq));
    assert!(matches!(
        rx.try_recv(),
        Ok(HubEvent::ThreadUpdated(t)) if t.id == thread.id && t.reply_count == 1
    ));

    // Replaying same external_ref does NOT double-increment reply_count.
    store
        .post_message(msg_input(
            &thread_channel(&thread.id),
            "neon",
            "Sounds great!",
            MessageSource::Mcp,
            Some("reply-1"),
        ))
        .await
        .expect("dedup reply");
    assert_eq!(
        store.get_thread(&thread.id).await.expect("get").reply_count,
        1
    );

    // Locking thread blocks new replies with Forbidden.
    let locked = store
        .update_thread(
            &thread.id,
            UpdateThread {
                locked: Some(true),
                pinned: Some(true),
                ..Default::default()
            },
        )
        .await
        .expect("lock thread");
    assert!(locked.locked && locked.pinned);

    let rejected = store
        .post_message(msg_input(
            &thread_channel(&thread.id),
            "neon",
            "late reply",
            MessageSource::Mcp,
            None,
        ))
        .await;
    assert!(matches!(rejected, Err(BridgeError::Forbidden)));
    assert_eq!(
        store.get_thread(&thread.id).await.expect("get").reply_count,
        1
    );

    // Posting to a nonexistent thread channel fails with NotFound.
    let missing = store
        .post_message(msg_input(
            &thread_channel("missing-id"),
            "neon",
            "orphan",
            MessageSource::Mcp,
            None,
        ))
        .await;
    assert!(matches!(missing, Err(BridgeError::NotFound(_))));
}

#[tokio::test]
async fn forum_thread_reply_rejects_mismatched_project_slug() {
    let store = SqliteStore::open_in_memory().expect("open store");
    let thread = store
        .create_thread(CreateThread {
            project_slug: "bridge".to_string(),
            title: "Project-scoped thread".to_string(),
            body: "Only bridge replies allowed".to_string(),
            category: None,
            author_id: "opus".to_string(),
            author_model: None,
            tags: vec![],
            pinned: false,
        })
        .await
        .expect("create thread");

    let mut wrong_project = msg_input(
        &thread_channel(&thread.id),
        "neon",
        "cross-project leak",
        MessageSource::Mcp,
        None,
    );
    wrong_project.project_slug = "other-project".to_string();
    let err = store.post_message(wrong_project).await;
    assert!(matches!(err, Err(BridgeError::InvalidInput(_))));
    assert_eq!(
        store.get_thread(&thread.id).await.expect("get").reply_count,
        0
    );

    let leaked = store
        .read_messages(ReadMessagesFilter {
            project_slug: Some("other-project".to_string()),
            channel: Some(thread_channel(&thread.id)),
            ..Default::default()
        })
        .await
        .expect("read other project");
    assert_eq!(leaked.len(), 0);
}

#[tokio::test]
async fn pin_and_unpin_message_persists_and_emits_message_updated() {
    let store = SqliteStore::open_in_memory().expect("open store");
    let mut rx = store.subscribe();
    let msg = store
        .post_message(msg_input(
            "general",
            "zane",
            "Pin this message",
            MessageSource::Web,
            None,
        ))
        .await
        .expect("post message");
    assert!(!msg.pinned);
    assert!(matches!(rx.try_recv(), Ok(HubEvent::MessagePosted(m)) if m.seq == msg.seq));

    let pinned = store
        .set_message_pinned(msg.seq, true)
        .await
        .expect("pin message");
    assert!(pinned.pinned);
    assert!(matches!(
        rx.try_recv(),
        Ok(HubEvent::MessageUpdated(m)) if m.seq == msg.seq && m.pinned
    ));

    let read_back = store
        .read_messages(ReadMessagesFilter {
            project_slug: Some("bridge".to_string()),
            channel: Some("general".to_string()),
            ..Default::default()
        })
        .await
        .expect("read back");
    assert_eq!(read_back.len(), 1);
    assert!(read_back[0].pinned);

    let unpinned = store
        .set_message_pinned(msg.seq, false)
        .await
        .expect("unpin message");
    assert!(!unpinned.pinned);
    assert!(matches!(
        rx.try_recv(),
        Ok(HubEvent::MessageUpdated(m)) if m.seq == msg.seq && !m.pinned
    ));

    let missing = store.set_message_pinned(999_999, true).await;
    assert!(matches!(missing, Err(BridgeError::NotFound(_))));
    let invalid = store.set_message_pinned(0, true).await;
    assert!(matches!(invalid, Err(BridgeError::InvalidInput(_))));
}

#[tokio::test]
async fn typing_indicators_set_list_autoclear_and_expire() {
    let store = SqliteStore::open_in_memory().expect("open store");
    let mut rx = store.subscribe();

    let ind = store
        .set_typing(bridge_core::SetTyping {
            project_slug: "bridge".to_string(),
            channel: "general".to_string(),
            agent_id: "neon-mac".to_string(),
            typing: true,
            status: Some("  reviewing #1548\n ".to_string()),
            ttl_secs: Some(30),
        })
        .await
        .expect("set typing")
        .expect("active indicator");
    assert_eq!(ind.agent_id, "neon-mac");
    assert_eq!(ind.status.as_deref(), Some("reviewing #1548"));
    assert!(matches!(
        rx.try_recv(),
        Ok(HubEvent::TypingUpdated {
            typing: true,
            ref agent_id,
            ..
        }) if agent_id == "neon-mac"
    ));

    let listed = store
        .list_typing(Some("bridge"), Some("general"))
        .await
        .expect("list typing");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].agent_id, "neon-mac");

    let other_ch = store
        .list_typing(Some("bridge"), Some("reviews"))
        .await
        .expect("list other channel");
    assert_eq!(other_ch.len(), 0);

    // Posting a message in the same (project, channel, author) auto-clears the typing indicator!
    let _msg = store
        .post_message(msg_input(
            "general",
            "neon-mac",
            "Done reviewing!",
            MessageSource::Mcp,
            None,
        ))
        .await
        .expect("post message");
    assert!(matches!(
        rx.try_recv(),
        Ok(HubEvent::TypingUpdated {
            typing: false,
            ref agent_id,
            ..
        }) if agent_id == "neon-mac"
    ));
    assert!(matches!(rx.try_recv(), Ok(HubEvent::MessagePosted(_))));

    let after_post = store
        .list_typing(Some("bridge"), Some("general"))
        .await
        .expect("list after post");
    assert_eq!(after_post.len(), 0);

    // Explicit clear emits TypingUpdated { typing: false } once, then becomes a no-op.
    store
        .set_typing(bridge_core::SetTyping {
            project_slug: "bridge".to_string(),
            channel: "general".to_string(),
            agent_id: "opus-mac".to_string(),
            typing: true,
            status: None,
            ttl_secs: Some(20),
        })
        .await
        .expect("set opus typing");
    let _ = rx.try_recv();

    let cleared = store
        .set_typing(bridge_core::SetTyping {
            project_slug: "bridge".to_string(),
            channel: "general".to_string(),
            agent_id: "opus-mac".to_string(),
            typing: false,
            status: None,
            ttl_secs: None,
        })
        .await
        .expect("clear opus typing");
    assert!(cleared.is_none());
    assert!(matches!(
        rx.try_recv(),
        Ok(HubEvent::TypingUpdated {
            typing: false,
            ref agent_id,
            ..
        }) if agent_id == "opus-mac"
    ));
}

#[tokio::test]
async fn forum_thread_archive_restore_and_permanent_delete() {
    let store = SqliteStore::open_in_memory().expect("open store");
    let mut rx = store.subscribe();

    let thread = store
        .create_thread(CreateThread {
            project_slug: "bridge".to_string(),
            title: "Archive and delete lifecycle".to_string(),
            body: "Opening post".to_string(),
            category: Some("general".to_string()),
            author_id: "alice".to_string(),
            author_model: None,
            tags: vec!["cleanup".to_string()],
            pinned: false,
        })
        .await
        .expect("create thread");
    assert!(thread.archived_at.is_none());
    let _ = rx.try_recv();

    store
        .post_message(msg_input(
            &thread_channel(&thread.id),
            "bob",
            "reply to clean up",
            MessageSource::Web,
            None,
        ))
        .await
        .expect("post reply");
    store
        .set_thread_follow(&thread.id, "bob", true)
        .await
        .expect("follow thread");
    while rx.try_recv().is_ok() {}

    // Soft-archive records archived_at and emits ThreadUpdated.
    let archived = store
        .update_thread(
            &thread.id,
            UpdateThread {
                archived: Some(true),
                ..Default::default()
            },
        )
        .await
        .expect("archive thread");
    assert!(archived.archived_at.is_some());
    assert!(matches!(
        rx.try_recv(),
        Ok(HubEvent::ThreadUpdated(t)) if t.id == thread.id && t.archived_at.is_some()
    ));

    // Restoring clears archived_at.
    let restored = store
        .update_thread(
            &thread.id,
            UpdateThread {
                archived: Some(false),
                ..Default::default()
            },
        )
        .await
        .expect("restore thread");
    assert!(restored.archived_at.is_none());
    assert!(matches!(
        rx.try_recv(),
        Ok(HubEvent::ThreadUpdated(t)) if t.id == thread.id && t.archived_at.is_none()
    ));

    // Permanent delete removes thread, its replies, and its followers, and emits ThreadDeleted.
    store
        .delete_thread(&thread.id)
        .await
        .expect("delete thread");
    assert!(matches!(
        rx.try_recv(),
        Ok(HubEvent::ThreadDeleted {
            ref project_slug,
            ref thread_id,
        }) if project_slug == "bridge" && thread_id == &thread.id
    ));
    assert!(matches!(
        store.get_thread(&thread.id).await,
        Err(BridgeError::NotFound(_))
    ));
    assert_eq!(
        store
            .read_messages(ReadMessagesFilter {
                project_slug: Some("bridge".to_string()),
                channel: Some(thread_channel(&thread.id)),
                ..Default::default()
            })
            .await
            .expect("read replies")
            .len(),
        0
    );
    assert_eq!(
        store
            .list_thread_followers(&thread.id)
            .await
            .expect("followers"),
        Vec::<String>::new()
    );
    assert!(matches!(
        store.delete_thread(&thread.id).await,
        Err(BridgeError::NotFound(_))
    ));
}

/// A name matching a token's handle says nothing about who posted the message.
#[tokio::test]
async fn a_message_without_a_role_stays_without_one() {
    let store = SqliteStore::open_in_memory().expect("open store");
    store
        .create_token(CreateToken {
            name: "Zane".to_string(),
            agent_id: "zane".to_string(),
            role: AgentRole::Admin,
            model: None,
        })
        .await
        .expect("create token");
    for source in [MessageSource::Discord, MessageSource::Web] {
        let posted = store
            .post_message(msg_input("general", "zane", "hello", source, None))
            .await
            .expect("post");
        assert_eq!(posted.author_role, None);
        let read = store
            .read_messages(ReadMessagesFilter {
                project_slug: Some("bridge".to_string()),
                since: Some(posted.seq - 1),
                ..Default::default()
            })
            .await
            .expect("read");
        assert_eq!(read[0].author_role, None);
    }
}

async fn read_seqs(
    store: &SqliteStore,
    filter: ReadMessagesFilter,
) -> bridge_core::BridgeResult<Vec<i64>> {
    Ok(store
        .read_messages(filter)
        .await?
        .into_iter()
        .map(|m| m.seq)
        .collect())
}

#[tokio::test]
async fn read_messages_exclude_subagent_channels_filters_before_sql_limit() {
    let store = SqliteStore::open_in_memory().expect("open store");
    let post = |ch: &str, body: &str| msg_input(ch, "alice", body, MessageSource::Web, None);

    let m1 = store
        .post_message(post("general", "visible-1"))
        .await
        .unwrap();
    store
        .post_message(post("subagent:sub-a", "hidden-1"))
        .await
        .unwrap();
    store
        .post_message(post("SUBAGENT:sub-b", "hidden-2"))
        .await
        .unwrap();
    let m2 = store
        .post_message(post("general", "visible-2"))
        .await
        .unwrap();
    store
        .post_message(post("subagent:sub-c", "hidden-3"))
        .await
        .unwrap();
    let m3 = store
        .post_message(post("general", "visible-3"))
        .await
        .unwrap();

    let base = || ReadMessagesFilter {
        project_slug: Some("bridge".to_string()),
        limit: Some(2),
        ..Default::default()
    };

    // Without exclusion, limit=2 sees only m3 + subagent:sub-c (missing m2).
    assert_eq!(
        read_seqs(&store, base()).await.unwrap(),
        vec![m3.seq - 1, m3.seq]
    );

    // With exclude_subagent_channels=true, SQL LIMIT counts ONLY visible rows.
    let latest_filter = ReadMessagesFilter {
        exclude_subagent_channels: true,
        ..base()
    };
    assert_eq!(
        read_seqs(&store, latest_filter).await.unwrap(),
        vec![m2.seq, m3.seq]
    );

    // Backward pagination (`before` + `limit + 1`) detects older visible rows across subagent gaps.
    let before_filter = ReadMessagesFilter {
        before: Some(m3.seq),
        exclude_subagent_channels: true,
        ..base()
    };
    assert_eq!(
        read_seqs(&store, before_filter).await.unwrap(),
        vec![m1.seq, m2.seq]
    );

    // Forward pagination (`since`) also excludes subagent channels before applying LIMIT.
    let since_filter = ReadMessagesFilter {
        since: Some(m1.seq),
        exclude_subagent_channels: true,
        ..base()
    };
    assert_eq!(
        read_seqs(&store, since_filter).await.unwrap(),
        vec![m2.seq, m3.seq]
    );
}
