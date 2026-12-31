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

#[tokio::test]
async fn mcp_agents_can_list_files_and_read_text_and_image_attachments() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    server
        .store
        .upsert_project(serde_json::from_value(
            json!({ "slug": "bridge", "name": "Bridge" }),
        )?)
        .await?;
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
                "filename": "diligence-dossier.html",
                "text_content": "<!doctype html><html><body><h1>Diligence Dossier</h1><p>Front gate notes</p></body></html>"
            }),
        )
        .await?;
    let att_url = uploaded["attachment"]["url"].as_str().unwrap().to_string();

    let listed = server
        .mcp_tool_call(
            &neon_tok,
            &sid,
            21,
            "bridge_file_list",
            json!({ "project_slug": "bridge", "kind": "mockup" }),
        )
        .await?;
    assert_eq!(listed["files"][0]["filename"], "diligence-dossier.html");

    let page1 = server
        .mcp_tool_call(
            &neon_tok,
            &sid,
            22,
            "bridge_attachment_read",
            json!({ "attachment_id": att_url, "offset_chars": 0, "max_chars": 28 }),
        )
        .await?;
    assert_eq!(
        (
            &page1["encoding"],
            &page1["truncated"],
            &page1["returned_chars"]
        ),
        (&json!("utf-8"), &json!(true), &json!(28))
    );
    let page2 = server
        .mcp_tool_call(
            &neon_tok,
            &sid,
            23,
            "bridge_attachment_read",
            json!({ "attachment_id": uploaded["attachment"]["id"], "offset_chars": page1["next_offset_chars"] }),
        )
        .await?;
    assert_eq!(page2["truncated"], false);
    let combined = format!(
        "{}{}",
        page1["content"].as_str().unwrap(),
        page2["content"].as_str().unwrap()
    );
    assert!(combined.contains("<h1>Diligence Dossier</h1>"));
    Ok(())
}

#[tokio::test]
async fn mcp_attachment_read_returns_native_image_block() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    let (_, neon_tok) = server.mint_token("neon-mac", AgentRole::Agent).await?;
    let sid = server.mcp_initialize(&neon_tok).await?;

    let tiny_png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";
    let img_upload = server
        .mcp_tool_call(
            &neon_tok,
            &sid,
            24,
            "bridge_attachment_upload",
            json!({
                "project_slug": "bridge",
                "filename": "shot.png",
                "content_type": "image/png",
                "data_base64": tiny_png,
            }),
        )
        .await?;
    let img_id = img_upload["attachment"]["id"].as_str().unwrap();
    let img_resp = server
        .mcp_raw(
            Some(&neon_tok),
            Some(&sid),
            json!({
                "jsonrpc": "2.0",
                "id": 25,
                "method": "tools/call",
                "params": {
                    "name": "bridge_attachment_read",
                    "arguments": { "attachment_id": img_id }
                }
            }),
        )
        .await?;
    assert_eq!(img_resp.status(), StatusCode::OK);
    let img_rpc: Value = img_resp.json().await?;
    let blocks = img_rpc["result"]["content"].as_array().expect("blocks");
    assert_eq!(blocks.len(), 2);
    assert_eq!(blocks[0]["type"], "text");
    assert_eq!(blocks[1]["type"], "image");
    assert_eq!(blocks[1]["mimeType"], "image/png");
    assert_eq!(blocks[1]["data"], tiny_png);
    Ok(())
}

#[tokio::test]
async fn mcp_attachment_read_supports_binary_chunking() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    let (_, neon_tok) = server.mint_token("neon-mac", AgentRole::Agent).await?;
    let sid = server.mcp_initialize(&neon_tok).await?;

    // Upload a binary PDF payload (10 bytes: "%PDF-1.7\n%").
    let uploaded = server
        .mcp_tool_call(
            &neon_tok,
            &sid,
            30,
            "bridge_attachment_upload",
            json!({
                "project_slug": "bridge",
                "filename": "Sample Book.pdf",
                "content_type": "application/pdf",
                "data_base64": "JVBERi0xLjcKJQ==",
            }),
        )
        .await?;
    let att_id = uploaded["attachment"]["id"].as_str().unwrap().to_string();

    let chunk1 = server
        .mcp_tool_call(
            &neon_tok,
            &sid,
            31,
            "bridge_attachment_read",
            json!({
                "attachment_id": att_id,
                "include_base64": true,
                "offset_bytes": 0,
                "max_bytes": 4,
            }),
        )
        .await?;
    assert_eq!(chunk1["encoding"], "base64");
    assert_eq!(chunk1["returned_bytes"], 4);
    assert_eq!(chunk1["total_bytes"], 10);
    assert_eq!(chunk1["truncated"], true);
    assert_eq!(chunk1["next_offset_bytes"], 4);

    let chunk2 = server
        .mcp_tool_call(
            &neon_tok,
            &sid,
            32,
            "bridge_attachment_read",
            json!({
                "attachment_id": att_id,
                "include_base64": true,
                "offset_bytes": 4,
                "max_bytes": 16,
            }),
        )
        .await?;
    assert_eq!(chunk2["returned_bytes"], 6);
    assert_eq!(chunk2["truncated"], false);
    Ok(())
}

