//! End-to-end integration tests for `GitHubBridgeHooks` via REST and MCP endpoints.

mod common;

use bridge_connectors::CommandOutput;
use bridge_core::AgentRole;
use bridge_server::AuthConfig;
use reqwest::StatusCode;
use serde_json::json;

use crate::common::TestServer;

#[tokio::test]
async fn github_sync_review_queue_and_post_review_hooks() {
    let gh_list = serde_json::to_string(&json!([{
        "number": 42,
        "title": "Add atomic claim leases",
        "url": "https://github.com/acme/penny/pull/42",
        "headRefName": "claude/atomic-leases",
        "headRefOid": "deadbeef1234",
        "isDraft": false,
        "body": "Generated with Claude Code",
        "statusCheckRollup": [{"conclusion": "SUCCESS", "state": "COMPLETED"}]
    }]))
    .unwrap();
    let gh_outputs = vec![
        CommandOutput {
            status_code: 0,
            stdout: gh_list,
            stderr: String::new(),
        },
        CommandOutput {
            status_code: 0,
            stdout: "https://github.com/acme/penny/pull/42#issuecomment-999\n".to_string(),
            stderr: String::new(),
        },
    ];
    let srv = TestServer::spawn(AuthConfig::fail_closed(), gh_outputs)
        .await
        .unwrap();
    let (_, opus) = srv
        .mint_token("claude-opus", AgentRole::Agent)
        .await
        .unwrap();
    let (_, neon) = srv
        .mint_token("gemini-neon", AgentRole::Agent)
        .await
        .unwrap();

    srv.seed_penny_project_as_admin().await.unwrap();

    let sync = srv
        .post_expect_json(
            "/api/github/sync",
            Some(&opus),
            json!({"project_slug": "penny"}),
            StatusCode::OK,
        )
        .await
        .unwrap();
    assert_eq!(sync["created"], 1);
    assert_eq!(sync["synced"], 1);
    let pr_item_id = sync["item_ids"][0].as_str().unwrap().to_string();

    let queue = srv
        .get_json(
            "/api/review-queue?project=penny&reviewer_model=gemini&prefer_cross_model=true",
            Some(&neon),
        )
        .await
        .unwrap();
    assert!(
        queue
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["id"] == pr_item_id)
    );

    let rev_body = json!({
        "reviewer_model": "gemini-3-pro",
        "head_sha": "deadbeef1234",
        "verdict": "approved",
        "summary": "Clean atomic leasing",
        "findings": [],
        "post_to_github": true
    });
    let rev = srv
        .post_expect_json(
            &format!("/api/items/{pr_item_id}/reviews"),
            Some(&neon),
            rev_body,
            StatusCode::CREATED,
        )
        .await
        .unwrap();
    assert_eq!(rev["posted_to_github"], true);
    assert_eq!(
        rev["github_comment_url"],
        "https://github.com/acme/penny/pull/42#issuecomment-999"
    );
    assert_eq!(rev["item"]["status"], "approved");

    let bridges = srv
        .get_json("/api/bridges/status", Some(&opus))
        .await
        .unwrap();
    assert_eq!(bridges["github"]["repo"], "acme/penny");
    assert!(bridges["github"]["last_sync_at"].is_string());

    let calls = srv.gh_runner.calls();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].program, "gh");
    assert_eq!(calls[1].program, "gh");
    assert!(
        calls[1]
            .stdin
            .as_deref()
            .is_some_and(|s| s.contains("CROSS-REVIEW:"))
    );
}

fn draft_pr_fixture(head_sha: &str) -> CommandOutput {
    let stdout = json!([{
        "number": 77,
        "title": "P7.1 (feature): draft PR awaiting review",
        "url": "https://github.com/acme/penny/pull/77",
        "headRefName": "claude/draft-review",
        "headRefOid": head_sha,
        "isDraft": true,
        "body": "Generated with Claude Code",
        "statusCheckRollup": [{"conclusion": "SUCCESS", "state": "COMPLETED"}]
    }])
    .to_string();
    CommandOutput {
        status_code: 0,
        stdout,
        stderr: String::new(),
    }
}

