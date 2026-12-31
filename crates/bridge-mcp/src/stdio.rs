//! Line-delimited JSON-RPC stdio-to-HTTP bridge for MCP clients (e.g. Antigravity, Cursor).

use std::time::Duration;

use bridge_core::{BridgeError, BridgeResult};
use reqwest::StatusCode;
use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tracing::warn;

use crate::protocol::{
    ERR_AUTH, ERR_TRANSPORT, JsonRpcResponse, MCP_PROTOCOL_VERSION, MCP_SESSION_HEADER,
    MCP_SESSION_HEADER_LOWER, SERVER_VERSION,
};

const CONNECT_TIMEOUT_SECS: u64 = 15;
const REQUEST_TIMEOUT_SECS: u64 = 330;
const CLOSE_TIMEOUT_SECS: u64 = 3;

/// Normalizes a hub base URL to the `/mcp` endpoint path.
#[must_use]
pub(crate) fn mcp_endpoint_url(hub_url: &str) -> String {
    let trimmed = hub_url.trim().trim_end_matches('/');
    if trimmed.ends_with("/mcp") {
        trimmed.to_string()
    } else {
        format!("{trimmed}/mcp")
    }
}

/// Runs the MCP stdio bridge using process `stdin` and `stdout`, forwarding each
/// line-delimited JSON-RPC frame to `<hub_url>/mcp`.
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] if `hub_url` is empty, or [`BridgeError::Connector`]
/// if the HTTP client fails to initialize or reading/writing stdio fails.
pub async fn run_stdio_bridge(hub_url: String, token: Option<String>) -> BridgeResult<()> {
    let reader = BufReader::new(tokio::io::stdin());
    let writer = tokio::io::stdout();
    run_stdio_bridge_with_io(hub_url, token, reader, writer).await
}

/// Runs the MCP stdio bridge over custom async `reader` and `writer` streams.
///
/// Tracks the `Mcp-Session-Id` header across requests, injects `Authorization: Bearer <token>`
/// when configured, skips empty/202 notification responses, and sends a best-effort
/// `DELETE /mcp` session close on EOF.
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] if `hub_url` is empty, or [`BridgeError::Connector`]
/// if HTTP client setup or stdio I/O fails.
pub async fn run_stdio_bridge_with_io<R, W>(
    hub_url: String,
    token: Option<String>,
    mut reader: R,
    mut writer: W,
) -> BridgeResult<()>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let hub_trimmed = hub_url.trim();
    if hub_trimmed.is_empty() {
        return Err(BridgeError::InvalidInput(
            "hub_url must not be empty".to_string(),
        ));
    }

    let endpoint = mcp_endpoint_url(hub_trimmed);
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(CONNECT_TIMEOUT_SECS))
        .timeout(Duration::from_secs(REQUEST_TIMEOUT_SECS))
        .build()
        .map_err(|err| BridgeError::Connector(format!("failed to build HTTP client: {err}")))?;

    let cleaned_token = token.and_then(|t| {
        let trimmed = t.trim().to_string();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed)
        }
    });

    let mut session_id: Option<String> = None;
    let mut line = String::new();

    loop {
        line.clear();
        let bytes_read = reader
            .read_line(&mut line)
            .await
            .map_err(|err| BridgeError::Connector(format!("stdin read error: {err}")))?;
        if bytes_read == 0 {
            break;
        }

        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        forward_line(
            &client,
            &endpoint,
            cleaned_token.as_deref(),
            &mut session_id,
            trimmed,
            &mut writer,
        )
        .await?;
    }

    if let Some(sid) = session_id {
        let mut del = client
            .delete(&endpoint)
            .timeout(Duration::from_secs(CLOSE_TIMEOUT_SECS))
            .header(MCP_SESSION_HEADER, sid);
        if let Some(ref tok) = cleaned_token {
            del = del.bearer_auth(tok);
        }
        let _ = del.send().await;
    }

    Ok(())
}

async fn forward_line<W: AsyncWrite + Unpin>(
    client: &reqwest::Client,
    endpoint: &str,
    token: Option<&str>,
    session_id: &mut Option<String>,
    trimmed: &str,
    writer: &mut W,
) -> BridgeResult<()> {
    let request_id = extract_request_id(trimmed);
    let is_init = is_initialize_request(trimmed);
    for attempt in 0..2 {
        let sent_session = session_id.is_some();
        let mut req_builder = client
            .post(endpoint)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream")
            .body(trimmed.to_string());

        if let Some(tok) = token {
            req_builder = req_builder.bearer_auth(tok);
        }
        if let Some(sid) = session_id.as_deref() {
            req_builder = req_builder.header(MCP_SESSION_HEADER, sid);
        }

        let response = match req_builder.send().await {
            Ok(resp) => resp,
            Err(err) => {
                warn!(error = %err, "MCP stdio bridge request failed");
                if let Some(id) = request_id {
                    let err_resp = JsonRpcResponse::err(
                        Some(id),
                        ERR_TRANSPORT,
                        format!("hub request failed: {err}"),
                    );
                    write_json_rpc_line(writer, &err_resp).await?;
                }
                return Ok(());
            }
        };

        let mut got_new_sid = false;
        if let Some(sid_val) = response
            .headers()
            .get(MCP_SESSION_HEADER_LOWER)
            .and_then(|v| v.to_str().ok())
            .filter(|s| !s.is_empty())
        {
            *session_id = Some(sid_val.to_string());
            got_new_sid = true;
        }

        let status = response.status();
        if status == StatusCode::NOT_FOUND && !got_new_sid {
            *session_id = None;
            if attempt == 0
                && sent_session
                && !is_init
                && let Some(new_sid) = reinitialize_session(client, endpoint, token).await
            {
                *session_id = Some(new_sid);
                continue;
            }
        }
        if status == StatusCode::ACCEPTED || status == StatusCode::NO_CONTENT {
            return Ok(());
        }

        let body_text = match response.text().await {
            Ok(text) => text,
            Err(err) => {
                if let Some(id) = request_id {
                    let err_resp = JsonRpcResponse::err(
                        Some(id),
                        ERR_TRANSPORT,
                        format!("failed to read hub response: {err}"),
                    );
                    write_json_rpc_line(writer, &err_resp).await?;
                }
                return Ok(());
            }
        };

        let body_trimmed = body_text.trim();
        if body_trimmed.is_empty() {
            return Ok(());
        }

        if status.is_success() || looks_like_json_rpc(body_trimmed) {
            let single_line = compact_single_line(body_trimmed);
            write_raw_line(writer, &single_line).await?;
        } else if let Some(id) = request_id {
            let code = if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
                ERR_AUTH
            } else {
                ERR_TRANSPORT
            };
            let err_resp = JsonRpcResponse::err(
                Some(id),
                code,
                format!("hub returned HTTP {}: {body_trimmed}", status.as_u16()),
            );
            write_json_rpc_line(writer, &err_resp).await?;
        }
        return Ok(());
    }

    Ok(())
}

