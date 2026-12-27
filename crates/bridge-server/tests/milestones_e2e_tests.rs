//! End-to-end tests for roadmap milestones: REST CRUD, item scheduling, server-computed rollups,
//! bootstrap hydration, MCP tools, and SSE events.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::too_many_lines)]

mod common;

use std::time::Duration;

use anyhow::Result;
use bridge_core::AgentRole;
use bridge_server::AuthConfig;
use reqwest::StatusCode;
use serde_json::{Value, json};

use crate::common::TestServer;

async fn create_item(server: &TestServer, tok: &str, title: &str, extra: Value) -> Result<String> {
    let mut body = json!({ "project_slug": "penny", "title": title, "kind": "task" });
    if let (Some(obj), Some(more)) = (body.as_object_mut(), extra.as_object()) {
        obj.extend(more.clone());
    }
    let item = server
        .post_expect_json("/api/items", Some(tok), body, StatusCode::CREATED)
        .await?;
    Ok(item["id"].as_str().unwrap().to_string())
}

#[tokio::test]
async fn milestones_crud_scheduling_rollups_and_bootstrap() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    let (_, zane) = server.mint_token("zane", AgentRole::Admin).await?;
    let (_, neon) = server.mint_token("neon-mac", AgentRole::Agent).await?;
    let (_, viewer) = server.mint_token("viewer", AgentRole::ReadOnly).await?;
    server.seed_penny_project(&zane).await?;

    // Unknown project -> 404; read-only callers cannot create; bad dates rejected.
    let status = server
        .post_status(
            "/api/projects/nope/milestones",
            Some(&neon),
            json!({ "title": "x" }),
        )
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let status = server
        .post_status(
            "/api/projects/penny/milestones",
            Some(&viewer),
            json!({ "title": "x" }),
        )
        .await?;
    assert_eq!(status, StatusCode::FORBIDDEN);
    for bad in ["2026-02-30", "2026-1-05", "tomorrow", "2026-13-01"] {
        let status = server
            .post_status(
                "/api/projects/penny/milestones",
                Some(&neon),
                json!({ "title": "x", "target_date": bad }),
            )
            .await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "target_date {bad}");
    }

    let mut sse = server.open_sse("/api/events?project=penny", &zane).await?;

    let m1 = server
        .post_expect_json(
            "/api/projects/penny/milestones",
            Some(&neon),
            json!({ "title": "v0.6 Roadmap", "target_date": "2027-01-15", "status": "active" }),
            StatusCode::CREATED,
        )
        .await?;
    let m1_id = m1["id"].as_str().unwrap().to_string();
    assert_eq!(m1["status"], "active");
    assert_eq!(m1["target_date"], "2027-01-15");
    assert_eq!(m1["sort_order"], 0);
    assert_eq!(m1["created_by"], "neon-mac");
    assert_eq!(m1["counts"]["total"], 0);

    let m2 = server
        .post_expect_json(
            "/api/projects/penny/milestones",
            Some(&neon),
            json!({ "title": "v0.7" }),
            StatusCode::CREATED,
        )
        .await?;
    let m2_id = m2["id"].as_str().unwrap().to_string();
    assert_eq!(m2["sort_order"], 1, "new milestones append after the last");
    assert_eq!(m2["status"], "planned");

    TestServer::read_sse_until(
        &mut sse,
        &["event: milestone_updated", &m1_id, &m2_id],
        Duration::from_secs(5),
    )
    .await?;

    // Schedule items: done, in progress, in review, blocked-by-open-item, plain ready.
    let blocker = create_item(&server, &neon, "Blocker (unscheduled)", json!({})).await?;
    let done = create_item(
        &server,
        &neon,
        "Done",
        json!({ "milestone_id": m1_id, "status": "closed" }),
    )
    .await?;
    let _wip = create_item(
        &server,
        &neon,
        "WIP",
        json!({ "milestone_id": m1_id, "status": "in_progress" }),
    )
    .await?;
    let _review = create_item(
        &server,
        &neon,
        "Review",
        json!({ "milestone_id": m1_id, "status": "in_review" }),
    )
    .await?;
    let waiting = create_item(
        &server,
        &neon,
        "Waiting",
        json!({ "milestone_id": m1_id, "blocked_by": [blocker] }),
    )
    .await?;
    let ready = create_item(&server, &neon, "Ready", json!({})).await?;

    // Schedule `ready` via PATCH; a milestone from another project or a missing one is rejected.
    let resp = server
        .patch_json(
            &format!("/api/items/{ready}"),
            Some(&neon),
            json!({ "milestone_id": m1_id }),
        )
        .await?;
    assert_eq!(resp.status(), StatusCode::OK);
    let resp = server
        .patch_json(
            &format!("/api/items/{ready}"),
            Some(&neon),
            json!({ "milestone_id": "missing" }),
        )
        .await?;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);

    let other = server
        .post_json(
            "/api/projects",
            Some(&zane),
            json!({ "slug": "other", "name": "Other" }),
        )
        .await?;
    assert_eq!(other.status(), StatusCode::OK);
    let foreign = server
        .post_expect_json(
            "/api/projects/other/milestones",
            Some(&zane),
            json!({ "title": "Elsewhere" }),
            StatusCode::CREATED,
        )
        .await?;
    let resp = server
        .patch_json(
            &format!("/api/items/{ready}"),
            Some(&neon),
            json!({ "milestone_id": foreign["id"] }),
        )
        .await?;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    let listed = server
        .get_json("/api/projects/penny/milestones", Some(&viewer))
        .await?;
    let listed = listed.as_array().unwrap();
    assert_eq!(listed.len(), 2);
    assert_eq!(listed[0]["id"], m1_id.as_str());
    assert_eq!(
        listed[0]["counts"],
        json!({ "total": 5, "done": 1, "in_progress": 1, "in_review": 1, "blocked": 1 })
    );
    assert_eq!(listed[1]["counts"]["total"], 0);

    // Item filter by milestone and by `none`.
    let scheduled = server
        .get_json(
            &format!("/api/items?project=penny&milestone_id={m1_id}"),
            Some(&neon),
        )
        .await?;
    assert_eq!(scheduled.as_array().unwrap().len(), 5);
    let unscheduled = server
        .get_json("/api/items?project=penny&milestone_id=none", Some(&neon))
        .await?;
    let unscheduled = unscheduled.as_array().unwrap();
    assert_eq!(unscheduled.len(), 1);
    assert_eq!(unscheduled[0]["id"], blocker.as_str());

    // Resolving the blocker clears the blocked count; rollups are re-broadcast on item changes.
    let resp = server
        .patch_json(
            &format!("/api/items/{blocker}"),
            Some(&neon),
            json!({ "status": "closed" }),
        )
        .await?;
    assert_eq!(resp.status(), StatusCode::OK);
    let resp = server
        .patch_json(
            &format!("/api/items/{waiting}"),
            Some(&neon),
            json!({ "status": "closed" }),
        )
        .await?;
    assert_eq!(resp.status(), StatusCode::OK);
    TestServer::read_sse_until(&mut sse, &["\"done\":2"], Duration::from_secs(5)).await?;
    let m1_now = server
        .get_json(&format!("/api/milestones/{m1_id}"), Some(&viewer))
        .await?;
    assert_eq!(
        m1_now["counts"],
        json!({ "total": 5, "done": 2, "in_progress": 1, "in_review": 1, "blocked": 0 })
    );

    // Unschedule one item.
    let resp = server
        .patch_json(
            &format!("/api/items/{done}"),
            Some(&neon),
            json!({ "clear_milestone": true }),
        )
        .await?;
    let body: Value = resp.json().await?;
    assert!(body["milestone_id"].is_null());

    // PATCH milestone: reorder, retitle, clear the date.
    let resp = server
        .patch_json(
            &format!("/api/milestones/{m2_id}"),
            Some(&neon),
            json!({ "sort_order": -1, "title": "v0.7 Polish", "status": "planned" }),
        )
        .await?;
    assert_eq!(resp.status(), StatusCode::OK);
    let resp = server
        .patch_json(
            &format!("/api/milestones/{m1_id}"),
            Some(&neon),
            json!({ "clear_target_date": true, "status": "completed" }),
        )
        .await?;
    let patched: Value = resp.json().await?;
    assert!(patched["target_date"].is_null());
    assert_eq!(patched["status"], "completed");
    assert_eq!(patched["counts"]["total"], 4);

    // Bootstrap hydrates the active project's milestones in display order.
    let boot = server
        .get_json("/api/bootstrap?project=penny", Some(&zane))
        .await?;
    let ms = boot["milestones"].as_array().unwrap();
    assert_eq!(ms.len(), 2);
    assert_eq!(ms[0]["title"], "v0.7 Polish");
    assert_eq!(ms[1]["id"], m1_id.as_str());

    // DELETE is admin-only and unschedules (never deletes) items.
    let status = server
        .delete_status(&format!("/api/milestones/{m1_id}"), Some(&neon))
        .await?;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let deleted = server
        .delete_json(&format!("/api/milestones/{m1_id}"), Some(&zane))
        .await?;
    assert_eq!(deleted["unscheduled_items"], 4);
    TestServer::read_sse_until(
        &mut sse,
        &["event: milestone_deleted", &m1_id],
        Duration::from_secs(5),
    )
    .await?;
    let status = server
        .get_status(&format!("/api/milestones/{m1_id}"), Some(&zane))
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let item: Value = server
        .get_json(&format!("/api/items/{ready}"), Some(&zane))
        .await?;
    assert!(item["milestone_id"].is_null());
    Ok(())
}

