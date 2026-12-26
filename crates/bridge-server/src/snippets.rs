//! Copy-pasteable MCP client and remote tunnel configuration snippets.

use serde::{Deserialize, Serialize};
use serde_json::json;

/// One copyable client or tunnel snippet displayed in the Web UI and CLI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigSnippet {
    /// Stable tab identifier (e.g. `"claude-code"`, `"antigravity"`, `"codex"`, `"tunnel"`).
    pub id: String,
    /// Human-readable snippet title.
    pub title: String,
    /// Highlight / syntax language tag (`"json"`, `"toml"`, `"bash"`).
    pub language: String,
    /// Short setup instructions shown above the code block.
    pub description: String,
    /// Copy-pasteable configuration text.
    pub code: String,
}

/// Envelope returned by `GET /api/config-snippets`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigSnippetsResponse {
    /// Normalized hub base URL used to render the snippets.
    pub hub_url: String,
    /// Active project slug used in example environment variables.
    pub project: String,
    /// Ordered list of snippets for all supported clients and tunnels.
    pub snippets: Vec<ConfigSnippet>,
}

/// Builds copy-pasteable MCP and tunnel configuration snippets for `hub_url` and `project`.
#[must_use]
pub fn build_config_snippets(
    hub_url: &str,
    project_slug: Option<&str>,
    token_placeholder: Option<&str>,
) -> ConfigSnippetsResponse {
    let base = hub_url.trim().trim_end_matches('/');
    let base = if base.is_empty() {
        "http://127.0.0.1:7777"
    } else {
        base
    };
    let project = project_slug
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("my-app");
    let token_val = token_placeholder
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("<paste-bridge-token>");
    let auth_header_val = if token_placeholder.is_some() {
        format!("Bearer {token_val}")
    } else {
        "Bearer ${BRIDGE_TOKEN}".to_string()
    };

    let claude_json = serde_json::to_string_pretty(&json!({
        "mcpServers": {
            "bridge": {
                "type": "http",
                "url": format!("{base}/mcp"),
                "headers": {
                    "Authorization": auth_header_val,
                }
            }
        }
    }))
    .unwrap_or_default();

    let antigravity_json = serde_json::to_string_pretty(&json!({
        "mcpServers": {
            "bridge": {
                "command": "bridge",
                "args": ["mcp-stdio", "--hub", base],
                "env": {
                    "BRIDGE_TOKEN": token_val,
                    "BRIDGE_PROJECT": project,
                }
            }
        }
    }))
    .unwrap_or_default();

    let codex_toml = format!(
        "[mcp_servers.bridge]\ncommand = \"bridge\"\nargs = [\"mcp-stdio\", \"--hub\", \"{base}\"]\n\n[mcp_servers.bridge.env]\nBRIDGE_TOKEN = \"{token_val}\"\nBRIDGE_PROJECT = \"{project}\""
    );

    let tunnel_bash = format!(
        "# 1. Mint a scoped bearer token (never use --dev-no-auth on remote hubs)\n\
         bridge token create --agent alice --role admin --name remote-operator\n\n\
         # 2a. Tailscale Serve (private tailnet HTTPS)\n\
         tailscale serve --bg {base}\n\n\
         # 2b. Cloudflare Quick Tunnel (temporary public HTTPS for Claude Cloud)\n\
         cloudflared tunnel --url {base}\n\n\
         # 3. Verify health over the tunnel (public endpoint)\n\
         curl -fsS https://<your-tunnel-host>/health"
    );

    let snippets = vec![
        ConfigSnippet {
            id: "claude-code".to_string(),
            title: "Claude Code (Streamable HTTP)".to_string(),
            language: "json".to_string(),
            description: "Add to ~/.claude.json or .mcp.json to connect Claude Code directly over Streamable HTTP.".to_string(),
            code: claude_json,
        },
        ConfigSnippet {
            id: "antigravity".to_string(),
            title: "Antigravity (stdio bridge)".to_string(),
            language: "json".to_string(),
            description: "Configure Antigravity MCP servers using the built-in `bridge mcp-stdio` bridge.".to_string(),
            code: antigravity_json,
        },
        ConfigSnippet {
            id: "codex".to_string(),
            title: "Codex CLI".to_string(),
            language: "toml".to_string(),
            description: "Add to ~/.codex/config.toml to connect Codex CLI through `bridge mcp-stdio`.".to_string(),
            code: codex_toml,
        },
        ConfigSnippet {
            id: "tunnel".to_string(),
            title: "Remote Tunnel (Cloudflare / Tailscale)".to_string(),
            language: "bash".to_string(),
            description: "Expose a local Bridge hub securely over HTTPS with bearer token authentication.".to_string(),
            code: tunnel_bash,
        },
    ];

    ConfigSnippetsResponse {
        hub_url: base.to_string(),
        project: project.to_string(),
        snippets,
    }
}