async fn call_dispatched_stage_read(
    server: &TestServer,
    token: &str,
    sid: &str,
    profile: &str,
    run_id: Option<&str>,
    attachment_ref: &str,
    rpc_id: u64,
) -> Result<Value> {
    let mut req = server
        .client
        .post(format!("{}/mcp", server.base_url))
        .bearer_auth(token)
        .header("mcp-session-id", sid)
        .header("accept", "application/json, text/event-stream")
        .header(bridge_core::DISPATCHED_SESSION_HEADER, "1")
        .header(bridge_core::DISPATCHED_PROFILE_HEADER, profile);
    if let Some(id) = run_id {
        req = req.header(bridge_core::DISPATCHED_RUN_HEADER, id);
    }
    let resp = req
        .json(&json!({
            "jsonrpc": "2.0",
            "id": rpc_id,
            "method": "tools/call",
            "params": {
                "name": "bridge_attachment_read",
                "arguments": {
                    "attachment_id": attachment_ref,
                    "stage_to_workspace": true
                }
            }
        }))
        .send()
        .await?;
    assert_eq!(resp.status(), StatusCode::OK);
    Ok(resp.json().await?)
}

#[tokio::test]
async fn mcp_attachment_read_stages_to_worktree_edit_workspace() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    let (_, neon_tok) = server.mint_token("neon-mac", AgentRole::Agent).await?;
    let sid = server.mcp_initialize(&neon_tok).await?;

    let uploaded = server
        .mcp_tool_call(
            &neon_tok,
            &sid,
            33,
            "bridge_attachment_upload",
            json!({
                "project_slug": "bridge",
                "filename": "Sample Book.pdf",
                "content_type": "application/pdf",
                "data_base64": "JVBERi0xLjcKJQ==",
            }),
        )
        .await?;
    let att_id = uploaded["attachment"]["id"].as_str().unwrap().to_string();

    let wt_dir = std::env::temp_dir().join(format!("bridge-stage-wt-{att_id}"));
    std::fs::create_dir_all(&wt_dir)?;
    let claimed = server
        .store
        .claim_dispatch(bridge_core::ClaimDispatch {
            agent_id: "neon-mac".to_string(),
            project_slug: "bridge".to_string(),
            scope_key: "channel:general".to_string(),
            reply_channel: "general".to_string(),
            runtime: "agy".to_string(),
            cwd: wt_dir.to_string_lossy().to_string(),
            worktree_branch: Some("bridge/neon-mac/stage-test".to_string()),
            permission_profile: bridge_core::PermissionProfile::WorktreeEdit,
            preassigned_session_id: None,
            trigger_seq: 1,
            trigger_source: bridge_core::MessageSource::Web,
            trigger_author_id: "zane".to_string(),
            trigger_author_role: Some(AgentRole::Admin),
            coalesced_seqs: Vec::new(),
            worker_id: "worker-test".to_string(),
            force_rotate: false,
            streams_events: false,
        })
        .await?;
    assert!(claimed.claimed);
    let run_id = claimed.run.expect("run").id;

    let stage_rpc = call_dispatched_stage_read(
        &server,
        &neon_tok,
        &sid,
        "worktree_edit",
        Some(&run_id),
        &format!("/api/attachments/{att_id}"),
        34,
    )
    .await?;
    assert_eq!(
        stage_rpc["result"]["isError"], false,
        "stage_rpc={stage_rpc}"
    );
    let stage_text = stage_rpc["result"]["content"][0]["text"].as_str().unwrap();
    let stage_payload: Value = serde_json::from_str(stage_text)?;
    assert_eq!(stage_payload["encoding"], "staged");
    let staged_path = std::path::PathBuf::from(stage_payload["staged_path"].as_str().unwrap());
    assert!(staged_path.starts_with(wt_dir.join(".bridge-attachments")));
    assert_eq!(std::fs::read(&staged_path)?, b"%PDF-1.7\n%");
    assert_eq!(
        std::fs::read_to_string(wt_dir.join(".bridge-attachments/.gitignore"))?,
        "*\n"
    );

    // Also works when static MCP configs omit X-Bridge-Dispatched-Run (resolved by active run).
    let no_run_header_rpc =
        call_dispatched_stage_read(&server, &neon_tok, &sid, "worktree_edit", None, &att_id, 35)
            .await?;
    assert_eq!(
        no_run_header_rpc["result"]["isError"], false,
        "no_run_header_rpc={no_run_header_rpc}"
    );

    let ro_rpc = call_dispatched_stage_read(
        &server,
        &neon_tok,
        &sid,
        "read_review_reply",
        Some(&run_id),
        &att_id,
        36,
    )
    .await?;
    assert_eq!(ro_rpc["result"]["isError"], true);

    let _ = std::fs::remove_dir_all(&wt_dir);
    Ok(())
}

