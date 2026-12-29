//! Review findings go from open to fixed or dismissed over REST and MCP, and the open count
//! reaches the merge card.

#![allow(clippy::unwrap_used)]

mod common;

use bridge_core::AgentRole;
use bridge_server::AuthConfig;
use reqwest::StatusCode;
use serde_json::{Value, json};

use crate::common::TestServer;

const SHA: &str = "11111111aaaaaaaa";

async fn open_count(srv: &TestServer, token: &str, item: &str) -> Value {
    let boot = srv
        .get_json("/api/bootstrap?project=penny", Some(token))
        .await
        .unwrap();
    boot["review_summaries"][item]["open_findings"].clone()
}

#[tokio::test]
async fn findings_are_tracked_over_rest_and_mcp_and_counted_on_the_merge_card() {
    let srv = TestServer::spawn(AuthConfig::fail_closed(), vec![])
        .await
        .unwrap();
    let (_, opus) = srv.mint_token("opus-mac", AgentRole::Agent).await.unwrap();
    let (_, neon) = srv.mint_token("neon-mac", AgentRole::Agent).await.unwrap();
    let (_, viewer) = srv.mint_token("eyes", AgentRole::ReadOnly).await.unwrap();
    srv.seed_penny_project_as_admin().await.unwrap();
    let pr = srv
        .post_expect_json(
            "/api/items",
            Some(&opus),
            json!({
                "project_slug": "penny", "title": "Guard fills", "kind": "pr",
                "status": "in_review", "author_model": "claude-opus-5-6",
                "pr_number": 7, "head_sha": SHA, "checks_status": "passing"
            }),
            StatusCode::CREATED,
        )
        .await
        .unwrap();
    let item = pr["id"].as_str().unwrap();
    let finding =
        |summary: &str| json!({ "severity": "high", "file_line": "a.rs:1", "summary": summary });
    let submitted = srv
        .post_expect_json(
            &format!("/api/items/{item}/reviews"),
            Some(&neon),
            json!({
                "reviewer_model": "gemini-3-pro", "head_sha": SHA,
                "verdict": "approved", "summary": "Fine, with nits",
                "findings": [finding("one"), finding("two")]
            }),
            StatusCode::CREATED,
        )
        .await
        .unwrap();
    let review = submitted["review"]["id"].as_str().unwrap();
    assert_eq!(open_count(&srv, &opus, item).await, 2);

    let path = |index: &str| format!("/api/items/{item}/reviews/{review}/findings/{index}");
    let fixed = json!({ "state": "fixed", "note": "abc1234" });
    for (token, index, body, expected) in [
        (&viewer, "0", fixed.clone(), StatusCode::FORBIDDEN),
        (
            &opus,
            "0",
            json!({ "state": "dismissed" }),
            StatusCode::BAD_REQUEST,
        ),
        (&opus, "9", fixed.clone(), StatusCode::NOT_FOUND),
        (&opus, "0", fixed, StatusCode::OK),
    ] {
        let status = srv
            .patch_status(&path(index), Some(token), body.clone())
            .await
            .unwrap();
        assert_eq!(status, expected, "finding {index} {body}");
    }
    assert_eq!(open_count(&srv, &opus, item).await, 1);

    // The agent sees who marked it, and marks the other one itself.
    let sid = srv.mcp_initialize(&opus).await.unwrap();
    let got = srv
        .mcp_tool_call(
            &opus,
            &sid,
            2,
            "bridge_item_get",
            json!({ "item_id": item }),
        )
        .await
        .unwrap();
    let update = &got["reviews"][0]["finding_updates"][0];
    assert_eq!(
        (&update["index"], &update["state"], &update["updated_by"]),
        (&json!(0), &json!("fixed"), &json!("opus-mac"))
    );
    let dismissed = srv
        .mcp_tool_call(
            &opus,
            &sid,
            3,
            "bridge_finding_update",
            json!({
                "item_id": item, "review_id": review, "finding_index": 1,
                "state": "dismissed", "note": "Not reachable"
            }),
        )
        .await
        .unwrap();
    assert_eq!(dismissed["open_findings"], 0);
    assert_eq!(open_count(&srv, &opus, item).await, 0);
}
