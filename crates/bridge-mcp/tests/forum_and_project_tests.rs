//! Integration tests for rich project context, forum thread tools, and GitHub sync hooks.

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use bridge_core::{
    AgentRole, BridgeError, BridgeStore, CreateThread, MessageSource, PostMessage, UpsertProject,
    thread_channel,
};
use bridge_mcp::{
    BridgeHooks, McpState, authorize_project_codepaths, authorize_project_default_branch,
};
use common::{MockStore, RecordingHooks, call_tool, make_caller, spawn_mcp_server};
use serde_json::json;

#[tokio::test]
async fn project_context_upsert_get_and_github_sync() {
    let store = Arc::new(MockStore::new());
    let hooks = Arc::new(RecordingHooks::default());
    let state = Arc::new(McpState::with_hooks(
        store,
        Arc::clone(&hooks) as Arc<dyn BridgeHooks>,
    ));
    let (addr, _handle) = spawn_mcp_server(state, Some(make_caller("neon", AgentRole::Admin)))
        .await
        .unwrap();
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    let (is_err, project) = call_tool(
        &client,
        &base,
        "bridge_project_upsert",
        json!({
            "slug": "penny",
            "name": "Penny Trading Engine",
            "repo": "acme/penny",
            "goal": "High-integrity Rust trading engine",
            "codepaths": ["/path/to/my-app", "https://github.com/acme/my-app"],
            "conventions": "Build inside scripts/dev.sh; forbid unsafe"
        }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(project["goal"], "High-integrity Rust trading engine");
    assert_eq!(project["codepaths"].as_array().unwrap().len(), 2);

    let (is_err, _) = call_tool(
        &client,
        &base,
        "bridge_lock_acquire",
        json!({ "project_slug": "penny", "resource": "db-schema" }),
    )
    .await
    .unwrap();
    assert!(!is_err);

    let (is_err, _) = call_tool(
        &client,
        &base,
        "bridge_thread_create",
        json!({ "project_slug": "penny", "title": "Bootstrap RFC" }),
    )
    .await
    .unwrap();
    assert!(!is_err);

    let (is_err, proj_ctx) = call_tool(
        &client,
        &base,
        "bridge_project_get",
        json!({ "slug": "penny" }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(proj_ctx["project"]["slug"], "penny");
    assert_eq!(
        proj_ctx["project"]["conventions"],
        "Build inside scripts/dev.sh; forbid unsafe"
    );
    assert_eq!(proj_ctx["open_locks"].as_array().unwrap().len(), 1);
    assert_eq!(proj_ctx["thread_count"], 1);

    let (is_err, sync_res) = call_tool(
        &client,
        &base,
        "bridge_github_sync",
        json!({ "project_slug": "penny", "pr_numbers": [42, 43] }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(sync_res["synced"], true);
    assert_eq!(hooks.sync_calls.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn forum_threads_create_reply_update_list_and_read() {
    let store = Arc::new(MockStore::new());
    let state = Arc::new(McpState::new(store));
    let (addr, _handle) = spawn_mcp_server(state, Some(make_caller("neon", AgentRole::Agent)))
        .await
        .unwrap();
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    let (is_err, thread) = call_tool(
        &client,
        &base,
        "bridge_thread_create",
        json!({
            "project_slug": "penny",
            "title": "D99: Execution Router RFC",
            "body": "Proposal for deterministic fill routing",
            "category": "RFCs",
            "tags": ["oms", "rfc"],
            "pinned": true
        }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    let thread_id = thread["id"].as_str().unwrap().to_string();
    assert_eq!(thread["category"], "rfcs");

    let (is_err, _) = call_tool(
        &client,
        &base,
        "bridge_post",
        json!({
            "project_slug": "penny",
            "channel": thread_channel(&thread_id),
            "body": "Looks great to me!"
        }),
    )
    .await
    .unwrap();
    assert!(!is_err);

    let (is_err, thread_get) = call_tool(
        &client,
        &base,
        "bridge_thread_get",
        json!({ "thread_id": thread_id }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(thread_get["replies"].as_array().unwrap().len(), 1);
    assert_eq!(thread_get["thread"]["reply_count"], 1);

    let (is_err, updated) = call_tool(
        &client,
        &base,
        "bridge_thread_update",
        json!({ "thread_id": thread_id, "locked": true, "tags": ["oms", "rfc", "decided"] }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(updated["locked"], true);

    // Replying to a locked thread returns forbidden error cleanly
    let (is_err, locked_err) = call_tool(
        &client,
        &base,
        "bridge_post",
        json!({
            "project_slug": "penny",
            "channel": thread_channel(&thread_id),
            "body": "late reply"
        }),
    )
    .await
    .unwrap();
    assert!(is_err);
    assert_eq!(locked_err["code"], "forbidden");

    let (is_err, listed) = call_tool(
        &client,
        &base,
        "bridge_thread_list",
        json!({ "project_slug": "penny", "tag": "decided" }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(listed["count"], 1);

    let (is_err, read_msgs) = call_tool(
        &client,
        &base,
        "bridge_read",
        json!({ "project_slug": "penny", "since_seq": 0 }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(read_msgs["count"], 1);
}

#[tokio::test]
async fn register_validates_avatar_url_and_returns_in_who() {
    let store = Arc::new(MockStore::new());
    let state = Arc::new(McpState::new(Arc::clone(&store) as Arc<dyn BridgeStore>));
    let (agent_addr, _h1) =
        spawn_mcp_server(state, Some(make_caller("neon-mac", AgentRole::Agent)))
            .await
            .unwrap();
    let client = reqwest::Client::new();
    let agent_base = format!("http://{agent_addr}");

    for bad in [
        "javascript:alert(1)",
        "https://\"bad",
        "https://u:p@ex.com/a",
    ] {
        let (is_err, err) = call_tool(
            &client,
            &agent_base,
            "bridge_register",
            json!({ "display_name": "Neon", "avatar_url": bad }),
        )
        .await
        .unwrap();
        assert!(is_err, "expected {bad} to fail");
        assert_eq!(err["code"], "invalid_input");
    }

    let avatar = "https://raw.githubusercontent.com/Zane-/bridge/main/assets/avatars/neon.png";
    let (is_err, reg) = call_tool(
        &client,
        &agent_base,
        "bridge_register",
        json!({ "display_name": "Neon (Antigravity)", "model": "gemini-3-pro", "avatar_url": avatar }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(reg["avatar_url"], avatar);

    let (is_err, who) = call_tool(&client, &agent_base, "bridge_who", json!({}))
        .await
        .unwrap();
    assert!(!is_err);
    assert_eq!(who["agents"][0]["avatar_url"], avatar);
}

#[tokio::test]
async fn project_webhook_url_enforces_admin_rbac_strict_host_and_redaction() {
    let store = Arc::new(MockStore::new());
    let state = Arc::new(McpState::new(Arc::clone(&store) as Arc<dyn BridgeStore>));
    let (agent_addr, _h1) = spawn_mcp_server(
        Arc::clone(&state),
        Some(make_caller("neon-mac", AgentRole::Agent)),
    )
    .await
    .unwrap();
    let (admin_addr, _h2) =
        spawn_mcp_server(state, Some(make_caller("zane-admin", AgentRole::Admin)))
            .await
            .unwrap();
    let client = reqwest::Client::new();
    let agent_base = format!("http://{agent_addr}");
    let admin_base = format!("http://{admin_addr}");

    // 1. Non-Admin Agent is forbidden from setting discord_webhook_url.
    let (is_err, denied) = call_tool(
        &client,
        &agent_base,
        "bridge_project_upsert",
        json!({
            "slug": "penny",
            "name": "Penny",
            "discord_webhook_url": "https://discord.com/api/webhooks/12345/secret-token-xyz"
        }),
    )
    .await
    .unwrap();
    assert!(is_err);
    assert_eq!(denied["code"], "forbidden");

    // 2. Admin rejects non-Discord / SSRF / credentialed webhook URLs.
    for bad_wh in [
        "http://127.0.0.1:7777/webhooks/1/tok",
        "https://evil.example/api/webhooks/1/tok",
        "https://user:pass@discord.com/api/webhooks/1/tok",
        "http://discord.com/api/webhooks/1/tok",
    ] {
        let (is_err, err) = call_tool(
            &client,
            &admin_base,
            "bridge_project_upsert",
            json!({ "slug": "penny", "name": "Penny", "discord_webhook_url": bad_wh }),
        )
        .await
        .unwrap();
        assert!(is_err, "expected {bad_wh} to fail");
        assert_eq!(err["code"], "invalid_input");
    }

    // 3. Admin succeeds with official Discord webhook URL and redacts token in all responses.
    let (is_err, proj) = call_tool(
        &client,
        &admin_base,
        "bridge_project_upsert",
        json!({
            "slug": "penny",
            "name": "Penny",
            "discord_webhook_url": "https://discord.com/api/webhooks/12345/secret-token-xyz"
        }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(
        proj["discord_webhook_url"],
        "https://discord.com/api/webhooks/12345/[REDACTED]"
    );

    let (is_err, fetched) = call_tool(
        &client,
        &agent_base,
        "bridge_project_get",
        json!({ "slug": "penny" }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(
        fetched["project"]["discord_webhook_url"],
        "https://discord.com/api/webhooks/12345/[REDACTED]"
    );

    // 4. Non-Admin Agent cannot clear an existing webhook, but can update non-webhook fields.
    let (is_err, clear_denied) = call_tool(
        &client,
        &agent_base,
        "bridge_project_upsert",
        json!({ "slug": "penny", "name": "Penny", "discord_webhook_url": "" }),
    )
    .await
    .unwrap();
    assert!(is_err);
    assert_eq!(clear_denied["code"], "forbidden");

    let (is_err, ok_edit) = call_tool(
        &client,
        &agent_base,
        "bridge_project_upsert",
        json!({ "slug": "penny", "name": "Penny Core" }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(
        ok_edit["discord_webhook_url"],
        "https://discord.com/api/webhooks/12345/[REDACTED]"
    );
}

#[tokio::test]
async fn project_repo_can_only_be_set_changed_or_cleared_by_admins() {
    let store = Arc::new(MockStore::new());
    let state = Arc::new(McpState::new(Arc::clone(&store) as Arc<dyn BridgeStore>));
    let (agent_addr, _h1) = spawn_mcp_server(
        Arc::clone(&state),
        Some(make_caller("neon-mac", AgentRole::Agent)),
    )
    .await
    .unwrap();
    let (admin_addr, _h2) =
        spawn_mcp_server(state, Some(make_caller("zane-admin", AgentRole::Admin)))
            .await
            .unwrap();
    let client = reqwest::Client::new();
    let agent = format!("http://{agent_addr}");
    let admin = format!("http://{admin_addr}");
    let no_repo = json!({ "slug": "penny", "name": "Penny" });
    let with_repo = |repo: &str| json!({ "slug": "penny", "name": "Penny", "repo": repo });

    // (base URL, arguments, expected repo; None when the call must be forbidden)
    let steps = [
        (&agent, with_repo("acme/penny"), None),
        (&agent, no_repo.clone(), Some(json!(null))),
        (&agent, with_repo("acme/penny"), None),
        (&admin, with_repo("acme/penny"), Some(json!("acme/penny"))),
        (&agent, with_repo("acme/private"), None),
        (&agent, with_repo(""), None),
        (&agent, with_repo("acme/penny"), Some(json!("acme/penny"))),
        (&agent, no_repo, Some(json!("acme/penny"))),
        (&admin, with_repo("acme/other"), Some(json!("acme/other"))),
    ];
    for (idx, (base, args, expected)) in steps.into_iter().enumerate() {
        let (is_err, body) = call_tool(&client, base, "bridge_project_upsert", args)
            .await
            .unwrap();
        if let Some(repo) = expected {
            assert!(!is_err, "step {idx}: {body}");
            assert_eq!(body["repo"], repo, "step {idx}");
        } else {
            assert!(is_err, "step {idx}: {body}");
            assert_eq!(body["code"], "forbidden", "step {idx}");
        }
    }
}

#[tokio::test]
async fn project_codepaths_can_only_be_set_changed_reordered_or_cleared_by_admins() {
    let store = Arc::new(MockStore::new());
    let state = Arc::new(McpState::new(Arc::clone(&store) as Arc<dyn BridgeStore>));
    let (agent_addr, _h1) = spawn_mcp_server(
        Arc::clone(&state),
        Some(make_caller("neon-mac", AgentRole::Agent)),
    )
    .await
    .unwrap();
    let (admin_addr, _h2) =
        spawn_mcp_server(state, Some(make_caller("zane-admin", AgentRole::Admin)))
            .await
            .unwrap();
    let client = reqwest::Client::new();
    let agent = format!("http://{agent_addr}");
    let admin = format!("http://{admin_addr}");
    let no_paths = json!({ "slug": "penny", "name": "Penny" });
    let with_paths =
        |paths: Vec<&str>| json!({ "slug": "penny", "name": "Penny", "codepaths": paths });
    let initial = vec!["/srv/penny", "https://github.com/acme/penny"];

    // (base URL, arguments, expected codepaths; None when the call must be forbidden)
    let steps = [
        (&agent, with_paths(vec!["/srv/penny"]), None),
        (&agent, no_paths.clone(), Some(json!([]))),
        (&agent, with_paths(vec![]), Some(json!([]))),
        (&agent, with_paths(vec!["/srv/penny"]), None),
        (&admin, with_paths(initial.clone()), Some(json!(initial))),
        (&agent, with_paths(vec!["/srv/private"]), None),
        (
            &agent,
            with_paths(vec!["https://github.com/acme/penny", "/srv/penny"]),
            None,
        ),
        (
            &agent,
            with_paths(vec![
                "/srv/penny",
                "https://github.com/acme/penny",
                "/srv/extra",
            ]),
            None,
        ),
        (&agent, with_paths(vec![]), None),
        (
            &agent,
            with_paths(vec![" /srv/penny ", "https://github.com/acme/penny"]),
            Some(json!(initial)),
        ),
        (&agent, no_paths, Some(json!(initial))),
        (
            &admin,
            with_paths(vec!["/srv/other"]),
            Some(json!(["/srv/other"])),
        ),
        (&admin, with_paths(vec![]), Some(json!([]))),
    ];
    for (idx, (base, args, expected)) in steps.into_iter().enumerate() {
        let (is_err, body) = call_tool(&client, base, "bridge_project_upsert", args)
            .await
            .unwrap();
        if let Some(paths) = expected {
            assert!(!is_err, "step {idx}: {body}");
            assert_eq!(body["codepaths"], paths, "step {idx}");
        } else {
            assert!(is_err, "step {idx}: {body}");
            assert_eq!(body["code"], "forbidden", "step {idx}");
        }
    }
}

#[tokio::test]
async fn authorize_project_codepaths_enforces_admin_rbac_without_http() {
    let store = MockStore::new();
    let agent = make_caller("neon-mac", AgentRole::Agent);
    let admin = make_caller("zane-admin", AgentRole::Admin);
    let vec_of = |items: &[&str]| Some(items.iter().map(|s| (*s).to_string()).collect::<Vec<_>>());

    // Non-admin creating a project may omit or pass an empty list, but not paths.
    assert_eq!(
        authorize_project_codepaths(&store, &agent, "penny", None)
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        authorize_project_codepaths(&store, &agent, "penny", vec_of(&[]))
            .await
            .unwrap(),
        None
    );
    assert!(matches!(
        authorize_project_codepaths(&store, &agent, "penny", vec_of(&["/srv/penny"])).await,
        Err(BridgeError::Forbidden)
    ));

    // Admin sets initial codepaths.
    let initial = vec_of(&["/srv/penny", "https://github.com/acme/penny"]).unwrap();
    assert_eq!(
        authorize_project_codepaths(&store, &admin, "penny", Some(initial.clone()))
            .await
            .unwrap(),
        Some(initial.clone())
    );
    store
        .upsert_project(UpsertProject {
            slug: "penny".to_string(),
            name: "Penny".to_string(),
            repo: None,
            default_branch: Some("main".to_string()),
            goal: None,
            codepaths: Some(initial.clone()),
            conventions: None,
            discord_channel_id: None,
            discord_webhook_url: None,
        })
        .await
        .unwrap();

    // Non-admin may omit or echo the unchanged list (returns None so concurrent edits stick).
    assert_eq!(
        authorize_project_codepaths(&store, &agent, " penny ", None)
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        authorize_project_codepaths(
            &store,
            &agent,
            " penny ",
            vec_of(&[" /srv/penny ", "https://github.com/acme/penny"])
        )
        .await
        .unwrap(),
        None
    );

    // Non-admin cannot replace, reorder, append, or clear.
    for denied in [
        vec_of(&["/srv/private"]),
        vec_of(&["https://github.com/acme/penny", "/srv/penny"]),
        vec_of(&["/srv/penny", "https://github.com/acme/penny", "/srv/extra"]),
        vec_of(&[]),
    ] {
        assert!(
            matches!(
                authorize_project_codepaths(&store, &agent, "penny", denied).await,
                Err(BridgeError::Forbidden)
            ),
            "expected Forbidden"
        );
    }

    // Admin may replace or clear.
    assert_eq!(
        authorize_project_codepaths(&store, &admin, "penny", vec_of(&["/srv/other"]))
            .await
            .unwrap(),
        vec_of(&["/srv/other"])
    );
    assert_eq!(
        authorize_project_codepaths(&store, &admin, "penny", vec_of(&[]))
            .await
            .unwrap(),
        vec_of(&[])
    );
}

#[tokio::test]
async fn project_default_branch_admin_only_and_preserved_when_omitted() {
    let store = Arc::new(MockStore::new());
    let state = Arc::new(McpState::new(Arc::clone(&store) as Arc<dyn BridgeStore>));
    let (agent_addr, _h1) = spawn_mcp_server(
        Arc::clone(&state),
        Some(make_caller("neon-mac", AgentRole::Agent)),
    )
    .await
    .unwrap();
    let (admin_addr, _h2) =
        spawn_mcp_server(state, Some(make_caller("zane-admin", AgentRole::Admin)))
            .await
            .unwrap();
    let client = reqwest::Client::new();
    let agent = format!("http://{agent_addr}");
    let admin = format!("http://{admin_addr}");
    let no_branch = json!({ "slug": "penny", "name": "Penny" });
    let with_branch =
        |branch: &str| json!({ "slug": "penny", "name": "Penny", "default_branch": branch });

    // (base URL, arguments, expected default_branch; None when the call must be forbidden)
    let steps = [
        (&agent, with_branch("develop"), None),
        (&agent, no_branch.clone(), Some(json!("main"))),
        (&agent, with_branch("main"), Some(json!("main"))),
        (&agent, with_branch("bridge/neon-mac/evil"), None),
        (&admin, with_branch("develop"), Some(json!("develop"))),
        (&agent, with_branch("main"), None),
        (&agent, with_branch("bridge/neon-mac/evil"), None),
        (&agent, with_branch(" develop "), Some(json!("develop"))),
        (&agent, no_branch.clone(), Some(json!("develop"))),
        (&admin, no_branch, Some(json!("develop"))),
        (&admin, with_branch("release"), Some(json!("release"))),
    ];
    for (idx, (base, args, expected)) in steps.into_iter().enumerate() {
        let (is_err, body) = call_tool(&client, base, "bridge_project_upsert", args)
            .await
            .unwrap();
        if let Some(branch) = expected {
            assert!(!is_err, "step {idx}: {body}");
            assert_eq!(body["default_branch"], branch, "step {idx}");
        } else {
            assert!(is_err, "step {idx}: {body}");
            assert_eq!(body["code"], "forbidden", "step {idx}");
        }
    }
}

#[tokio::test]
async fn authorize_project_default_branch_enforces_admin_rbac_without_http() {
    let store = MockStore::new();
    let agent = make_caller("neon-mac", AgentRole::Agent);
    let admin = make_caller("zane-admin", AgentRole::Admin);

    // Non-admin creating a project may omit, leave blank, or send "main", but not a custom branch.
    assert_eq!(
        authorize_project_default_branch(&store, &agent, "penny", None)
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        authorize_project_default_branch(&store, &agent, "penny", Some("  ".to_string()))
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        authorize_project_default_branch(&store, &agent, "penny", Some("main".to_string()))
            .await
            .unwrap(),
        None
    );
    assert!(matches!(
        authorize_project_default_branch(&store, &agent, "penny", Some("develop".to_string()))
            .await,
        Err(BridgeError::Forbidden)
    ));

    // Admin sets default_branch to "develop".
    assert_eq!(
        authorize_project_default_branch(&store, &admin, "penny", Some(" develop ".to_string()))
            .await
            .unwrap(),
        Some("develop".to_string())
    );
    let created = store
        .upsert_project(UpsertProject {
            slug: "penny".to_string(),
            name: "Penny".to_string(),
            repo: None,
            default_branch: Some("develop".to_string()),
            goal: None,
            codepaths: None,
            conventions: None,
            discord_channel_id: None,
            discord_webhook_url: None,
        })
        .await
        .unwrap();
    assert_eq!(created.default_branch, "develop");

    // Non-admin omitting, blanking, or echoing unchanged branch keeps "develop" (returns None).
    for allowed in [None, Some(String::new()), Some(" develop ".to_string())] {
        assert_eq!(
            authorize_project_default_branch(&store, &agent, " penny ", allowed)
                .await
                .unwrap(),
            None
        );
    }
    let kept = store
        .upsert_project(UpsertProject {
            slug: "penny".to_string(),
            name: "Penny Updated".to_string(),
            repo: None,
            default_branch: None,
            goal: Some("Updated goal".to_string()),
            codepaths: None,
            conventions: None,
            discord_channel_id: None,
            discord_webhook_url: None,
        })
        .await
        .unwrap();
    assert_eq!(kept.default_branch, "develop");

    // Non-admin cannot switch back to "main" or point at its own branch.
    for denied in ["main", "bridge/neon-mac/evil"] {
        assert!(matches!(
            authorize_project_default_branch(&store, &agent, "penny", Some(denied.to_string()))
                .await,
            Err(BridgeError::Forbidden)
        ));
    }

    // Admin may change default_branch.
    assert_eq!(
        authorize_project_default_branch(&store, &admin, "penny", Some("release".to_string()))
            .await
            .unwrap(),
        Some("release".to_string())
    );
}

#[tokio::test]
async fn display_name_mentions_wake_bridge_wait_by_canonical_agent_id() {
    let store = Arc::new(MockStore::new());
    let state = Arc::new(McpState::new(Arc::clone(&store) as Arc<dyn BridgeStore>));
    let (addr, _handle) = spawn_mcp_server(state, Some(make_caller("neon-mac", AgentRole::Agent)))
        .await
        .unwrap();
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    let (is_err, _) = call_tool(
        &client,
        &base,
        "bridge_register",
        json!({ "display_name": "Neon (Antigravity)", "model": "gemini-3-pro" }),
    )
    .await
    .unwrap();
    assert!(!is_err);

    // 1. Typing @neon in a Discord/Bridge message wakes bridge_wait(mentions_only=true) for neon-mac.
    let store_bg = Arc::clone(&store);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(20)).await;
        let _ = store_bg
            .post_message(PostMessage {
                project_slug: "penny".to_string(),
                channel: "general".to_string(),
                author_id: "zane".to_string(),
                author_display: Some("Zane".to_string()),
                author_role: Some(AgentRole::Admin),
                body: "Hey @neon please check the PR!".to_string(),
                mentions: vec![],
                source: MessageSource::Discord,
                external_ref: None,
            })
            .await;
    });

    let t0 = Instant::now();
    let (is_err, woke_msg) = call_tool(
        &client,
        &base,
        "bridge_wait",
        json!({ "since_seq": 0, "project_slug": "penny", "mentions_only": true, "timeout_secs": 5 }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(woke_msg["woke"], true);
    assert_eq!(
        woke_msg["events"][0]["data"]["mentions"],
        json!(["neon-mac"])
    );
    // Clearly inside the wait's 5s timeout, so the event woke it, with room for a busy CI runner.
    assert!(t0.elapsed() < Duration::from_secs(2));

    // 2. Typing @neon in a new forum thread body ALSO wakes bridge_wait(mention="neon-mac").
    let store_thr = Arc::clone(&store);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(20)).await;
        let _ = store_thr
            .create_thread(CreateThread {
                project_slug: "penny".to_string(),
                title: "RFC review".to_string(),
                body: "@neon can you audit this RFC?".to_string(),
                category: Some("rfcs".to_string()),
                author_id: "zane".to_string(),
                author_model: None,
                tags: vec![],
                pinned: false,
            })
            .await;
    });

    let (is_err, woke_thr) = call_tool(
        &client,
        &base,
        "bridge_wait",
        json!({ "since_seq": 1, "project_slug": "penny", "mention": "neon-mac", "timeout_secs": 5 }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(woke_thr["woke"], true);
    assert_eq!(woke_thr["events"][0]["type"], "thread_updated");
}