#[tokio::test]
async fn send_message_to_adds_mentions_posts_wakeup_and_excludes_from_search() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    let (_, zane_tok) = server.mint_token("zane", AgentRole::Admin).await?;
    let (_, neon_tok) = server.mint_token("neon-mac", AgentRole::Agent).await?;

    // Register neon-mac with display name "Neon" so alias resolution works ("neon" -> "neon-mac").
    server
        .post_json(
            "/api/agents",
            Some(&neon_tok),
            json!({ "agent_id": "neon-mac", "display_name": "Neon", "model": "gemini-neon" }),
        )
        .await?;

    // Post a message with no mentions (the exact "forgot @neon" scenario).
    let posted_resp = server
        .post_json(
            "/api/messages",
            Some(&zane_tok),
            json!({
                "project_slug": "bridge",
                "channel": "general",
                "body": "Can you check the architecture question? cc @bystander",
            }),
        )
        .await?;
    assert_eq!(posted_resp.status(), StatusCode::CREATED);
    let posted: Value = posted_resp.json().await?;
    let orig_seq = posted["seq"].as_i64().unwrap();
    assert_eq!(posted["mentions"], json!(["bystander"]));

    // Spoofing reserved sendto: external_ref via POST /api/messages is rejected.
    let spoof_status = server
        .client
        .post(server.url("/api/messages"))
        .bearer_auth(&zane_tok)
        .json(&json!({
            "project_slug": "bridge",
            "channel": "general",
            "body": "spoof",
            "external_ref": "sendto:1:fake",
        }))
        .send()
        .await?
        .status();
    assert_eq!(spoof_status, StatusCode::BAD_REQUEST);

    // Send original message to ["neon", "opus-mac"] after the fact.
    let sent_resp = server
        .post_json(
            &format!("/api/messages/{orig_seq}/send-to"),
            Some(&zane_tok),
            json!({ "targets": ["@neon", "opus-mac"] }),
        )
        .await?;
    assert_eq!(sent_resp.status(), StatusCode::OK);
    let sent: Value = sent_resp.json().await?;
    assert_eq!(sent["targets"], json!(["neon-mac", "opus-mac"]));
    assert_eq!(sent["message"]["seq"], orig_seq);
    assert_eq!(
        sent["message"]["mentions"],
        json!(["bystander", "neon-mac", "opus-mac"])
    );
    let wakeup_seq = sent["wakeup_seq"].as_i64().unwrap();
    assert!(wakeup_seq > orig_seq);

    // Verify the durable wakeup row exists with reserved sendto: prefix and carries original text.
    let msgs = server
        .get_json(
            "/api/messages?project=bridge&channel=general",
            Some(&zane_tok),
        )
        .await?;
    let wakeup_row = msgs
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["seq"].as_i64() == Some(wakeup_seq))
        .expect("wakeup row");
    assert!(
        wakeup_row["external_ref"]
            .as_str()
            .unwrap()
            .starts_with("sendto:")
    );
    assert_eq!(wakeup_row["mentions"], json!(["neon-mac", "opus-mac"]));
    assert!(
        wakeup_row["body"]
            .as_str()
            .unwrap()
            .contains("Can you check the architecture question?")
    );

    // Chat search must return only the original message, never the synthetic sendto: wakeup row.
    let search = server
        .get_json("/api/search?project=bridge&q=architecture", Some(&zane_tok))
        .await?;
    let hits = search["hits"].as_array().expect("search hits");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0]["seq"].as_i64(), Some(orig_seq));
    Ok(())
}

