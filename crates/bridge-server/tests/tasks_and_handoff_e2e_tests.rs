//! End-to-end HTTP + MCP tests for Step 3: first-class SQLite tasks and budgeted portable handoffs.

#![allow(clippy::expect_used, clippy::unwrap_used)]

mod common;

use anyhow::Result;
use bridge_core::AgentRole;
use bridge_server::AuthConfig;
use reqwest::StatusCode;
use serde_json::{Value, json};

use crate::common::TestServer;

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn first_class_sqlite_tasks_hierarchy_blockers_ac_readonly_and_pr_merge_guard() -> Result<()>
{
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    let (_, zane_tok) = server.mint_token("zane", AgentRole::Admin).await?;
    let (_, neon_tok) = server.mint_token("neon-mac", AgentRole::Agent).await?;

    // 1. Create a top-level native SQLite task with proof-linked acceptance criteria.
    let parent = server
        .post_expect_json(
            "/api/items",
            Some(&zane_tok),
            json!({
                "project_slug": "bridge",
                "title": "Ship Step 3 native tasks",
                "kind": "task",
                "priority": "P1",
                "description": "First-class SQLite task tracking with AC checklists.",
                "acceptance_criteria": [
                    { "text": "1-level hierarchy enforced", "done": false },
                    { "text": "Handoff preserves provenance", "done": true, "proof": "commit b3906f9" }
                ]
            }),
            StatusCode::CREATED,
        )
        .await?;
    let parent_id = parent["id"].as_str().unwrap().to_string();
    assert_eq!(parent["external_readonly"], false);
    assert_eq!(parent["acceptance_criteria"].as_array().unwrap().len(), 2);
    assert!(
        parent["acceptance_criteria"][0]["id"]
            .as_str()
            .unwrap()
            .starts_with("ac-")
    );

    // 2. Create a subtask (1 level allowed).
    let child = server
        .post_expect_json(
            "/api/items",
            Some(&zane_tok),
            json!({
                "project_slug": "bridge",
                "title": "Add Copy Handoff button",
                "kind": "task",
                "priority": "P2",
                "parent_id": parent_id
            }),
            StatusCode::CREATED,
        )
        .await?;
    let child_id = child["id"].as_str().unwrap().to_string();
    assert_eq!(child["parent_id"], parent_id);

    // Grandchild MUST be rejected (strictly 1-level hierarchy).
    assert_eq!(
        server
            .post_status(
                "/api/items",
                Some(&zane_tok),
                json!({
                    "project_slug": "bridge",
                    "title": "Invalid grandchild",
                    "kind": "task",
                    "parent_id": child_id
                })
            )
            .await?,
        StatusCode::BAD_REQUEST
    );

    // 3. Blocker cycle detection: child -> blocker_a -> blocker_b -> child rejected.
    let blocker_a = server
        .post_expect_json(
            "/api/items",
            Some(&zane_tok),
            json!({
                "project_slug": "bridge",
                "title": "Blocker A",
                "kind": "task",
                "blocked_by": [child_id]
            }),
            StatusCode::CREATED,
        )
        .await?;
    let blocker_a_id = blocker_a["id"].as_str().unwrap().to_string();

    // Updating child to be blocked_by blocker_a creates a cycle -> 400 Bad Request.
    let cycle_resp = server
        .client
        .patch(server.url(&format!("/api/items/{child_id}")))
        .bearer_auth(&zane_tok)
        .json(&json!({ "blocked_by": [blocker_a_id] }))
        .send()
        .await?;
    assert_eq!(cycle_resp.status(), StatusCode::BAD_REQUEST);

    // Existing parent that has subtasks CANNOT be demoted under blocker_a -> 400 Bad Request.
    let demote_resp = server
        .client
        .patch(server.url(&format!("/api/items/{parent_id}")))
        .bearer_auth(&zane_tok)
        .json(&json!({ "parent_id": blocker_a_id }))
        .send()
        .await?;
    assert_eq!(demote_resp.status(), StatusCode::BAD_REQUEST);

    // 4. Mirrored `external_readonly` task rejects edits via REST and MCP (`409 Conflict`).
    let mirrored = server
        .post_expect_json(
            "/api/items",
            Some(&zane_tok),
            json!({
                "project_slug": "penny",
                "external_id": "P8.89",
                "title": "Deposits and withdrawals",
                "kind": "task",
                "external_readonly": true
            }),
            StatusCode::CREATED,
        )
        .await?;
    let mirrored_id = mirrored["id"].as_str().unwrap().to_string();
    let ro_edit = server
        .client
        .patch(server.url(&format!("/api/items/{mirrored_id}")))
        .bearer_auth(&zane_tok)
        .json(&json!({ "title": "Attempted mutation" }))
        .send()
        .await?;
    assert_eq!(ro_edit.status(), StatusCode::CONFLICT);

    // 5. Server-derived PR merge status cannot be spoofed via REST (even with from_github_sync in JSON!).
    let pr_item = server
        .post_expect_json(
            "/api/items",
            Some(&neon_tok),
            json!({
                "project_slug": "bridge",
                "title": "PR #42: Handoff builder",
                "kind": "pr",
                "pr_number": 42,
                "status": "in_review"
            }),
            StatusCode::CREATED,
        )
        .await?;
    let pr_id = pr_item["id"].as_str().unwrap().to_string();
    let forge_merge = server
        .client
        .patch(server.url(&format!("/api/items/{pr_id}")))
        .bearer_auth(&zane_tok)
        .json(&json!({ "status": "merged", "from_github_sync": true }))
        .send()
        .await?;
    assert_eq!(forge_merge.status(), StatusCode::BAD_REQUEST);

    // 6. MCP `bridge_item_update` lets agents update AC checklists on native tasks cleanly.
    let sid = server.mcp_initialize(&neon_tok).await?;
    let updated_via_mcp = server
        .mcp_tool_call(
            &neon_tok,
            &sid,
            10,
            "bridge_item_update",
            json!({
                "item_id": parent_id,
                "status": "in_progress",
                "acceptance_criteria": [
                    { "id": "ac-1", "text": "1-level hierarchy enforced", "done": true, "proof": "tasks_and_handoff_e2e_tests" },
                    { "id": "ac-2", "text": "Handoff preserves provenance", "done": true, "proof": "commit b3906f9" }
                ]
            }),
        )
        .await?;
    assert_eq!(updated_via_mcp["status"], "in_progress");
    assert_eq!(updated_via_mcp["acceptance_criteria"][0]["done"], true);

    Ok(())
}