#[tokio::test]
async fn github_sync_draft_pr_surfaces_in_mcp_review_queue_and_tracks_head_sha() {
    let srv = TestServer::spawn(
        AuthConfig::fail_closed(),
        vec![
            draft_pr_fixture("draftsha1111"),
            draft_pr_fixture("draftsha2222"),
        ],
    )
    .await
    .unwrap();
    let (_, neon) = srv
        .mint_token("gemini-neon", AgentRole::Agent)
        .await
        .unwrap();
    srv.seed_penny_project_as_admin().await.unwrap();

    let sid = srv.mcp_initialize(&neon).await.unwrap();
    let q_args = json!({
        "project_slug": "penny",
        "reviewer_id": "gemini-neon",
        "reviewer_model": "gemini-3-pro"
    });

    // 1. Sync draft PR -> stored as in_progress and immediately eligible in bridge_review_queue.
    let sync1 = srv
        .mcp_tool_call(
            &neon,
            &sid,
            2,
            "bridge_github_sync",
            json!({"project_slug": "penny"}),
        )
        .await
        .unwrap();
    let pr_id = sync1["item_ids"][0].as_str().unwrap().to_string();

    let q1 = srv
        .mcp_tool_call(&neon, &sid, 3, "bridge_review_queue", q_args.clone())
        .await
        .unwrap();
    assert_eq!(q1["count"], 1);
    assert_eq!(q1["items"][0]["id"], pr_id);
    assert_eq!(q1["items"][0]["status"], "in_progress");

    // 2. Approve at draftsha1111 -> disappears from bridge_review_queue.
    let _ = srv
        .mcp_tool_call(
            &neon,
            &sid,
            4,
            "bridge_review_submit",
            json!({
                "item_id": pr_id, "reviewer_model": "gemini-3-pro",
                "head_sha": "draftsha1111", "verdict": "approved", "summary": "LGTM"
            }),
        )
        .await
        .unwrap();

    let q2 = srv
        .mcp_tool_call(&neon, &sid, 5, "bridge_review_queue", q_args.clone())
        .await
        .unwrap();
    assert_eq!(q2["count"], 0);

    // 3. Re-sync with new head_sha draftsha2222 -> reopens and reappears in bridge_review_queue.
    let sync2 = srv
        .mcp_tool_call(
            &neon,
            &sid,
            6,
            "bridge_github_sync",
            json!({"project_slug": "penny"}),
        )
        .await
        .unwrap();
    assert_eq!(sync2["reopened_for_review"], 1);

    let q3 = srv
        .mcp_tool_call(&neon, &sid, 7, "bridge_review_queue", q_args)
        .await
        .unwrap();
    assert_eq!(q3["count"], 1);
    assert_eq!(q3["items"][0]["id"], pr_id);
    assert_eq!(q3["items"][0]["head_sha"], "draftsha2222");
}

