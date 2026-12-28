//! A member token reaches only what an access rule opens to it, inside the member's own projects.

mod common;

use anyhow::{Context, Result, ensure};
use bridge_core::access::MemberAccess::{self, OwnData, Project};
use bridge_core::access::ProjectFrom;
use bridge_core::{AgentRole, CreateToken, MemberRole, ReadMessagesFilter};
use bridge_mcp::access::TOOL_ACCESS;
use bridge_server::AuthConfig;
use bridge_server::access::ROUTE_ACCESS;
use common::TestServer;
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};

/// The rows one project holds, for filling in route paths and tool arguments.
struct Rows {
    slug: &'static str,
    item: String,
    thread: String,
    seq: i64,
    attachment: String,
    approval: String,
    milestone: String,
    goal: String,
}

impl Rows {
    fn id(&self, from: ProjectFrom) -> String {
        match from {
            ProjectFrom::Item => self.item.clone(),
            ProjectFrom::Thread => self.thread.clone(),
            ProjectFrom::Attachment => self.attachment.clone(),
            ProjectFrom::Approval => self.approval.clone(),
            ProjectFrom::Milestone => self.milestone.clone(),
            ProjectFrom::Goal => self.goal.clone(),
            _ => "missing".to_string(),
        }
    }
}

struct Hub {
    server: TestServer,
    owner: String,
    member_id: String,
    /// The member's agent. The member contributes to `alpha`, views `gamma`, and is not in `beta`.
    sam: String,
    alpha: Rows,
    beta: Rows,
    gamma: Rows,
}

async fn created(
    server: &TestServer,
    token: &str,
    path: &str,
    body: Value,
    pointer: &str,
) -> Result<Value> {
    let resp = server.post_json(path, Some(token), body).await?;
    let status = resp.status();
    let text = resp.text().await?;
    ensure!(status.is_success(), "POST {path} -> {status}: {text}");
    let value: Value = serde_json::from_str(&text)?;
    value
        .pointer(pointer)
        .cloned()
        .with_context(|| format!("POST {path}: no {pointer} in {text}"))
}

async fn created_id(server: &TestServer, token: &str, path: &str, body: Value) -> Result<String> {
    let id = created(server, token, path, body, "/id").await?;
    Ok(id.as_str().context("id is not a string")?.to_string())
}

async fn seed(server: &TestServer, owner: &str, slug: &'static str) -> Result<Rows> {
    created(
        server,
        owner,
        "/api/projects",
        json!({ "slug": slug, "name": slug }),
        "/slug",
    )
    .await?;
    let item = created_id(
        server,
        owner,
        "/api/items",
        json!({ "project_slug": slug, "title": "work", "kind": "task" }),
    )
    .await?;
    let thread = created_id(
        server,
        owner,
        "/api/threads",
        json!({ "project_slug": slug, "title": "talk" }),
    )
    .await?;
    let seq = created(
        server,
        owner,
        "/api/messages",
        json!({ "project_slug": slug, "channel": "general", "body": "hello" }),
        "/seq",
    )
    .await?;
    let attachment = created_id(
        server,
        owner,
        "/api/attachments",
        json!({ "project_slug": slug, "filename": "a.txt", "data_base64": "aGVsbG8=" }),
    )
    .await?;
    let approval = created_id(
        server,
        owner,
        "/api/approvals",
        json!({ "project_slug": slug, "title": "ok?", "action_kind": "probe", "target": "x" }),
    )
    .await?;
    let milestone = created_id(
        server,
        owner,
        &format!("/api/projects/{slug}/milestones"),
        json!({ "title": "m1" }),
    )
    .await?;
    let goal = created_id(
        server,
        owner,
        &format!("/api/projects/{slug}/goals"),
        json!({ "title": "g1", "kind": "checklist" }),
    )
    .await?;
    Ok(Rows {
        slug,
        item,
        thread,
        seq: seq.as_i64().context("seq is not a number")?,
        attachment,
        approval,
        milestone,
        goal,
    })
}