const TINY_PNG: &[u8] = &[
    0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, b'I', b'H', b'D', b'R',
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53,
    0xde, 0x00, 0x00, 0x00, 0x0c, b'I', b'D', b'A', b'T', 0x08, 0xd7, 0x63, 0xf8, 0xcf, 0xc0, 0x00,
    0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xdd, 0x8d, 0xb0, 0x00, 0x00, 0x00, 0x00, b'I', b'E', b'N',
    b'D', 0xae, 0x42, 0x60, 0x82,
];

struct DispatchedMcpCtx<'a> {
    server: &'a TestServer,
    token: &'a str,
    sid: &'a str,
}

impl DispatchedMcpCtx<'_> {
    async fn call(
        &self,
        profile: &str,
        run_id: Option<&str>,
        tool_name: &str,
        arguments: Value,
        rpc_id: u64,
    ) -> Result<Value> {
        let mut req = self
            .server
            .client
            .post(format!("{}/mcp", self.server.base_url))
            .bearer_auth(self.token)
            .header("mcp-session-id", self.sid)
            .header("accept", "application/json, text/event-stream")
            .header(bridge_core::DISPATCHED_SESSION_HEADER, "1")
            .header(bridge_core::DISPATCHED_PROFILE_HEADER, profile);
        if let Some(id) = run_id {
            req = req.header(bridge_core::DISPATCHED_RUN_HEADER, id);
        }
        let resp = req
            .json(&json!({
                "jsonrpc": "2.0",
                "id": rpc_id,
                "method": "tools/call",
                "params": { "name": tool_name, "arguments": arguments }
            }))
            .send()
            .await?;
        assert_eq!(resp.status(), StatusCode::OK);
        Ok(resp.json().await?)
    }
}

async fn setup_neon_worktree_session(
    server: &TestServer,
    wt_dir: &std::path::Path,
) -> Result<(String, String, String)> {
    server
        .store
        .upsert_project(bridge_core::UpsertProject {
            slug: "bridge".to_string(),
            name: "Bridge".to_string(),
            repo: None,
            default_branch: Some("main".to_string()),
            goal: None,
            codepaths: None,
            conventions: None,
            discord_channel_id: None,
            discord_webhook_url: None,
        })
        .await?;
    let (_, neon_tok) = server.mint_token("neon-mac", AgentRole::Agent).await?;
    let sid = server.mcp_initialize(&neon_tok).await?;
    server
        .store
        .register_agent(bridge_core::RegisterAgent {
            agent_id: "neon-mac".to_string(),
            display_name: "Neon".to_string(),
            model: "gemini-neon".to_string(),
            environment: "mac".to_string(),
            capabilities: vec!["rust".to_string()],
            avatar_url: None,
        })
        .await?;
    let claimed = server
        .store
        .claim_dispatch(bridge_core::ClaimDispatch {
            agent_id: "neon-mac".to_string(),
            project_slug: "bridge".to_string(),
            scope_key: "channel:general".to_string(),
            reply_channel: "general".to_string(),
            runtime: "agy".to_string(),
            cwd: wt_dir.to_string_lossy().to_string(),
            worktree_branch: Some("bridge/neon-mac/icon-test".to_string()),
            permission_profile: bridge_core::PermissionProfile::WorktreeEdit,
            preassigned_session_id: None,
            trigger_seq: 1,
            trigger_source: bridge_core::MessageSource::Web,
            trigger_author_id: "zane".to_string(),
            trigger_author_role: Some(AgentRole::Admin),
            coalesced_seqs: Vec::new(),
            worker_id: "worker-test".to_string(),
            force_rotate: false,
            streams_events: false,
        })
        .await?;
    assert!(claimed.claimed);
    Ok((neon_tok, sid, claimed.run.expect("run").id))
}