fn cross_review_lifecycle_outputs() -> Vec<CommandOutput> {
    let pr1524 = json!({
        "number": 1524,
        "title": "Stale-head PR needing re-review",
        "url": "https://github.com/acme/penny/pull/1524",
        "headRefName": "task/stale-head",
        "headRefOid": "9999ffff8888eeee",
        "isDraft": false,
        "body": "Author: Antigravity (Neon)",
        "statusCheckRollup": [],
        "comments": [],
        "reviews": [{
            "author": {"login": "Zane-"},
            "authorAssociation": "OWNER",
            "body": "CROSS-REVIEW: APPROVED (reviewer: Claude (Opus 5.6), head: 0000111)\n\nEarlier head ok.",
            "state": "APPROVED",
            "submittedAt": "2026-12-26T00:30:00Z"
        }]
    });
    let first_open = CommandOutput {
        status_code: 0,
        stdout: json!([
            {
                "number": 1518,
                "title": "Ready PR approved by Neon",
                "url": "https://github.com/acme/penny/pull/1518",
                "headRefName": "claude/ready-pr",
                "headRefOid": "1111aaaa2222bbbb",
                "isDraft": false,
                "body": "Author: Claude Opus",
                "statusCheckRollup": [{"__typename": "StatusContext", "context": "presubmit/local", "state": "SUCCESS"}],
                "comments": [{
                    "author": {"login": "Zane-"},
                    "authorAssociation": "OWNER",
                    "body": "CROSS-REVIEW: APPROVED @ 1111aaa by Antigravity (Gemini Neon)\n\nLGTM",
                    "createdAt": "2026-12-26T01:00:00Z"
                }],
                "reviews": []
            },
            pr1524.clone()
        ])
        .to_string(),
        stderr: String::new(),
    };
    let second_open = CommandOutput {
        status_code: 0,
        stdout: json!([pr1524]).to_string(),
        stderr: String::new(),
    };
    let second_merged = CommandOutput {
        status_code: 0,
        stdout: json!([{
            "number": 1518,
            "mergedAt": "2026-12-26T02:00:00Z",
            "headRefOid": "1111aaaa2222bbbb"
        }])
        .to_string(),
        stderr: String::new(),
    };
    vec![first_open, second_open, second_merged]
}

#[tokio::test]
async fn github_sync_imports_cross_reviews_for_review_summary_and_marks_merged_prs() {
    let srv = TestServer::spawn(AuthConfig::fail_closed(), cross_review_lifecycle_outputs())
        .await
        .unwrap();
    let (_, zane) = srv.mint_token("zane", AgentRole::Admin).await.unwrap();
    srv.seed_penny_project(&zane).await.unwrap();

    // First sync imports both PRs and both CROSS-REVIEW verdicts (1 exact head, 1 older head).
    let s1 = srv
        .post_expect_json(
            "/api/github/sync",
            Some(&zane),
            json!({"project_slug": "penny"}),
            StatusCode::OK,
        )
        .await
        .unwrap();
    assert_eq!(s1["created"], 2);
    assert_eq!(s1["reviews_imported"], 2);

    let boot1 = srv
        .get_json("/api/bootstrap?project=penny", Some(&zane))
        .await
        .unwrap();
    let items1 = boot1["items"].as_array().unwrap();
    let id1518 = items1.iter().find(|i| i["pr_number"] == 1518).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let id1524 = items1.iter().find(|i| i["pr_number"] == 1524).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let sum1518 = &boot1["review_summaries"][&id1518];
    // An approval synced from GitHub does not count, so the PR still waits for a review in Bridge.
    assert_eq!(sum1518["review_status"], "Waiting for Gemini");
    assert_eq!(sum1518["merge_gate_passed"], false);
    assert_eq!(sum1518["review_marks"]["gemini"]["label"], "Waiting");
    assert_eq!(sum1518["review_marks"]["gemini"]["stale"], false);

    let sum1524 = &boot1["review_summaries"][&id1524];
    assert_eq!(sum1524["review_status"], "New head, review again");
    assert_eq!(sum1524["review_marks"]["claude"]["label"], "Old head");
    assert_eq!(sum1524["review_marks"]["claude"]["stale"], true);

    // Second sync detects #1518 merged -> status transitions to `merged`, synced count reflects it.
    let s2 = srv
        .post_expect_json(
            "/api/github/sync",
            Some(&zane),
            json!({"project_slug": "penny"}),
            StatusCode::OK,
        )
        .await
        .unwrap();
    assert_eq!(s2["merged"], 1);
    assert_eq!(s2["synced"], 1);

    let boot2 = srv
        .get_json("/api/bootstrap?project=penny", Some(&zane))
        .await
        .unwrap();
    let item1518_after = boot2["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["id"] == id1518)
        .unwrap();
    assert_eq!(item1518_after["status"], "merged");

    let queue = srv
        .get_json("/api/review-queue?project=penny", Some(&zane))
        .await
        .unwrap();
    let queue_arr = queue.as_array().unwrap();
    assert!(queue_arr.iter().all(|e| e["id"] != id1518));
    assert!(queue_arr.iter().any(|e| e["id"] == id1524));
}