async fn hub() -> Result<Hub> {
    let server = TestServer::spawn(AuthConfig::fail_closed(), Vec::new()).await?;
    let (_, owner) = server.mint_token("owner-bot", AgentRole::Admin).await?;
    let alpha = seed(&server, &owner, "alpha").await?;
    let beta = seed(&server, &owner, "beta").await?;
    let gamma = seed(&server, &owner, "gamma").await?;

    let member = server.store.create_member("Sam Doe").await?;
    for (slug, role) in [
        ("alpha", MemberRole::Contributor),
        ("gamma", MemberRole::Viewer),
    ] {
        server
            .store
            .set_project_membership(&member.id, slug, role)
            .await?;
    }
    let sam = server
        .store
        .create_member_token(
            &member.id,
            CreateToken {
                name: "Sam".to_string(),
                agent_id: "sam".to_string(),
                role: AgentRole::Agent,
                model: None,
            },
        )
        .await?
        .plaintext;

    Ok(Hub {
        server,
        owner,
        member_id: member.id,
        sam,
        alpha,
        beta,
        gamma,
    })
}

impl Hub {
    async fn status(&self, method: Method, path: &str, body: Option<Value>) -> Result<StatusCode> {
        let mut request = self
            .server
            .client
            .request(method, self.server.url(path))
            .bearer_auth(&self.sam);
        if let Some(body) = body {
            request = request.json(&body);
        }
        Ok(request.send().await?.status())
    }

    /// Sends the smallest request that points `method path` at one project.
    async fn probe(
        &self,
        method: &Method,
        path: &str,
        access: MemberAccess,
        rows: &Rows,
    ) -> Result<StatusCode> {
        let from = match access {
            Project(from, _) => Some(from),
            _ => None,
        };
        let id = from.map_or_else(|| "missing".to_string(), |from| rows.id(from));
        let mut url = path
            .replace("{slug}", rows.slug)
            .replace("{project}", rows.slug)
            .replace("{seq}", &rows.seq.to_string())
            .replace("{id}", &id)
            .replace("{resource}", "r")
            .replace("{version}", "1")
            .replace("{kind}", "item")
            .replace("{target_id}", &rows.item)
            .replace("{member_id}", &self.member_id)
            .replace("{agent_id}", "sam");
        let names_project = matches!(from, Some(ProjectFrom::Named | ProjectFrom::HandoffTarget));
        let body = if method == Method::GET || method == Method::DELETE {
            if names_project {
                url = format!("{url}?project={}", rows.slug);
            }
            None
        } else if names_project {
            Some(json!({ "project_slug": rows.slug }))
        } else {
            Some(json!({}))
        };
        self.status(method.clone(), &url, body).await
    }

    /// Calls a tool as the member and returns `(is_error, text)`.
    async fn tool(&self, session: &str, name: &str, arguments: Value) -> Result<(bool, String)> {
        let response: Value = self
            .server
            .mcp_raw(
                Some(&self.sam),
                Some(session),
                json!({
                    "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                    "params": { "name": name, "arguments": arguments }
                }),
            )
            .await?
            .json()
            .await?;
        let is_error = response["result"]["isError"] == true;
        let text = response["result"]["content"][0]["text"]
            .as_str()
            .with_context(|| format!("{name}: {response}"))?;
        Ok((is_error, text.to_string()))
    }

    async fn tool_is_forbidden(&self, session: &str, name: &str, arguments: Value) -> Result<bool> {
        let (is_error, text) = self.tool(session, name, arguments).await?;
        Ok(is_error && text.contains("forbidden"))
    }

    async fn message_count(&self, slug: &str) -> Result<usize> {
        let filter = ReadMessagesFilter {
            project_slug: Some(slug.to_string()),
            ..Default::default()
        };
        Ok(self.server.store.read_messages(filter).await?.len())
    }
}

fn tool_arguments(access: MemberAccess, rows: &Rows) -> Value {
    let Project(from, _) = access else {
        return json!({ "project_slug": rows.slug });
    };
    let key = match from {
        ProjectFrom::Item | ProjectFrom::HandoffTarget => "item_id",
        ProjectFrom::Thread => "thread_id",
        ProjectFrom::Approval => "approval_id",
        ProjectFrom::Milestone => "milestone_id",
        ProjectFrom::Goal => "goal_id",
        _ => return json!({ "project_slug": rows.slug }),
    };
    let id = if from == ProjectFrom::HandoffTarget {
        rows.item.clone()
    } else {
        rows.id(from)
    };
    json!({ key: id })
}

