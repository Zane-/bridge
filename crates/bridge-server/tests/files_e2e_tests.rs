//! End-to-end tests for the files index: what counts as shared where, search, kind filters,
//! paging and access.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::too_many_lines)]

mod common;

use anyhow::Result;
use bridge_core::AgentRole;
use bridge_server::AuthConfig;
use reqwest::StatusCode;
use serde_json::{Value, json};

use crate::common::TestServer;

/// Uploads a one-line file and returns its ID.
async fn upload(server: &TestServer, tok: &str, project: &str, filename: &str) -> Result<String> {
    let meta = server
        .post_expect_json(
            "/api/attachments",
            Some(tok),
            json!({ "project_slug": project, "filename": filename, "data_base64": "aGVsbG8=" }),
            StatusCode::CREATED,
        )
        .await?;
    Ok(meta["id"].as_str().unwrap().to_string())
}

async fn say(server: &TestServer, tok: &str, channel: &str, body: &str) -> Result<Value> {
    server
        .post_expect_json(
            "/api/messages",
            Some(tok),
            json!({ "project_slug": "penny", "channel": channel, "body": body }),
            StatusCode::CREATED,
        )
        .await
}

fn names(response: &Value) -> Vec<&str> {
    let mut names: Vec<&str> = response["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["filename"].as_str().unwrap())
        .collect();
    names.sort_unstable();
    names
}

#[tokio::test]
async fn files_index_scopes_filters_and_pages() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    let (_, zane) = server.mint_token("zane", AgentRole::Admin).await?;
    let (_, neon) = server.mint_token("neon-mac", AgentRole::Agent).await?;
    let (_, viewer) = server.mint_token("viewer", AgentRole::ReadOnly).await?;
    server.seed_penny_project(&zane).await?;

    let mockup = upload(&server, &neon, "penny", "board-mockup.html").await?;
    let shot = upload(&server, &zane, "penny", "screenshot.png").await?;
    let plan = upload(&server, &neon, "penny", "plan.md").await?;
    upload(&server, &neon, "penny", "unshared.csv").await?;
    // Uploaded under another project but shared in penny.
    let stray = upload(&server, &zane, "default", "stray.json").await?;
    // Another project's unshared file stays out.
    upload(&server, &zane, "other", "private.md").await?;

    let thread = server
        .post_expect_json(
            "/api/threads",
            Some(&zane),
            json!({
                "project_slug": "penny",
                "title": "Board redesign",
                "body": format!("Opening with [the plan](/api/attachments/{plan})"),
            }),
            StatusCode::CREATED,
        )
        .await?;
    let thread_channel = format!("thread:{}", thread["id"].as_str().unwrap());
    let first = say(
        &server,
        &neon,
        &thread_channel,
        &format!("Draft: [mockup](/api/attachments/{mockup})"),
    )
    .await?;
    say(
        &server,
        &zane,
        "general",
        &format!(
            "![shot](/api/attachments/{shot}) [data](/api/attachments/{stray}) \
             and again [mockup](/api/attachments/{mockup}) /api/attachments/missing-id"
        ),
    )
    .await?;
    let item = server
        .post_expect_json(
            "/api/items",
            Some(&neon),
            json!({
                "project_slug": "penny",
                "title": "Build the board",
                "kind": "task",
                "description": format!("See ![shot](/api/attachments/{shot})"),
            }),
            StatusCode::CREATED,
        )
        .await?;

    // Whole project: strictly penny uploads only — stray files uploaded under another project
    // never bleed into penny's file explorer even when referenced in a message.
    let all = server
        .get_json("/api/projects/penny/files", Some(&viewer))
        .await?;
    assert_eq!(
        names(&all),
        [
            "board-mockup.html",
            "plan.md",
            "screenshot.png",
            "unshared.csv"
        ]
    );
    assert_eq!(all["total"], 4);
    assert_eq!(
        all["counts"],
        json!({ "mockup": 1, "image": 1, "document": 1, "data": 1 })
    );
    // Hub owner also sees strictly penny files (never cross-project attachments).
    let owner_all = server
        .get_json("/api/projects/penny/files", Some(&zane))
        .await?;
    assert_eq!(
        names(&owner_all),
        [
            "board-mockup.html",
            "plan.md",
            "screenshot.png",
            "unshared.csv"
        ]
    );
    assert!(all["files"][0].get("data").is_none());
    let listed_mockup = all["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["id"] == mockup.as_str())
        .unwrap();
    assert_eq!(listed_mockup["kind"], "mockup");
    assert_eq!(listed_mockup["url"], format!("/api/attachments/{mockup}"));
    assert_eq!(listed_mockup["refs"].as_array().unwrap().len(), 2);
    assert_eq!(listed_mockup["refs"][0]["channel"], thread_channel.as_str());
    assert_eq!(listed_mockup["refs"][0]["message_seq"], first["seq"]);

    // One thread: its opening post and replies only.
    let in_thread = server
        .get_json(
            &format!("/api/projects/penny/files?channel={thread_channel}"),
            Some(&neon),
        )
        .await?;
    assert_eq!(names(&in_thread), ["board-mockup.html", "plan.md"]);
    for file in in_thread["files"].as_array().unwrap() {
        let refs = file["refs"].as_array().unwrap();
        assert_eq!(refs.len(), 1, "{file}");
        assert_eq!(refs[0]["channel"], thread_channel.as_str());
    }

    // One work item: its description.
    let in_item = server
        .get_json(
            &format!(
                "/api/projects/penny/files?channel=item:{}",
                item["id"].as_str().unwrap()
            ),
            Some(&neon),
        )
        .await?;
    assert_eq!(names(&in_item), ["screenshot.png"]);
    assert!(in_item["files"][0]["refs"][0]["message_seq"].is_null());

    // Search matches filename, uploader or the linking text; `kind` narrows the page but not the
    // tab counts.
    let by_name = server
        .get_json("/api/projects/penny/files?q=BOARD-M", Some(&neon))
        .await?;
    assert_eq!(names(&by_name), ["board-mockup.html"]);
    let by_snippet = server
        .get_json("/api/projects/penny/files?q=draft", Some(&neon))
        .await?;
    assert_eq!(names(&by_snippet), ["board-mockup.html"]);
    assert_eq!(
        by_snippet["files"][0]["refs"][0]["snippet"],
        format!("Draft: [mockup](/api/attachments/{mockup})")
    );
    // "zane" uploaded screenshot.png and shared mockup/plan.
    let by_person_and_kind = server
        .get_json("/api/projects/penny/files?q=zane&kind=image", Some(&neon))
        .await?;
    assert_eq!(names(&by_person_and_kind), ["screenshot.png"]);
    assert_eq!(by_person_and_kind["total"], 1);
    assert_eq!(
        by_person_and_kind["counts"],
        json!({ "mockup": 1, "image": 1, "document": 1 })
    );

    // Paging keeps the full total.
    let page = server
        .get_json("/api/projects/penny/files?limit=2&offset=3", Some(&neon))
        .await?;
    assert_eq!(page["total"], 4);
    assert_eq!(page["files"].as_array().unwrap().len(), 1);

    assert_eq!(
        server
            .get_status("/api/projects/nope/files", Some(&zane))
            .await?,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        server
            .get_status("/api/projects/penny/files?kind=video", Some(&zane))
            .await?,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        server.get_status("/api/projects/penny/files", None).await?,
        StatusCode::UNAUTHORIZED
    );
    Ok(())
}

#[tokio::test]
async fn files_archive_restore_and_permanent_delete_enforce_rbac() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    let (_, zane) = server.mint_token("zane", AgentRole::Admin).await?;
    let (_, neon) = server.mint_token("neon-mac", AgentRole::Agent).await?;
    let (_, opus) = server.mint_token("opus-mac", AgentRole::Agent).await?;
    let (_, viewer) = server.mint_token("viewer", AgentRole::ReadOnly).await?;
    server.seed_penny_project(&zane).await?;

    let f1 = upload(&server, &neon, "penny", "draft-mockup.html").await?;
    let f2 = upload(&server, &neon, "penny", "notes.md").await?;

    // Active listing starts with both files and archived_total = 0.
    let initial = server
        .get_json("/api/projects/penny/files", Some(&zane))
        .await?;
    assert_eq!(names(&initial), ["draft-mockup.html", "notes.md"]);
    assert_eq!(initial["archived_total"], 0);

    // Read-only viewer cannot archive or delete.
    assert_eq!(
        server
            .patch_status(
                &format!("/api/attachments/{f1}"),
                Some(&viewer),
                json!({ "archived": true }),
            )
            .await?,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        server
            .delete(&format!("/api/attachments/{f1}"), Some(&viewer))
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );

    // Archiving hides the file from active listing and surfaces it under archived=true.
    let archived_resp = server
        .patch_json(
            &format!("/api/attachments/{f1}"),
            Some(&zane),
            json!({ "archived": true }),
        )
        .await?;
    assert_eq!(archived_resp.status(), StatusCode::OK);
    let archived_meta: Value = archived_resp.json().await?;
    assert!(archived_meta["archived_at"].as_str().is_some());

    let active_after = server
        .get_json("/api/projects/penny/files", Some(&zane))
        .await?;
    assert_eq!(names(&active_after), ["notes.md"]);
    assert_eq!(active_after["archived_total"], 1);
    assert_eq!(active_after["counts"], json!({ "document": 1 }));

    let archived_list = server
        .get_json("/api/projects/penny/files?archived=true", Some(&zane))
        .await?;
    assert_eq!(names(&archived_list), ["draft-mockup.html"]);
    assert_eq!(archived_list["total"], 1);
    assert_eq!(archived_list["archived_total"], 1);
    assert!(archived_list["files"][0]["archived_at"].as_str().is_some());

    // Restoring moves the file right back into the active index.
    let restored_resp = server
        .patch_json(
            &format!("/api/attachments/{f1}"),
            Some(&neon),
            json!({ "archived": false }),
        )
        .await?;
    assert_eq!(restored_resp.status(), StatusCode::OK);
    let restored_meta: Value = restored_resp.json().await?;
    assert!(restored_meta["archived_at"].is_null());

    let active_restored = server
        .get_json("/api/projects/penny/files", Some(&zane))
        .await?;
    assert_eq!(names(&active_restored), ["draft-mockup.html", "notes.md"]);
    assert_eq!(active_restored["archived_total"], 0);

    // Another non-admin agent cannot permanently delete neon's upload.
    assert_eq!(
        server
            .delete(&format!("/api/attachments/{f1}"), Some(&opus))
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );

    // Uploader can permanently delete their own file.
    assert_eq!(
        server
            .delete(&format!("/api/attachments/{f1}"), Some(&neon))
            .await?
            .status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        server
            .get_status(&format!("/api/attachments/{f1}"), Some(&zane))
            .await?,
        StatusCode::NOT_FOUND
    );

    // Admin can permanently delete another agent's file.
    assert_eq!(
        server
            .delete(&format!("/api/attachments/{f2}"), Some(&zane))
            .await?
            .status(),
        StatusCode::NO_CONTENT
    );

    let empty_after = server
        .get_json("/api/projects/penny/files", Some(&zane))
        .await?;
    assert_eq!(names(&empty_after), Vec::<&str>::new());
    assert_eq!(empty_after["total"], 0);
    assert_eq!(empty_after["archived_total"], 0);
    assert_eq!(empty_after["storage"]["used_bytes"], 0);
    assert_eq!(
        empty_after["storage"]["limit_bytes"],
        bridge_core::DEFAULT_MAX_ATTACHMENT_STORAGE_BYTES
    );
    assert_eq!(
        empty_after["storage"]["max_file_bytes"],
        bridge_core::MAX_ATTACHMENT_BYTES
    );
    Ok(())
}