#[tokio::test]
async fn portable_handoff_rest_and_mcp_preserve_provenance_and_budget() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    let (_, zane_tok) = server.mint_token("zane", AgentRole::Admin).await?;
    let (_, neon_tok) = server.mint_token("neon-mac", AgentRole::Agent).await?;

    let item = server
        .post_expect_json(
            "/api/items",
            Some(&zane_tok),
            json!({
                "project_slug": "bridge",
                "title": "Implement budgeted handoffs",
                "kind": "task",
                "priority": "P1",
                "description": "Export portable markdown with strict provenance.",
                "acceptance_criteria": [
                    { "text": "Every quoted message carries seq, author, role, source, timestamp", "done": true, "proof": "bridge-core/src/handoff.rs" }
                ]
            }),
            StatusCode::CREATED,
        )
        .await?;
    let item_id = item["id"].as_str().unwrap().to_string();

    // Post enough item-scoped messages to trigger budget compaction.
    for idx in 1..=10 {
        let tok = if idx % 2 == 0 { &zane_tok } else { &neon_tok };
        server
            .post_expect_json(
                "/api/messages",
                Some(tok),
                json!({
                    "project_slug": "bridge",
                    "channel": format!("item:{item_id}"),
                    "body": format!("Discussion turn {idx}: {}", "context ".repeat(28))
                }),
                StatusCode::CREATED,
            )
            .await?;
    }

    // REST GET /api/handoff respects max_chars, includes AC checklist + provenance + explicit summary marker.
    let handoff: Value = server
        .get_json(
            &format!("/api/handoff?item_id={item_id}&max_chars=2000"),
            Some(&zane_tok),
        )
        .await?;
    let md = handoff["markdown"].as_str().unwrap();
    assert!(handoff["actual_chars"].as_u64().unwrap() <= 2000);
    assert_eq!(handoff["total_messages"], 10);
    assert!(handoff["omitted_messages"].as_u64().unwrap() > 0);
    assert!(handoff["included_messages"].as_u64().unwrap() > 0);
    assert!(md.contains("[AUTO-SUMMARY — NOT VERBATIM]"));
    assert!(md.contains("Acceptance Criteria (1/1)"));
    assert!(md.contains("bridge-core/src/handoff.rs"));
    assert!(md.contains("author=zane (admin) | source=web"));
    assert!(md.contains("Discussion turn 10"));

    // MCP `bridge_handoff` returns the exact same contract.
    let sid = server.mcp_initialize(&neon_tok).await?;
    let mcp_handoff = server
        .mcp_tool_call(
            &neon_tok,
            &sid,
            11,
            "bridge_handoff",
            json!({ "item_id": item_id, "max_chars": 2000 }),
        )
        .await?;
    assert!(mcp_handoff["actual_chars"].as_u64().unwrap() <= 2000);
    assert!(
        mcp_handoff["markdown"]
            .as_str()
            .unwrap()
            .contains("[AUTO-SUMMARY — NOT VERBATIM]")
    );

    Ok(())
}

#[tokio::test]
async fn html_mockup_attachment_upload_and_non_executable_download_headers() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    let (_, neon_tok) = server.mint_token("neon-mac", AgentRole::Agent).await?;

    let sid = server.mcp_initialize(&neon_tok).await?;
    let uploaded = server
        .mcp_tool_call(
            &neon_tok,
            &sid,
            20,
            "bridge_attachment_upload",
            json!({
                "project_slug": "bridge",
                "filename": "card-mockup.html",
                "text_content": "<!doctype html><html><body><h1>Mockup</h1><script>document.title='ok'</script></body></html>"
            }),
        )
        .await?;

    let att_url = uploaded["attachment"]["url"].as_str().unwrap().to_string();
    assert_eq!(uploaded["attachment"]["content_type"], "text/html");
    assert_eq!(uploaded["attachment"]["is_image"], false);
    assert_eq!(
        uploaded["markdown"],
        format!("[card-mockup.html]({att_url})")
    );

    // Direct GET of an HTML attachment MUST NEVER serve executable text/html on the Bridge origin!
    let resp = server
        .client
        .get(server.url(&att_url))
        .bearer_auth(&neon_tok)
        .send()
        .await?;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("text/plain; charset=utf-8")
    );
    assert_eq!(
        resp.headers()
            .get(reqwest::header::X_CONTENT_TYPE_OPTIONS)
            .and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );
    assert_eq!(
        resp.headers()
            .get(reqwest::header::CONTENT_SECURITY_POLICY)
            .and_then(|v| v.to_str().ok()),
        Some("sandbox; default-src 'none'")
    );
    assert!(
        resp.headers()
            .get(reqwest::header::CONTENT_DISPOSITION)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .starts_with("attachment;")
    );
    let raw_body = resp.text().await?;
    assert!(raw_body.contains("<h1>Mockup</h1>"));

    Ok(())
}