#[tokio::test]
async fn mcp_file_path_uploads_attachment_icon_and_avatar() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    let wt_dir = std::env::temp_dir().join(format!("bridge-file-upload-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(wt_dir.join("assets"))?;
    let icon_path = wt_dir.join("assets/app-icon.png");
    std::fs::write(&icon_path, TINY_PNG)?;
    let (neon_tok, sid, run_id) = setup_neon_worktree_session(&server, &wt_dir).await?;
    let ctx = DispatchedMcpCtx {
        server: &server,
        token: &neon_tok,
        sid: &sid,
    };

    // 1. bridge_attachment_upload with relative file_path infers filename when omitted.
    let up_rpc = ctx
        .call(
            "worktree_edit",
            Some(&run_id),
            "bridge_attachment_upload",
            json!({ "project_slug": "bridge", "file_path": "assets/app-icon.png" }),
            40,
        )
        .await?;
    assert_eq!(up_rpc["result"]["isError"], false, "up_rpc={up_rpc}");
    let up_payload: Value =
        serde_json::from_str(up_rpc["result"]["content"][0]["text"].as_str().unwrap())?;
    assert_eq!(up_payload["attachment"]["filename"], "app-icon.png");
    let stored_att = server
        .store
        .get_attachment(up_payload["attachment"]["id"].as_str().unwrap())
        .await?;
    assert_eq!(stored_att.data, TINY_PNG);

    // 2. bridge_project_icon_set with relative file_path stores project icon directly.
    let icon_rpc = ctx
        .call(
            "worktree_edit",
            Some(&run_id),
            "bridge_project_icon_set",
            json!({ "project_slug": "bridge", "file_path": "assets/app-icon.png" }),
            41,
        )
        .await?;
    assert_eq!(icon_rpc["result"]["isError"], false, "icon_rpc={icon_rpc}");
    assert_eq!(
        server
            .store
            .get_project_icon("bridge")
            .await?
            .expect("project icon stored")
            .data,
        TINY_PNG
    );

    // 3. bridge_agent_avatar_set with absolute file_path inside worktree stores avatar.
    let av_rpc = ctx
        .call(
            "worktree_edit",
            Some(&run_id),
            "bridge_agent_avatar_set",
            json!({ "file_path": icon_path.to_string_lossy() }),
            42,
        )
        .await?;
    assert_eq!(av_rpc["result"]["isError"], false, "av_rpc={av_rpc}");
    assert_eq!(
        server
            .store
            .get_agent_avatar("neon-mac")
            .await?
            .expect("agent avatar stored")
            .data,
        TINY_PNG
    );

    let _ = std::fs::remove_dir_all(&wt_dir);
    Ok(())
}

#[tokio::test]
async fn mcp_file_path_enforces_security_boundaries() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    let wt_dir = std::env::temp_dir().join(format!("bridge-file-sec-{}", uuid::Uuid::new_v4()));
    let outside_dir =
        std::env::temp_dir().join(format!("bridge-file-outside-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(wt_dir.join("assets"))?;
    std::fs::create_dir_all(&outside_dir)?;
    std::fs::write(wt_dir.join("assets/app-icon.png"), TINY_PNG)?;
    std::fs::write(wt_dir.join(".env"), b"SECRET=1")?;
    let outside_path = outside_dir.join("leak.png");
    std::fs::write(&outside_path, TINY_PNG)?;

    let (neon_tok, sid, run_id) = setup_neon_worktree_session(&server, &wt_dir).await?;
    let ctx = DispatchedMcpCtx {
        server: &server,
        token: &neon_tok,
        sid: &sid,
    };

    let ro_rpc = ctx
        .call(
            "read_review_reply",
            Some(&run_id),
            "bridge_attachment_upload",
            json!({ "project_slug": "bridge", "file_path": "assets/app-icon.png" }),
            43,
        )
        .await?;
    assert_eq!(ro_rpc["result"]["isError"], true);

    let secret_rpc = ctx
        .call(
            "worktree_edit",
            Some(&run_id),
            "bridge_attachment_upload",
            json!({ "project_slug": "bridge", "file_path": ".env" }),
            44,
        )
        .await?;
    assert_eq!(secret_rpc["result"]["isError"], true);

    let outside_rpc = ctx
        .call(
            "worktree_edit",
            Some(&run_id),
            "bridge_project_icon_set",
            json!({ "project_slug": "bridge", "file_path": outside_path.to_string_lossy() }),
            45,
        )
        .await?;
    assert_eq!(outside_rpc["result"]["isError"], true);

    let conflict_rpc = ctx
        .call(
            "worktree_edit",
            Some(&run_id),
            "bridge_project_icon_set",
            json!({
                "project_slug": "bridge",
                "file_path": "assets/app-icon.png",
                "icon_base64": "AAAA",
            }),
            46,
        )
        .await?;
    assert_eq!(conflict_rpc["result"]["isError"], true);

    let _ = std::fs::remove_dir_all(&wt_dir);
    let _ = std::fs::remove_dir_all(&outside_dir);
    Ok(())
}
