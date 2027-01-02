//! End-to-end HTTP, SQLite, APNs JWT, and push classification tests for iOS push notifications
//! and custom project channels.

#![allow(clippy::expect_used, clippy::unwrap_used)]

mod common;

use anyhow::Result;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use bridge_core::{
    AgentRole, ApprovalKind, ApprovalRequest, ApprovalState, ItemKind, ItemStatus, Message,
    MessageSource, NotificationPreferences, PermissionProfile, Priority, SessionRoute,
    SessionState, WorkItem,
};
use bridge_server::AuthConfig;
use bridge_server::push::{
    PushCategory, build_apns_jwt, classify_approval_push, classify_item_transition_push,
    classify_item_transition_push_with_dependency_state, classify_message_push,
    classify_session_transition_push, redact_device_token,
};
use p256::ecdsa::signature::Verifier;
use p256::ecdsa::{Signature, SigningKey, VerifyingKey};
use reqwest::StatusCode;
use serde_json::{Value, json};

use crate::common::TestServer;

#[test]
fn apns_jwt_signs_valid_es256_token_and_redacts_device_tokens() {
    let key = SigningKey::from_slice(&[7u8; 32]).expect("valid non-zero P-256 scalar");
    let jwt = build_apns_jwt(&key, "KEY1234567", "5JJEQPGEML", 1_760_000_000);
    let parts: Vec<&str> = jwt.split('.').collect();
    assert_eq!(parts.len(), 3);

    let header: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[0]).unwrap()).unwrap();
    assert_eq!(header["alg"], "ES256");
    assert_eq!(header["kid"], "KEY1234567");

    let claims: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[1]).unwrap()).unwrap();
    assert_eq!(claims["iss"], "5JJEQPGEML");
    assert_eq!(claims["iat"], 1_760_000_000);

    let sig_bytes = URL_SAFE_NO_PAD.decode(parts[2]).unwrap();
    assert_eq!(sig_bytes.len(), 64);
    let sig = Signature::from_slice(&sig_bytes).unwrap();
    let vk = VerifyingKey::from(&key);
    let signing_input = format!("{}.{}", parts[0], parts[1]);
    vk.verify(signing_input.as_bytes(), &sig)
        .expect("ES256 signature must verify");

    assert_eq!(
        redact_device_token("abcdef1234567890fedcba9876"),
        "abcdef…9876"
    );
    assert_eq!(redact_device_token("short"), "***");
}

