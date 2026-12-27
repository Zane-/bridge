//! End-to-end tests for `POST /api/projects/github-repo` (create GitHub repo + Bridge project).

#![allow(clippy::expect_used, clippy::unwrap_used)]

mod common;

use anyhow::Result;
use bridge_connectors::CommandOutput;
use bridge_core::AgentRole;
use bridge_server::AuthConfig;
use reqwest::StatusCode;
use serde_json::{Value, json};

use crate::common::TestServer;

fn gh(status_code: i32, stdout: &str, stderr: &str) -> CommandOutput {
    CommandOutput {
        status_code,
        stdout: stdout.to_string(),
        stderr: stderr.to_string(),
    }
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn create_github_repo_project_is_admin_only_validated_and_registers_project() -> Result<()> {
    let srv = TestServer::spawn(
        AuthConfig::default(),
        vec![
            // 1. Happy path.
            gh(0, "https://github.com/acme/My_Widget.rs\n", ""),
            // 2. GitHub says the name is taken.
            gh(
                1,
                "",
                "GraphQL: Name already exists on this account (createRepository)\nmore noise",
            ),
        ],
    )
    .await?;
    let (_, admin) = srv.mint_token("zane", AgentRole::Admin).await?;
    let (_, agent) = srv.mint_token("opus-mac", AgentRole::Agent).await?;

    // Options are readable by any signed-in caller.
    let options = srv
        .get_json("/api/projects/github-repo/options", Some(&agent))
        .await?;
    assert!(
        options["gitignore_templates"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t == "Rust")
    );
    assert!(
        options["licenses"]
            .as_array()
            .unwrap()
            .iter()
            .any(|l| l["key"] == "mit")
    );

    let body = json!({
        "owner": "acme",
        "name": "My_Widget.rs",
        "visibility": "public",
        "description": "A widget",
        "add_readme": true,
        "gitignore": "rust",
        "license": "MIT",
        "goal": "Ship widgets",
    });

    // Agents cannot create repositories.
    assert_eq!(
        srv.post_status("/api/projects/github-repo", Some(&agent), body.clone())
            .await?,
        StatusCode::FORBIDDEN
    );
    // Invalid input is rejected before anything reaches GitHub.
    for bad in [
        json!({ "owner": "acme", "name": "-rf" }),
        json!({ "owner": "acme", "name": "ok", "gitignore": "--exec=sh" }),
        json!({ "owner": "acme", "name": "ok", "license": "wtfpl" }),
        json!({ "owner": "acme", "name": "ok", "slug": "../etc" }),
        json!({ "owner": "acme", "name": "ok", "default_branch": "--force" }),
    ] {
        let status = srv
            .post_status("/api/projects/github-repo", Some(&admin), bad.clone())
            .await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
    }
    assert!(
        srv.gh_runner.calls().is_empty(),
        "no gh calls for rejected input"
    );

    // Happy path: repo created with the exact argv, project registered.
    let created: Value = srv
        .post_expect_json(
            "/api/projects/github-repo",
            Some(&admin),
            body.clone(),
            StatusCode::CREATED,
        )
        .await?;
    assert_eq!(created["repo"]["full_name"], "acme/My_Widget.rs");
    assert_eq!(created["repo"]["visibility"], "public");
    assert_eq!(created["project"]["slug"], "my-widget-rs");
    assert_eq!(created["project"]["repo"], "acme/My_Widget.rs");
    assert_eq!(created["project"]["goal"], "Ship widgets");
    assert_eq!(created["local_path"], Value::Null);
    let calls = srv.gh_runner.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0].args,
        vec![
            "repo",
            "create",
            "acme/My_Widget.rs",
            "--public",
            "--description=A widget",
            "--add-readme",
            "--gitignore=Rust",
            "--license=mit",
        ]
    );
    let project = srv
        .get_json("/api/projects/my-widget-rs", Some(&admin))
        .await?;
    assert_eq!(project["repo"], "acme/My_Widget.rs");

    // Same slug again: 409 before calling GitHub.
    assert_eq!(
        srv.post_status("/api/projects/github-repo", Some(&admin), body)
            .await?,
        StatusCode::CONFLICT
    );
    assert_eq!(srv.gh_runner.calls().len(), 1);

    // GitHub reports the name is taken: 409, and no project is created.
    assert_eq!(
        srv.post_status(
            "/api/projects/github-repo",
            Some(&admin),
            json!({ "owner": "acme", "name": "taken" }),
        )
        .await?,
        StatusCode::CONFLICT
    );
    let missing = srv.get_status("/api/projects/taken", Some(&admin)).await?;
    assert_eq!(missing, StatusCode::NOT_FOUND);
    Ok(())
}