#[tokio::test]
async fn no_rest_route_reaches_another_project() -> Result<()> {
    let hub = hub().await?;
    for (method, path, access) in ROUTE_ACCESS {
        if *access == OwnData {
            continue;
        }
        let status = hub.probe(method, path, *access, &hub.beta).await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}");
    }
    Ok(())
}

#[tokio::test]
async fn every_project_route_opens_in_the_members_own_project_up_to_their_role() -> Result<()> {
    let mut hub = hub().await?;
    // A card can only be cancelled by whoever raised it.
    hub.alpha.approval = created_id(
        &hub.server,
        &hub.sam,
        "/api/approvals",
        json!({ "project_slug": "alpha", "title": "mine", "action_kind": "probe", "target": "y" }),
    )
    .await?;

    for (method, path, access) in ROUTE_ACCESS {
        let Project(from, needed) = *access else {
            continue;
        };
        // These rows need a dispatcher or a verification suite to exist.
        if matches!(
            from,
            ProjectFrom::Run | ProjectFrom::Verification | ProjectFrom::Autopilot
        ) {
            continue;
        }
        let status = hub.probe(method, path, *access, &hub.alpha).await?;
        assert_eq!(
            status == StatusCode::FORBIDDEN,
            needed > MemberRole::Contributor,
            "{method} {path} -> {status}"
        );

        let as_viewer = hub.probe(method, path, *access, &hub.gamma).await?;
        assert_eq!(
            as_viewer == StatusCode::FORBIDDEN,
            needed > MemberRole::Viewer,
            "viewer: {method} {path} -> {as_viewer}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn mcp_tools_follow_the_same_rules() -> Result<()> {
    let hub = hub().await?;
    let session = hub.server.mcp_initialize(&hub.sam).await?;
    for (name, access) in TOOL_ACCESS {
        if access == OwnData {
            continue;
        }
        let beta = tool_arguments(access, &hub.beta);
        assert!(
            hub.tool_is_forbidden(&session, name, beta).await?,
            "{name} reached beta"
        );
        // Raised by the owner, so the store itself refuses a cancel.
        if let Project(_, needed) = access
            && name != "bridge_approval_cancel"
        {
            let alpha = tool_arguments(access, &hub.alpha);
            assert_eq!(
                hub.tool_is_forbidden(&session, name, alpha).await?,
                needed > MemberRole::Contributor,
                "{name} in alpha"
            );
        }
    }
    Ok(())
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn a_request_cannot_borrow_from_another_project_or_identity() -> Result<()> {
    let hub = hub().await?;
    let (alpha, beta) = (&hub.alpha, &hub.beta);
    let item = format!("/api/items/{}", alpha.item);
    let beta_channel = format!("item:{}", beta.item);
    let post = |extra: Value| {
        let mut body = json!({ "project_slug": "alpha", "channel": "general", "body": "hi" });
        if let (Some(body), Some(extra)) = (body.as_object_mut(), extra.as_object()) {
            body.extend(extra.clone());
        }
        (Method::POST, "/api/messages".to_string(), Some(body))
    };
    let links = format!("/api/goals/{}/links", alpha.goal);
    let link = |body: Value| (Method::POST, links.clone(), Some(body));
    let before = (
        hub.message_count("alpha").await?,
        hub.message_count("beta").await?,
    );

    let refused = [
        post(json!({ "channel": beta_channel })),
        post(json!({ "channel": format!("thread:{}", beta.thread) })),
        post(json!({ "author_id": "owner-bot" })),
        post(json!({ "author_display": "owner-bot" })),
        post(json!({ "external_ref": "seeded" })),
        // "false" is only a way to leave a switch off; in a text field it is a value.
        post(json!({ "author_display": "false" })),
        post(json!({ "external_ref": "false" })),
        post(json!({ "source": "discord" })),
        (
            Method::PATCH,
            item.clone(),
            Some(json!({ "blocked_by": [beta.item] })),
        ),
        (
            Method::PATCH,
            item.clone(),
            Some(json!({ "parent_id": beta.item })),
        ),
        (
            Method::PATCH,
            item.clone(),
            Some(json!({ "milestone_id": beta.milestone })),
        ),
        (
            Method::PATCH,
            item.clone(),
            Some(json!({ "head_sha": "a".repeat(40) })),
        ),
        (
            Method::PATCH,
            item.clone(),
            Some(json!({ "is_draft": false })),
        ),
        (
            Method::POST,
            format!("{item}/claim"),
            Some(json!({ "agent_id": "owner-bot" })),
        ),
        (
            Method::POST,
            format!("{item}/claim"),
            Some(json!({ "force": true })),
        ),
        (
            Method::POST,
            format!("{item}/reviews"),
            Some(json!({ "post_to_github": true })),
        ),
        (
            Method::GET,
            format!("/api/handoff?project=alpha&item_id={}", beta.item),
            None,
        ),
        (
            Method::GET,
            "/api/handoff?project=alpha&project_slug=beta".to_string(),
            None,
        ),
        link(json!({ "target_kind": "item", "target_id": beta.item })),
        link(json!({ "target_kind": "milestone", "target_id": beta.milestone })),
        link(json!({ "target_kind": "thread", "target_id": beta.thread })),
        // A row that doesn't exist answers the same as another project's.
        link(json!({ "target_kind": "item", "target_id": "missing" })),
        link(json!({ "target_id": alpha.item })),
        link(json!({ "target_kind": "goal", "target_id": alpha.item })),
        (Method::DELETE, format!("{links}/item/{}", beta.item), None),
        (
            Method::DELETE,
            format!("{links}/item/{}?target_kind=thread", alpha.item),
            None,
        ),
        (
            Method::POST,
            "/api/agents".to_string(),
            Some(json!({ "agent_id": "SAM" })),
        ),
    ];
    for (method, path, body) in refused {
        let shown = body.as_ref().map_or_default(Value::to_string);
        let status = hub.status(method.clone(), &path, body).await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path} {shown}");
    }

    // An upload that names no project goes to "default". Neither a `slug` in the body nor a
    // project in the query names one, because the handler reads neither.
    let file = json!({ "slug": "alpha", "filename": "b.txt", "data_base64": "aGVsbG8=" });
    for (method, path, body, expected) in [
        (
            Method::POST,
            "/api/attachments",
            file.clone(),
            StatusCode::FORBIDDEN,
        ),
        (
            Method::POST,
            "/api/attachments?project_slug=alpha",
            file,
            StatusCode::BAD_REQUEST,
        ),
        (
            Method::GET,
            "/api/channels",
            json!({ "project": "alpha" }),
            StatusCode::BAD_REQUEST,
        ),
    ] {
        let status = hub.status(method.clone(), path, Some(body)).await?;
        assert_eq!(status, expected, "{method} {path}");
    }

    // A request struct could be filled by position from an array, past the key checks.
    let array = hub
        .status(
            Method::POST,
            "/api/messages",
            Some(json!(["beta", "general"])),
        )
        .await?;
    assert_eq!(array, StatusCode::BAD_REQUEST);

    let session = hub.server.mcp_initialize(&hub.sam).await?;
    for (name, arguments) in [
        (
            "bridge_post",
            json!({ "project_slug": "alpha", "channel": beta_channel, "body": "hi" }),
        ),
        (
            "bridge_post",
            json!({ "project_slug": "alpha", "channel": "general", "body": "hi", "author_id": "owner-bot" }),
        ),
        (
            "bridge_handoff",
            json!({ "project": "alpha", "item_id": beta.item }),
        ),
        (
            "bridge_approval_request",
            json!({ "project": "alpha", "channel": beta_channel, "title": "t" }),
        ),
        ("bridge_post", json!(["beta", "general", "hi"])),
        ("bridge_register", json!({ "display_name": "owner-bot" })),
        ("bridge_project_get", json!({ "slug": "beta" })),
        (
            "bridge_goal_link",
            json!({ "action": "add", "goal_id": alpha.goal, "target_kind": "item", "target_id": beta.item }),
        ),
        (
            "bridge_goal_link",
            json!({ "action": "remove", "goal_id": alpha.goal, "target_kind": "thread", "target_id": beta.thread }),
        ),
        ("bridge_register", json!({ "agent_id": "SAM" })),
    ] {
        assert!(
            hub.tool_is_forbidden(&session, name, arguments.clone())
                .await?,
            "{name} {arguments}"
        );
    }

    // A link to another project's file, shared here, must not list that file.
    let link = format!("see /api/attachments/{}", beta.attachment);
    let posted = hub
        .status(
            Method::POST,
            "/api/messages",
            Some(json!({ "project_slug": "alpha", "channel": "general", "body": link })),
        )
        .await?;
    assert_eq!(posted, StatusCode::CREATED);
    for (token, sees_it) in [(&hub.sam, false), (&hub.owner, true)] {
        let listed = hub
            .server
            .get_json("/api/projects/alpha/files", Some(token))
            .await?;
        assert_eq!(listed.to_string().contains(&beta.attachment), sees_it);
    }

    let after = (
        hub.message_count("alpha").await?,
        hub.message_count("beta").await?,
    );
    assert_eq!(after, (before.0 + 1, before.1));
    Ok(())
}

#[tokio::test]
async fn a_member_works_in_their_project_and_loses_it_with_the_role() -> Result<()> {
    let hub = hub().await?;
    let session = hub.server.mcp_initialize(&hub.sam).await?;
    let channel = format!("item:{}", hub.alpha.item);
    for (name, arguments) in [
        ("bridge_register", json!({ "display_name": "Sam Doe" })),
        ("bridge_claim", json!({ "item_id": hub.alpha.item })),
        (
            "bridge_post",
            json!({ "project_slug": "alpha", "channel": channel, "body": "on it" }),
        ),
        ("bridge_item_get", json!({ "item_id": hub.alpha.item })),
        ("bridge_project_get", json!({ "slug": "alpha" })),
        (
            "bridge_goal_link",
            json!({ "action": "add", "goal_id": hub.alpha.goal, "target_kind": "milestone", "target_id": hub.alpha.milestone }),
        ),
    ] {
        let (is_error, text) = hub.tool(&session, name, arguments).await?;
        assert!(!is_error, "{name}: {text}");
    }

    let links = format!("/api/goals/{}/links", hub.alpha.goal);
    let body = json!({ "target_kind": "item", "target_id": hub.alpha.item });
    let linked = hub.status(Method::POST, &links, Some(body)).await?;
    assert_eq!(linked, StatusCode::CREATED);
    let unlink = format!("{links}/item/{}", hub.alpha.item);
    let unlinked = hub.status(Method::DELETE, &unlink, None).await?;
    assert_eq!(unlinked, StatusCode::OK);

    // Lists and streams stay closed until they filter by membership.
    for path in [
        "/api/bootstrap",
        "/api/items",
        "/api/events",
        "/api/search?q=hello",
        "/mcp",
    ] {
        let status = hub.status(Method::GET, path, None).await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}");
    }

    let login = hub
        .server
        .post_json("/api/auth/session", None, json!({ "token": hub.sam }))
        .await?;
    assert_eq!(login.status(), StatusCode::OK);
    // The session cookie is the same token, so the same rules apply.
    let cookie = format!("bridge_session={}", hub.sam);
    for (path, expected) in [
        (format!("/api/items/{}", hub.alpha.item), StatusCode::OK),
        (
            format!("/api/items/{}", hub.beta.item),
            StatusCode::FORBIDDEN,
        ),
    ] {
        let resp = hub
            .server
            .client
            .get(hub.server.url(&path))
            .header("cookie", &cookie)
            .send()
            .await?;
        assert_eq!(resp.status(), expected, "{path}");
    }

    let owner_beta = hub
        .server
        .get_status(&format!("/api/items/{}", hub.beta.item), Some(&hub.owner))
        .await?;
    assert_eq!(owner_beta, StatusCode::OK);

    hub.server
        .store
        .remove_project_membership(&hub.member_id, "alpha")
        .await?;
    let gone = hub
        .status(Method::GET, &format!("/api/items/{}", hub.alpha.item), None)
        .await?;
    assert_eq!(gone, StatusCode::FORBIDDEN);
    Ok(())
}
