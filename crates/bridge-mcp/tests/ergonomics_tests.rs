//! Integration tests for compact `bridge_item_list`, paginated/bounded `bridge_read`,
//! and milestone `auto_drive` on `bridge_milestone_upsert`.

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use bridge_core::{
    AcceptanceCriterion, AgentRole, BridgeResult, BridgeStore, CreateItem, ItemKind, ItemStatus,
    MAX_MESSAGE_LIMIT, MemberRole, Message, MessageSource, PostMessage, Priority, UpdateItem,
    WorkItem,
};
use bridge_mcp::{McpState, MemberScope};
use common::{MockStore, call_tool, make_caller, spawn_mcp_server};
use serde_json::{Value, json};

async fn post_msg(
    store: &MockStore,
    project: &str,
    channel: &str,
    source: MessageSource,
    body: &str,
) -> BridgeResult<Message> {
    store
        .post_message(PostMessage {
            project_slug: project.to_string(),
            channel: channel.to_string(),
            author_id: "alice".to_string(),
            author_display: None,
            author_role: None,
            body: body.to_string(),
            mentions: Vec::new(),
            source,
            external_ref: None,
        })
        .await
}

fn response_seqs(resp: &Value) -> Vec<i64> {
    resp["messages"]
        .as_array()
        .map_or_default(|msgs| msgs.iter().filter_map(|m| m["seq"].as_i64()).collect())
}

async fn seed_parent_and_child_items(store: &MockStore) -> BridgeResult<(WorkItem, WorkItem)> {
    let parent = store
        .create_item(CreateItem {
            project_slug: "demo".to_string(),
            external_id: Some("EXT-1".to_string()),
            title: "Parent task".to_string(),
            kind: ItemKind::Task,
            status: Some(ItemStatus::InProgress),
            priority: Priority::P1,
            description: "Very long parent markdown description".to_string(),
            author_id: "alice".to_string(),
            author_model: Some("model-a".to_string()),
            pr_number: None,
            pr_url: None,
            branch: None,
            head_sha: None,
            checks_status: None,
            is_draft: false,
            is_fork: false,
            parent_id: None,
            blocked_by: Vec::new(),
            acceptance_criteria: vec![AcceptanceCriterion {
                id: "ac-1".to_string(),
                text: "Ship feature".to_string(),
                done: false,
                proof: None,
            }],
            external_readonly: false,
            needs_human: false,
            milestone_id: Some("ms-1".to_string()),
            from_github_sync: false,
            allow_checks_event: false,
        })
        .await?;

    let child = store
        .create_item(CreateItem {
            project_slug: "demo".to_string(),
            external_id: None,
            title: "Implement PR".to_string(),
            kind: ItemKind::Pr,
            status: Some(ItemStatus::InReview),
            priority: Priority::P0,
            description: "Huge PR description body that compact mode must omit".to_string(),
            author_id: "bob".to_string(),
            author_model: Some("model-b".to_string()),
            pr_number: Some(42),
            pr_url: Some("https://github.com/acme/demo/pull/42".to_string()),
            branch: Some("feat/demo".to_string()),
            head_sha: Some("0123456789abcdef0123456789abcdef01234567".to_string()),
            checks_status: Some("passing".to_string()),
            is_draft: false,
            is_fork: false,
            parent_id: Some(parent.id.clone()),
            blocked_by: vec![parent.id.clone()],
            acceptance_criteria: vec![AcceptanceCriterion {
                id: "ac-2".to_string(),
                text: "Add tests".to_string(),
                done: true,
                proof: Some("deadbeef".to_string()),
            }],
            external_readonly: false,
            needs_human: false,
            milestone_id: Some("ms-1".to_string()),
            from_github_sync: false,
            allow_checks_event: false,
        })
        .await?;

    let child = store
        .update_item(
            &child.id,
            UpdateItem {
                has_conflicts: Some(true),
                ..Default::default()
            },
        )
        .await?;
    Ok((parent, child))
}

