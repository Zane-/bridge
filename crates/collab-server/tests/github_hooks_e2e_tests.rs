//! End-to-end integration tests for `GitHubBridgeHooks` via REST and MCP endpoints.

mod common;

use collab_bridges::CommandOutput;
use collab_core::AgentRole;
use collab_server::AuthConfig;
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

    srv.seed_penny_project(&opus).await.unwrap();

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
