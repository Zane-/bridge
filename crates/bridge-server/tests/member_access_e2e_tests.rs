//! Member tokens are refused on every authenticated surface until project access rules exist.

mod common;

use anyhow::Result;
use bridge_core::{AgentRole, CreateToken};
use bridge_server::AuthConfig;
use common::TestServer;
use reqwest::StatusCode;
use serde_json::json;

#[tokio::test]
async fn member_tokens_are_refused_on_rest_mcp_and_session_login() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::fail_closed(), Vec::new()).await?;
    let (_, owner) = server.mint_token("owner-bot", AgentRole::Agent).await?;
    let member = server.store.create_member("Sam").await?;
    let token = server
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

    let rest = server.get("/api/projects", Some(&token)).await?;
    assert_eq!(rest.status(), StatusCode::FORBIDDEN);
    let mcp = server
        .post_status(
            "/mcp",
            Some(&token),
            json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }),
        )
        .await?;
    assert_eq!(mcp, StatusCode::FORBIDDEN);
    let session = server
        .post_json("/api/auth/session", None, json!({ "token": token }))
        .await?;
    assert_eq!(session.status(), StatusCode::FORBIDDEN);
    assert!(!session.headers().contains_key("set-cookie"));
    // A member who sets the session cookie by hand gets no further.
    let cookie = server
        .client
        .get(server.url("/api/projects"))
        .header("cookie", format!("bridge_session={token}"))
        .send()
        .await?;
    assert_eq!(cookie.status(), StatusCode::FORBIDDEN);

    let owner_rest = server.get("/api/projects", Some(&owner)).await?;
    assert_eq!(owner_rest.status(), StatusCode::OK);
    Ok(())
}