#[tokio::test]
async fn item_list_compact_mode_returns_exact_concise_fields_and_preserves_default() {
    let store = Arc::new(MockStore::new());
    let (parent, child) = seed_parent_and_child_items(&store).await.unwrap();

    let state = Arc::new(McpState::new(Arc::clone(&store) as Arc<dyn BridgeStore>));
    let (addr, _handle) = spawn_mcp_server(state, Some(make_caller("alice", AgentRole::Agent)))
        .await
        .unwrap();
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    let (is_err, full_res) = call_tool(
        &client,
        &base,
        "bridge_item_list",
        json!({ "project_slug": "demo" }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(full_res["count"], 2);
    assert!(full_res.get("compact").is_none());
    let full_child = full_res["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|it| it["id"] == child.id)
        .expect("child item present");
    assert_eq!(
        full_child["description"],
        "Huge PR description body that compact mode must omit"
    );
    assert_eq!(full_child["pr_url"], "https://github.com/acme/demo/pull/42");
    assert_eq!(
        full_child["acceptance_criteria"].as_array().unwrap().len(),
        1
    );

    let (is_err, explicit_false) = call_tool(
        &client,
        &base,
        "bridge_item_list",
        json!({ "project_slug": "demo", "compact": false }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert!(explicit_false.get("compact").is_none());
    assert_eq!(explicit_false["count"], 2);

    let (is_err, compact_res) = call_tool(
        &client,
        &base,
        "bridge_item_list",
        json!({ "project_slug": "demo", "compact": true }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(compact_res["count"], 2);
    assert_eq!(compact_res["compact"], true);

    let expected_keys: BTreeSet<&str> = [
        "id",
        "project_slug",
        "kind",
        "status",
        "priority",
        "title",
        "assignee_id",
        "pr_number",
        "pr_state",
        "checks_status",
        "has_conflicts",
        "milestone_id",
        "parent_id",
        "updated_at",
    ]
    .into_iter()
    .collect();

    let items = compact_res["items"].as_array().unwrap();
    for item in items {
        let actual_keys: BTreeSet<&str> = item
            .as_object()
            .expect("compact item is JSON object")
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(actual_keys, expected_keys);
    }

    let compact_child = items
        .iter()
        .find(|it| it["id"] == child.id)
        .expect("compact child present");
    assert_eq!(compact_child["project_slug"], "demo");
    assert_eq!(compact_child["kind"], "pr");
    assert_eq!(compact_child["status"], "in_review");
    assert_eq!(compact_child["priority"], "P0");
    assert_eq!(compact_child["title"], "Implement PR");
    assert_eq!(compact_child["pr_number"], 42);
    assert_eq!(compact_child["pr_state"], "open");
    assert_eq!(compact_child["checks_status"], "passing");
    assert_eq!(compact_child["has_conflicts"], true);
    assert_eq!(compact_child["milestone_id"], "ms-1");
    assert_eq!(compact_child["parent_id"], parent.id);
}

#[tokio::test]
async fn bridge_read_backward_pagination_reports_exact_has_more_and_cursor() {
    let store = Arc::new(MockStore::new());
    for i in 1..=7 {
        post_msg(
            &store,
            "demo",
            "general",
            MessageSource::Mcp,
            &format!("message {i}"),
        )
        .await
        .unwrap();
    }

    let state = Arc::new(McpState::new(Arc::clone(&store) as Arc<dyn BridgeStore>));
    let (addr, _handle) = spawn_mcp_server(state, Some(make_caller("alice", AgentRole::Agent)))
        .await
        .unwrap();
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    let (is_err, page1) = call_tool(
        &client,
        &base,
        "bridge_read",
        json!({ "project_slug": "demo", "channel": "general", "limit": 3 }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(page1["count"], 3);
    assert_eq!(page1["latest_seq"], 7);
    assert_eq!(page1["has_more"], true);
    assert_eq!(page1["next_before_seq"], 5);
    assert_eq!(response_seqs(&page1), vec![5, 6, 7]);
    assert!(page1["messages"][0].get("body_truncated").is_none());
    assert!(page1["messages"][0].get("next_body_offset").is_none());

    let (is_err, page2) = call_tool(
        &client,
        &base,
        "bridge_read",
        json!({
            "project_slug": "demo",
            "channel": "general",
            "before_seq": page1["next_before_seq"],
            "limit": 3
        }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(response_seqs(&page2), vec![2, 3, 4]);
    assert_eq!(page2["has_more"], true);
    assert_eq!(page2["next_before_seq"], 2);

    let (is_err, page3) = call_tool(
        &client,
        &base,
        "bridge_read",
        json!({ "project_slug": "demo", "channel": "general", "before": 2, "limit": 3 }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(response_seqs(&page3), vec![1]);
    assert_eq!(page3["has_more"], false);
    assert!(page3["next_before_seq"].is_null());

    // Exact-size page reports has_more = false.
    let (is_err, exact) = call_tool(
        &client,
        &base,
        "bridge_read",
        json!({ "project_slug": "demo", "channel": "general", "limit": 7 }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(exact["count"], 7);
    assert_eq!(exact["has_more"], false);
    assert!(exact["next_before_seq"].is_null());
}

#[tokio::test]
async fn bridge_read_windowing_validation_and_max_limit_probe() {
    let store = Arc::new(MockStore::new());
    for i in 1..=7 {
        post_msg(
            &store,
            "demo",
            "general",
            MessageSource::Mcp,
            &format!("m{i}"),
        )
        .await
        .unwrap();
    }

    let state = Arc::new(McpState::new(Arc::clone(&store) as Arc<dyn BridgeStore>));
    let (addr, _handle) = spawn_mcp_server(state, Some(make_caller("alice", AgentRole::Agent)))
        .await
        .unwrap();
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    let (is_err, win1) = call_tool(
        &client,
        &base,
        "bridge_read",
        json!({
            "project_slug": "demo",
            "channel": "general",
            "since_seq": 2,
            "before_seq": 6,
            "limit": 2
        }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(response_seqs(&win1), vec![3, 4]);
    assert_eq!(win1["has_more"], true);
    assert!(win1["next_before_seq"].is_null());

    let (is_err, win2) = call_tool(
        &client,
        &base,
        "bridge_read",
        json!({
            "project_slug": "demo",
            "channel": "general",
            "since_seq": 4,
            "before_seq": 6,
            "limit": 2
        }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(response_seqs(&win2), vec![5]);
    assert_eq!(win2["has_more"], false);

    for bad in [
        json!({ "since_seq": 5, "before_seq": 5 }),
        json!({ "since_seq": 5, "before_seq": 3 }),
        json!({ "before_seq": 0 }),
        json!({ "seq": 0 }),
        json!({ "seq": 3, "since_seq": 1 }),
        json!({ "seq": 3, "before_seq": 5 }),
    ] {
        let (is_err, err) = call_tool(&client, &base, "bridge_read", bad).await.unwrap();
        assert!(is_err);
        assert_eq!(err["code"], "invalid_input");
    }

    // Verify MAX_MESSAGE_LIMIT boundary probe (exact 500 -> has_more false, 501 -> has_more true).
    for i in 1..=MAX_MESSAGE_LIMIT {
        post_msg(&store, "demo", "bulk", MessageSource::Mcp, &format!("b{i}"))
            .await
            .unwrap();
    }
    let (is_err, at_cap) = call_tool(
        &client,
        &base,
        "bridge_read",
        json!({ "project_slug": "demo", "channel": "bulk", "limit": MAX_MESSAGE_LIMIT }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(at_cap["count"], MAX_MESSAGE_LIMIT);
    assert_eq!(at_cap["has_more"], false);

    post_msg(&store, "demo", "bulk", MessageSource::Mcp, "overflow")
        .await
        .unwrap();
    let (is_err, over_cap) = call_tool(
        &client,
        &base,
        "bridge_read",
        json!({ "project_slug": "demo", "channel": "bulk", "limit": MAX_MESSAGE_LIMIT }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(over_cap["count"], MAX_MESSAGE_LIMIT);
    assert_eq!(over_cap["has_more"], true);
    assert_eq!(over_cap["next_before_seq"], over_cap["messages"][0]["seq"]);
}

#[tokio::test]
async fn bridge_read_seq_and_utf8_body_pagination_reconstructs_multibyte_text() {
    let store = Arc::new(MockStore::new());
    let full_body = "Decision 🚀 — 日本語 café 🎉 summary — final block ✅!";
    let msg = post_msg(&store, "demo", "general", MessageSource::Mcp, full_body)
        .await
        .unwrap();
    let _short = post_msg(&store, "demo", "general", MessageSource::Mcp, "ok")
        .await
        .unwrap();

    let state = Arc::new(McpState::new(Arc::clone(&store) as Arc<dyn BridgeStore>));
    let (addr, _handle) = spawn_mcp_server(state, Some(make_caller("alice", AgentRole::Agent)))
        .await
        .unwrap();
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    let total_chars = full_body.chars().count();
    let mut offset = 0usize;
    let mut reassembled = String::new();
    let mut chunks = 0usize;

    loop {
        let (is_err, resp) = call_tool(
            &client,
            &base,
            "bridge_read",
            json!({ "seq": msg.seq, "body_offset": offset, "max_body_chars": 7 }),
        )
        .await
        .unwrap();
        assert!(!is_err);
        assert_eq!(resp["count"], 1);
        assert_eq!(resp["has_more"], false);
        assert!(resp["next_before_seq"].is_null());

        let m = &resp["messages"][0];
        let piece = m["body"].as_str().unwrap();
        let piece_chars = piece.chars().count();
        assert!(piece_chars <= 7);
        assert_eq!(m["body_offset"], offset);
        assert_eq!(m["body_returned_chars"], piece_chars);
        assert_eq!(m["body_total_chars"], total_chars);

        reassembled.push_str(piece);
        chunks += 1;

        if m["body_truncated"].as_bool().unwrap() {
            let next = usize::try_from(m["next_body_offset"].as_u64().unwrap()).unwrap();
            assert_eq!(next, offset + piece_chars);
            offset = next;
        } else {
            assert!(m["next_body_offset"].is_null());
            break;
        }
    }

    assert!(chunks > 1, "should have paginated across multiple chunks");
    assert_eq!(reassembled, full_body);

    // Offset past end, tail-only offset, clamped 0, and multi-message list truncation.
    let (is_err, past_end) = call_tool(
        &client,
        &base,
        "bridge_read",
        json!({ "seq": msg.seq, "body_offset": total_chars + 10, "max_body_chars": 10 }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(past_end["messages"][0]["body"], "");
    assert_eq!(past_end["messages"][0]["body_truncated"], false);
    assert!(past_end["messages"][0]["next_body_offset"].is_null());

    let (is_err, tail_only) = call_tool(
        &client,
        &base,
        "bridge_read",
        json!({ "seq": msg.seq, "body_offset": 10 }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    let expected_tail: String = full_body.chars().skip(10).collect();
    assert_eq!(tail_only["messages"][0]["body"], expected_tail);
    assert_eq!(tail_only["messages"][0]["body_truncated"], false);

    let (is_err, clamped) = call_tool(
        &client,
        &base,
        "bridge_read",
        json!({ "seq": msg.seq, "max_body_chars": 0 }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(clamped["messages"][0]["body"], "D");
    assert_eq!(clamped["messages"][0]["next_body_offset"], 1);

    let (is_err, list_bounded) = call_tool(
        &client,
        &base,
        "bridge_read",
        json!({ "project_slug": "demo", "channel": "general", "max_body_chars": 10 }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(list_bounded["messages"][0]["body_truncated"], true);
    assert_eq!(list_bounded["messages"][0]["next_body_offset"], 10);
    assert_eq!(list_bounded["messages"][1]["body"], "ok");
    assert_eq!(list_bounded["messages"][1]["body_truncated"], false);
    assert!(list_bounded["messages"][1]["next_body_offset"].is_null());
}

#[tokio::test]
async fn bridge_read_seq_and_before_seq_enforce_member_and_subagent_isolation() {
    let store = Arc::new(MockStore::new());
    let alpha1 = post_msg(
        &store,
        "alpha",
        "general",
        MessageSource::Mcp,
        "alpha public",
    )
    .await
    .unwrap();
    let alpha_sub = post_msg(
        &store,
        "alpha",
        "subagent:sa-secret",
        MessageSource::Dispatched,
        "internal subagent traffic",
    )
    .await
    .unwrap();
    let beta1 = post_msg(&store, "beta", "general", MessageSource::Mcp, "beta secret")
        .await
        .unwrap();
    let alpha2 = post_msg(
        &store,
        "alpha",
        "general",
        MessageSource::Mcp,
        "alpha second",
    )
    .await
    .unwrap();

    let member_caller = make_caller("guest", AgentRole::ReadOnly).with_member(MemberScope {
        member_id: "mem-1".to_string(),
        display_name: "guest".to_string(),
        roles: BTreeMap::from([("alpha".to_string(), MemberRole::Viewer)]),
    });

    let state = Arc::new(McpState::new(Arc::clone(&store) as Arc<dyn BridgeStore>));
    let (member_addr, _h1) = spawn_mcp_server(Arc::clone(&state), Some(member_caller))
        .await
        .unwrap();
    let (owner_addr, _h2) = spawn_mcp_server(state, Some(make_caller("owner", AgentRole::Admin)))
        .await
        .unwrap();
    let client = reqwest::Client::new();
    let member_base = format!("http://{member_addr}");
    let owner_base = format!("http://{owner_addr}");

    let (is_err, ok_resp) = call_tool(
        &client,
        &member_base,
        "bridge_read",
        json!({ "seq": alpha1.seq }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(ok_resp["count"], 1);
    assert_eq!(ok_resp["messages"][0]["body"], "alpha public");

    for forbidden_seq in [alpha_sub.seq, beta1.seq, 9999] {
        let (is_err, err) = call_tool(
            &client,
            &member_base,
            "bridge_read",
            json!({ "seq": forbidden_seq }),
        )
        .await
        .unwrap();
        assert!(is_err, "member must not read seq {forbidden_seq}");
        assert_eq!(err["code"], "forbidden");
    }

    let (is_err, member_page) = call_tool(
        &client,
        &member_base,
        "bridge_read",
        json!({ "before_seq": alpha2.seq + 1, "limit": 10 }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(response_seqs(&member_page), vec![alpha1.seq, alpha2.seq]);

    let (is_err, owner_sub) = call_tool(
        &client,
        &owner_base,
        "bridge_read",
        json!({ "seq": alpha_sub.seq }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(owner_sub["count"], 1);
    assert_eq!(owner_sub["messages"][0]["channel"], "subagent:sa-secret");

    let (is_err, owner_missing) =
        call_tool(&client, &owner_base, "bridge_read", json!({ "seq": 9999 }))
            .await
            .unwrap();
    assert!(!is_err);
    assert_eq!(owner_missing["count"], 0);
    assert_eq!(owner_missing["has_more"], false);
}

#[tokio::test]
async fn bridge_read_member_pagination_skips_subagent_channels_for_accurate_has_more() {
    let store = Arc::new(MockStore::new());
    let alpha1 = post_msg(
        &store,
        "alpha",
        "general",
        MessageSource::Mcp,
        "alpha first",
    )
    .await
    .unwrap();
    let _sub1 = post_msg(
        &store,
        "alpha",
        "subagent:sa-1",
        MessageSource::Dispatched,
        "hidden child 1",
    )
    .await
    .unwrap();
    let _sub2 = post_msg(
        &store,
        "alpha",
        "subagent:sa-2",
        MessageSource::Dispatched,
        "hidden child 2",
    )
    .await
    .unwrap();
    let alpha2 = post_msg(
        &store,
        "alpha",
        "general",
        MessageSource::Mcp,
        "alpha second",
    )
    .await
    .unwrap();

    let member_caller = make_caller("guest", AgentRole::ReadOnly).with_member(MemberScope {
        member_id: "mem-1".to_string(),
        display_name: "guest".to_string(),
        roles: BTreeMap::from([("alpha".to_string(), MemberRole::Viewer)]),
    });
    let state = Arc::new(McpState::new(Arc::clone(&store) as Arc<dyn BridgeStore>));
    let (member_addr, _handle) = spawn_mcp_server(state, Some(member_caller)).await.unwrap();
    let client = reqwest::Client::new();
    let member_base = format!("http://{member_addr}");

    // Backward page with limit: 1 must skip subagent:* rows in the store query so has_more is true.
    let (is_err, page1) = call_tool(
        &client,
        &member_base,
        "bridge_read",
        json!({ "project_slug": "alpha", "limit": 1 }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(response_seqs(&page1), vec![alpha2.seq]);
    assert_eq!(page1["has_more"], true);
    assert_eq!(page1["next_before_seq"], alpha2.seq);

    let (is_err, page2) = call_tool(
        &client,
        &member_base,
        "bridge_read",
        json!({
            "project_slug": "alpha",
            "before_seq": page1["next_before_seq"],
            "limit": 1
        }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(response_seqs(&page2), vec![alpha1.seq]);
    assert_eq!(page2["has_more"], false);
    assert!(page2["next_before_seq"].is_null());

    // Forward pagination across intervening subagent:* rows also reports has_more = true.
    let (is_err, fwd) = call_tool(
        &client,
        &member_base,
        "bridge_read",
        json!({ "project_slug": "alpha", "since_seq": 0, "limit": 1 }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(response_seqs(&fwd), vec![alpha1.seq]);
    assert_eq!(fwd["has_more"], true);
    assert!(fwd["next_before_seq"].is_null());
}

#[tokio::test]
async fn milestone_upsert_wires_auto_drive_on_create_and_update() {
    let store = Arc::new(MockStore::new());
    let state = Arc::new(McpState::new(Arc::clone(&store) as Arc<dyn BridgeStore>));
    let (addr, _handle) = spawn_mcp_server(state, Some(make_caller("owner", AgentRole::Admin)))
        .await
        .unwrap();
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    let (is_err, m1) = call_tool(
        &client,
        &base,
        "bridge_milestone_upsert",
        json!({ "project_slug": "demo", "title": "M1 Manual" }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(m1["auto_drive"], false);

    let (is_err, m2) = call_tool(
        &client,
        &base,
        "bridge_milestone_upsert",
        json!({
            "project_slug": "demo",
            "title": "M2 Autonomous",
            "status": "active",
            "auto_drive": true
        }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(m2["auto_drive"], true);
    let m2_id = m2["id"].as_str().unwrap().to_string();

    let (is_err, m2_renamed) = call_tool(
        &client,
        &base,
        "bridge_milestone_upsert",
        json!({ "milestone_id": m2_id, "title": "M2 Renamed" }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(m2_renamed["title"], "M2 Renamed");
    assert_eq!(m2_renamed["auto_drive"], true);

    let (is_err, m2_off) = call_tool(
        &client,
        &base,
        "bridge_milestone_upsert",
        json!({ "milestone_id": m2_id, "auto_drive": false }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(m2_off["auto_drive"], false);

    let resp: Value = client
        .post(format!("{base}/mcp"))
        .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let tools = resp["result"]["tools"].as_array().unwrap();
    let find_props = |name: &str| {
        tools
            .iter()
            .find(|t| t["name"].as_str() == Some(name))
            .unwrap()["inputSchema"]["properties"]
            .as_object()
            .unwrap()
            .clone()
    };

    assert!(find_props("bridge_item_list").contains_key("compact"));
    let read_props = find_props("bridge_read");
    for key in ["before_seq", "seq", "max_body_chars", "body_offset"] {
        assert!(read_props.contains_key(key), "bridge_read missing {key}");
    }
    assert!(find_props("bridge_milestone_upsert").contains_key("auto_drive"));
}

#[tokio::test]
async fn milestone_upsert_forbids_auto_drive_for_non_admin_agents_and_members() {
    let store = Arc::new(MockStore::new());
    let state = Arc::new(McpState::new(Arc::clone(&store) as Arc<dyn BridgeStore>));

    let (owner_addr, _h_owner) = spawn_mcp_server(
        Arc::clone(&state),
        Some(make_caller("owner", AgentRole::Admin)),
    )
    .await
    .unwrap();
    let (agent_addr, _h_agent) = spawn_mcp_server(
        Arc::clone(&state),
        Some(make_caller("alice", AgentRole::Agent)),
    )
    .await
    .unwrap();
    let contributor = make_caller("sam", AgentRole::Agent).with_member(MemberScope {
        member_id: "mem-sam".to_string(),
        display_name: "Sam".to_string(),
        roles: BTreeMap::from([("demo".to_string(), MemberRole::Contributor)]),
    });
    let (member_addr, _h_member) = spawn_mcp_server(state, Some(contributor)).await.unwrap();

    let client = reqwest::Client::new();
    let owner_base = format!("http://{owner_addr}");
    let agent_base = format!("http://{agent_addr}");
    let member_base = format!("http://{member_addr}");

    // Owner seeds an active auto_drive milestone.
    let (is_err, owner_ms) = call_tool(
        &client,
        &owner_base,
        "bridge_milestone_upsert",
        json!({
            "project_slug": "demo",
            "title": "Owner Auto",
            "status": "active",
            "auto_drive": true
        }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    let owner_ms_id = owner_ms["id"].as_str().unwrap().to_string();

    for (label, base) in [("agent", &agent_base), ("contributor", &member_base)] {
        // Creating with auto_drive = true is forbidden.
        let (is_err, err) = call_tool(
            &client,
            base,
            "bridge_milestone_upsert",
            json!({
                "project_slug": "demo",
                "title": format!("{label} auto"),
                "auto_drive": true
            }),
        )
        .await
        .unwrap();
        assert!(is_err, "{label} must not create auto_drive=true milestone");
        assert_eq!(err["code"], "forbidden");

        // Creating without auto_drive succeeds.
        let (is_err, created) = call_tool(
            &client,
            base,
            "bridge_milestone_upsert",
            json!({ "project_slug": "demo", "title": format!("{label} manual") }),
        )
        .await
        .unwrap();
        assert!(!is_err, "{label} should create manual milestone: {created}");
        assert_eq!(created["auto_drive"], false);
        let created_id = created["id"].as_str().unwrap().to_string();

        // Editing without auto_drive succeeds.
        let (is_err, edited) = call_tool(
            &client,
            base,
            "bridge_milestone_upsert",
            json!({ "milestone_id": created_id, "title": format!("{label} manual v2") }),
        )
        .await
        .unwrap();
        assert!(!is_err, "{label} should edit manual milestone: {edited}");
        assert_eq!(edited["auto_drive"], false);

        // Enabling auto_drive on update is forbidden.
        let (is_err, err_on) = call_tool(
            &client,
            base,
            "bridge_milestone_upsert",
            json!({ "milestone_id": created_id, "auto_drive": true }),
        )
        .await
        .unwrap();
        assert!(is_err, "{label} must not enable auto_drive on update");
        assert_eq!(err_on["code"], "forbidden");

        // Disabling an owner's auto_drive milestone on update is also forbidden.
        let (is_err, err_off) = call_tool(
            &client,
            base,
            "bridge_milestone_upsert",
            json!({ "milestone_id": owner_ms_id, "auto_drive": false }),
        )
        .await
        .unwrap();
        assert!(is_err, "{label} must not disable auto_drive on update");
        assert_eq!(err_off["code"], "forbidden");
    }

    // Owner's milestone remained auto_drive = true throughout.
    let stored = store.get_milestone(&owner_ms_id).await.unwrap().unwrap();
    assert!(stored.auto_drive);
}