async fn reinitialize_session(
    client: &reqwest::Client,
    endpoint: &str,
    token: Option<&str>,
) -> Option<String> {
    let init_body = json!({
        "jsonrpc": "2.0",
        "id": "bridge-stdio-reinit",
        "method": "initialize",
        "params": {
            "protocolVersion": MCP_PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": { "name": "bridge-mcp-stdio", "version": SERVER_VERSION }
        }
    });
    let mut init_req = client
        .post(endpoint)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .json(&init_body);
    if let Some(tok) = token {
        init_req = init_req.bearer_auth(tok);
    }
    let resp = init_req.send().await.ok()?;
    if !resp.status().is_success() {
        warn!(status = %resp.status(), "MCP stdio bridge session reinitialization failed");
        return None;
    }
    let new_sid = resp
        .headers()
        .get(MCP_SESSION_HEADER_LOWER)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)?;

    let mut ack_req = client
        .post(endpoint)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header(MCP_SESSION_HEADER, &new_sid)
        .json(&json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized",
            "params": {}
        }));
    if let Some(tok) = token {
        ack_req = ack_req.bearer_auth(tok);
    }
    let _ = ack_req.send().await;
    Some(new_sid)
}

fn is_initialize_request(raw: &str) -> bool {
    serde_json::from_str::<Value>(raw)
        .ok()
        .and_then(|v| {
            v.get("method")
                .and_then(Value::as_str)
                .map(|m| m == "initialize")
        })
        .unwrap_or(false)
}

fn extract_request_id(raw: &str) -> Option<Value> {
    serde_json::from_str::<Value>(raw)
        .ok()
        .and_then(|v| v.get("id").cloned())
        .filter(|id| !id.is_null())
}

fn looks_like_json_rpc(raw: &str) -> bool {
    serde_json::from_str::<Value>(raw)
        .ok()
        .and_then(|v| v.get("jsonrpc").and_then(Value::as_str).map(str::to_string))
        .is_some()
}

fn compact_single_line(raw: &str) -> String {
    match serde_json::from_str::<Value>(raw) {
        Ok(val) => serde_json::to_string(&val).unwrap_or_else(|_| strip_newlines(raw)),
        Err(_) => strip_newlines(raw),
    }
}

fn strip_newlines(raw: &str) -> String {
    raw.replace(['\r', '\n'], " ")
}

async fn write_json_rpc_line<W: AsyncWrite + Unpin>(
    writer: &mut W,
    response: &JsonRpcResponse,
) -> BridgeResult<()> {
    let encoded = serde_json::to_string(response)
        .map_err(|err| BridgeError::Connector(format!("failed to serialize response: {err}")))?;
    write_raw_line(writer, &encoded).await
}

async fn write_raw_line<W: AsyncWrite + Unpin>(writer: &mut W, line: &str) -> BridgeResult<()> {
    writer
        .write_all(line.as_bytes())
        .await
        .map_err(|err| BridgeError::Connector(format!("stdout write error: {err}")))?;
    writer
        .write_all(b"\n")
        .await
        .map_err(|err| BridgeError::Connector(format!("stdout newline write error: {err}")))?;
    writer
        .flush()
        .await
        .map_err(|err| BridgeError::Connector(format!("stdout flush error: {err}")))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::mcp_endpoint_url;

    #[test]
    fn normalizes_hub_url_to_single_mcp_path() {
        assert_eq!(
            mcp_endpoint_url("http://127.0.0.1:8420"),
            "http://127.0.0.1:8420/mcp"
        );
        assert_eq!(
            mcp_endpoint_url("http://127.0.0.1:8420/"),
            "http://127.0.0.1:8420/mcp"
        );
        assert_eq!(
            mcp_endpoint_url("http://127.0.0.1:8420/mcp"),
            "http://127.0.0.1:8420/mcp"
        );
        assert_eq!(
            mcp_endpoint_url("https://hub.example.com/mcp/"),
            "https://hub.example.com/mcp"
        );
    }
}