#[test]
#[allow(clippy::too_many_lines)]
fn push_classification_respects_all_preferences_and_deduplicates() {
    let mut prefs = NotificationPreferences::defaults_for("zane");
    let msg = Message {
        seq: 42,
        project_slug: "bridge".to_string(),
        channel: "thread:t-1".to_string(),
        author_id: "opus-mac".to_string(),
        author_display: Some("Tuppence".to_string()),
        author_role: Some(AgentRole::Agent),
        body: "@zane PR #1 is ready for you".to_string(),
        mentions: vec!["zane".to_string()],
        source: MessageSource::Mcp,
        external_ref: None,
        pinned: false,
        quiet: false,
        reads: vec![],
        not_started: vec![],
        created_at: "2026-12-27T05:00:00Z".to_string(),
    };

    // Self-authored messages never notify.
    assert!(
        classify_message_push(&msg, "opus-mac", &prefs, true, Some("Design"), Some(1)).is_none()
    );

    // Mention + followed thread -> single DirectMention notification (not duplicated).
    let direct = classify_message_push(&msg, "zane", &prefs, true, Some("Design"), Some(2))
        .expect("direct mention push");
    assert_eq!(direct.category, PushCategory::DirectMention);
    assert_eq!(direct.thread_id.as_deref(), Some("t-1"));
    assert_eq!(direct.badge, Some(2));
    let apns_json = direct.to_apns_json();
    assert_eq!(apns_json["aps"]["badge"], 2);
    assert_eq!(apns_json["bridge"]["thread_id"], "t-1");

    // Disabling direct_mentions falls back to followed_threads when following.
    prefs.direct_mentions = false;
    let followed = classify_message_push(&msg, "zane", &prefs, true, Some("Design"), None)
        .expect("followed thread push");
    assert_eq!(followed.category, PushCategory::FollowedThread);

    // Master switch off suppresses everything.
    prefs.enabled = false;
    assert!(classify_message_push(&msg, "zane", &prefs, true, Some("Design"), None).is_none());

    // Approval card -> NeedsYou.
    prefs.enabled = true;
    let approval = ApprovalRequest {
        id: "apr-1".to_string(),
        project_slug: "bridge".to_string(),
        channel: "thread:t-1".to_string(),
        message_seq: Some(43),
        requester_id: "opus-mac".to_string(),
        action_kind: "merge_pr".to_string(),
        title: "Merge PR #1".to_string(),
        target: "PR #1".to_string(),
        details: "Ready to merge".to_string(),
        options: vec!["Approve".to_string(), "Reject".to_string()],
        option_specs: vec![],
        kind: ApprovalKind::Approval,
        multi_select: false,
        min_selections: 1,
        max_selections: 1,
        allow_other: false,
        state: ApprovalState::Pending,
        decision: None,
        selected_options: vec![],
        decision_text: None,
        decision_approved: None,
        decision_note: None,
        decided_by: None,
        decided_at: None,
        used_at: None,
        used_by: None,
        expires_at: None,
        created_at: "2026-12-27T05:00:00Z".to_string(),
        updated_at: "2026-12-27T05:00:00Z".to_string(),
    };
    let apr_push = classify_approval_push(&approval, "zane", &prefs, Some(1)).expect("approval");
    assert_eq!(apr_push.category, PushCategory::NeedsYou);
    assert_eq!(apr_push.approval_id.as_deref(), Some("apr-1"));
    prefs.needs_you = false;
    assert!(classify_approval_push(&approval, "zane", &prefs, Some(1)).is_none());

    // PR merged transition fires once when transitioning into Merged.
    prefs.needs_you = true;
    let item = WorkItem {
        id: "item-1".to_string(),
        project_slug: "bridge".to_string(),
        external_id: None,
        kind: ItemKind::Pr,
        title: "Inline mentions".to_string(),
        description: String::new(),
        status: ItemStatus::Merged,
        priority: Priority::P1,
        author_id: "neon-mac".to_string(),
        author_model: Some("gemini".to_string()),
        assignee_id: None,
        claimed_at: None,
        lease_expires_at: None,
        lease_note: None,
        claim_scope: None,
        pr_number: Some(3),
        pr_url: None,
        pr_state: Some(bridge_core::PrState::Merged),
        is_draft: false,
        is_fork: false,
        has_conflicts: None,
        branch: Some("neon/inline-mentions".to_string()),
        head_sha: Some("abc1234".to_string()),
        checks_status: None,
        parent_id: None,
        blocked_by: vec![],
        acceptance_criteria: vec![],
        external_readonly: false,
        needs_human: false,
        milestone_id: None,
        archived_at: None,
        created_at: "2026-12-27T05:00:00Z".to_string(),
        updated_at: "2026-12-27T05:01:00Z".to_string(),
    };
    assert!(classify_item_transition_push(&item, Some(ItemStatus::Merged), &prefs, None).is_none());
    let merged_push =
        classify_item_transition_push(&item, Some(ItemStatus::Approved), &prefs, None)
            .expect("pr merged push");
    assert_eq!(merged_push.category, PushCategory::PrMerged);

    // Reviewer requesting changes is handled by the PR author and must NOT wake the human.
    let mut changes_req_item = item.clone();
    changes_req_item.status = ItemStatus::ChangesRequested;
    assert!(
        classify_item_transition_push(&changes_req_item, Some(ItemStatus::InReview), &prefs, None)
            .is_none()
    );

    // Explicitly blocked items without open upstream dependencies still fire a NeedsYou push.
    let mut blocked_item = item.clone();
    blocked_item.status = ItemStatus::Blocked;
    let blocked_push =
        classify_item_transition_push(&blocked_item, Some(ItemStatus::InReview), &prefs, Some(1))
            .expect("blocked push");
    assert_eq!(blocked_push.category, PushCategory::NeedsYou);

    // Dependency-blocked items waiting on open upstream tasks must NOT wake the human.
    assert!(
        classify_item_transition_push_with_dependency_state(
            &blocked_item,
            Some(ItemStatus::InReview),
            &prefs,
            Some(1),
            true,
        )
        .is_none()
    );

    // Session route transitioning into NeedsInput fires NeedsYou once.
    let route = SessionRoute {
        id: "rt-1".to_string(),
        agent_id: "neon-mac".to_string(),
        project_slug: "bridge".to_string(),
        scope_key: "thread:t-1".to_string(),
        reply_channel: "thread:t-1".to_string(),
        runtime: "agy".to_string(),
        session_id: "s-1".to_string(),
        cwd: "/tmp".to_string(),
        worktree_branch: None,
        state: SessionState::NeedsInput,
        permission_profile: PermissionProfile::WorktreeEdit,
        turn_count: 2,
        consecutive_agent_turns: 4,
        last_dispatched_seq: 42,
        last_error: Some("Waiting on human input".to_string()),
        created_at: "2026-12-27T05:00:00Z".to_string(),
        updated_at: "2026-12-27T05:02:00Z".to_string(),
        reset_at: None,
    };
    assert!(
        classify_session_transition_push(&route, Some(SessionState::NeedsInput), &prefs, None)
            .is_none()
    );
    let needs_input_push =
        classify_session_transition_push(&route, Some(SessionState::Working), &prefs, None)
            .expect("needs input push");
    assert_eq!(needs_input_push.category, PushCategory::NeedsYou);
    assert_eq!(needs_input_push.thread_id.as_deref(), Some("t-1"));
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn notification_prefs_push_devices_and_custom_channels_e2e() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    let (_, admin_tok) = server.mint_token("zane", AgentRole::Admin).await?;
    let (_, ro_tok) = server.mint_token("viewer", AgentRole::ReadOnly).await?;

    // Create a project first.
    let _ = server
        .post_expect_json(
            "/api/projects",
            Some(&admin_tok),
            json!({ "slug": "bridge", "name": "Bridge" }),
            StatusCode::OK,
        )
        .await?;

    // 1. Default notification preferences are all enabled.
    let initial: Value = server
        .client
        .get(format!("{}/api/notifications/prefs", server.base_url))
        .bearer_auth(&admin_tok)
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(initial["prefs"]["enabled"], true);
    assert_eq!(initial["prefs"]["direct_mentions"], true);
    assert_eq!(initial["prefs"]["followed_threads"], true);
    assert_eq!(initial["prefs"]["prs_merged"], true);
    assert_eq!(initial["prefs"]["needs_you"], true);
    assert_eq!(initial["apns"]["configured"], false);

    // 2. Patch preferences and verify persistence.
    let patched: Value = server
        .client
        .patch(format!("{}/api/notifications/prefs", server.base_url))
        .bearer_auth(&admin_tok)
        .json(&json!({ "prs_merged": false, "followed_threads": false }))
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(patched["prefs"]["prs_merged"], false);
    assert_eq!(patched["prefs"]["followed_threads"], false);
    assert_eq!(patched["prefs"]["direct_mentions"], true);
    assert_eq!(patched["prefs"]["needs_you"], true);

    // 3. Register an iOS push device -> returned token is redacted.
    let reg_resp = server
        .client
        .post(format!("{}/api/push/devices", server.base_url))
        .bearer_auth(&admin_tok)
        .json(&json!({
            "platform": "ios",
            "device_token": "0123456789abcdef0123456789abcdef",
            "bundle_id": "dev.bridge.app",
            "sandbox": true,
            "device_name": "Alex's iPhone"
        }))
        .send()
        .await?;
    assert_eq!(reg_resp.status(), StatusCode::CREATED);
    let dev: Value = reg_resp.json().await?;
    assert_eq!(dev["token_preview"], "012345…cdef");
    assert!(dev.get("device_token").is_none());

    // 4. Test push endpoint reports honest unconfigured status when APNs key isn't present.
    let test_push: Value = server
        .client
        .post(format!("{}/api/push/test", server.base_url))
        .bearer_auth(&admin_tok)
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(test_push["apns_configured"], false);
    assert_eq!(test_push["devices_targeted"], 1);

    // 5. Unregister push device.
    let del: Value = server
        .client
        .delete(format!(
            "{}/api/push/devices?device_token=0123456789abcdef0123456789abcdef",
            server.base_url
        ))
        .bearer_auth(&admin_tok)
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(del["removed"], true);

    // 6. Custom channels: ReadOnly blocked, Admin/Agent can create and bootstrap lists it.
    let ro_resp = server
        .client
        .post(format!("{}/api/channels", server.base_url))
        .bearer_auth(&ro_tok)
        .json(&json!({ "project_slug": "bridge", "name": "deployments" }))
        .send()
        .await?;
    assert_eq!(ro_resp.status(), StatusCode::FORBIDDEN);

    let created_ch = server
        .client
        .post(format!("{}/api/channels", server.base_url))
        .bearer_auth(&admin_tok)
        .json(&json!({ "project_slug": "bridge", "name": "#Deployments" }))
        .send()
        .await?;
    assert_eq!(created_ch.status(), StatusCode::CREATED);
    let ch_json: Value = created_ch.json().await?;
    assert_eq!(ch_json["name"], "deployments");

    let boot: Value = server
        .client
        .get(format!("{}/api/bootstrap?project=bridge", server.base_url))
        .bearer_auth(&admin_tok)
        .send()
        .await?
        .json()
        .await?;
    let boot_channels = boot["channels"].as_array().unwrap();
    assert!(boot_channels.iter().any(|v| v == "deployments"));
    assert_eq!(boot["notification_prefs"]["prs_merged"], false);

    Ok(())
}