#[tokio::test]
async fn milestone_mcp_tools_create_edit_list_and_schedule() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    let (_, zane) = server.mint_token("zane", AgentRole::Admin).await?;
    let (_, neon) = server.mint_token("neon-mac", AgentRole::Agent).await?;
    server.seed_penny_project(&zane).await?;
    let sid = server.mcp_initialize(&neon).await?;

    let created = server
        .mcp_tool_call(
            &neon,
            &sid,
            10,
            "bridge_milestone_upsert",
            json!({ "project_slug": "penny", "title": "Q1", "target_date": "2027-03-31" }),
        )
        .await?;
    let mid = created["id"].as_str().unwrap().to_string();
    assert_eq!(created["created_by"], "neon-mac");

    let edited = server
        .mcp_tool_call(
            &neon,
            &sid,
            11,
            "bridge_milestone_upsert",
            json!({ "milestone_id": mid, "status": "active", "target_date": "" }),
        )
        .await?;
    assert_eq!(edited["status"], "active");
    assert!(edited["target_date"].is_null());

    let item = server
        .mcp_tool_call(
            &neon,
            &sid,
            12,
            "bridge_item_create",
            json!({ "project_slug": "penny", "title": "Scheduled", "kind": "task", "milestone_id": mid }),
        )
        .await?;
    assert_eq!(item["milestone_id"], mid.as_str());

    let listed = server
        .mcp_tool_call(
            &neon,
            &sid,
            13,
            "bridge_milestone_list",
            json!({ "project_slug": "penny" }),
        )
        .await?;
    assert_eq!(listed["count"], 1);
    assert_eq!(listed["milestones"][0]["counts"]["total"], 1);

    let filtered = server
        .mcp_tool_call(
            &neon,
            &sid,
            14,
            "bridge_item_list",
            json!({ "project_slug": "penny", "milestone_id": mid }),
        )
        .await?;
    assert_eq!(filtered["count"], 1);
    Ok(())
}
