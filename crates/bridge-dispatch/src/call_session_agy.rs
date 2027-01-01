//! An Antigravity ACP process (`agy acp`) kept running for one agent in one voice call.
//!
//! A configured model is selected with ACP `session/set_model`, since `agy acp` has no `--model`.
//!
//! Verified on `agy` 1.6.1 (`docs/voice-0c-antigravity.md`):
//! 1. Runs in a fresh empty temporary `cwd` (never a repo checkout, because
//!    `<cwd>/.agents/mcp_config.json` and `<cwd>/.agents/hooks.json` still load even with
//!    `--include-default-customizations=false`).
//! 2. Uses a fresh `--gemini-dir <tmp>` carrying defense-in-depth `settings.json` (mode `0600`).
//! 3. Defines `.agents/agents/bridge-call/agent.md` with `tools: []` and **no `mcpServers:` key**
//!    (setting `mcpServers:` in `agent.md` silently restored the full default toolset on 1.6.1).
//! 4. Injects the single-project `bcall_` HTTP MCP server strictly via ACP
//!    `session/new.mcpServers`.
//! 5. Gates every `session/request_permission` call host-side: only `call_mcp_tool` targeting
//!    `bridge-call` with a tool in [`bridge_core::CALL_SESSION_TOOLS`] or
//!    [`bridge_core::CALL_ACTION_TOOLS`] is approved, and the hub refuses the latter unless the
//!    call has actions on. Any other tool reaching `status == "completed"` ends the session
//!    immediately.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use bridge_core::{CALL_ACTION_TOOLS, CALL_SESSION_TOOLS, redact_known_credentials};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use uuid::Uuid;

use crate::call_session::{CallReply, CallSessionConfig};
use crate::driver::{
    CommandSpec, DriverError, build_spawn_command, read_bounded, terminate_process_group,
    wait_for_cancel,
};

/// Custom agent name written under `<temp_ws>/.agents/agents/bridge-call/agent.md`.
const AGENT_NAME: &str = "bridge-call";

/// MCP server name injected strictly via ACP `session/new.mcpServers`.
const CALL_MCP_SERVER_NAME: &str = "bridge-call";

/// What every call credential starts with. An agent's own token opens far more.
const CALL_TOKEN_PREFIX: &str = "bcall_";

/// Maximum time to wait for each handshake request.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(20);

/// Longest piece of stderr or CLI error text kept in an error.
const ERROR_CHARS: usize = 400;

/// Longest JSON-RPC error written to the log.
const LOGGED_ERROR_CHARS: usize = 4000;

/// How long the stderr of a process that has exited is waited for.
const STDERR_GRACE: Duration = Duration::from_secs(2);

/// Defense-in-depth denial list written into `<tmp>/.gemini/antigravity-cli/settings.json`.
const DENIED_RULES: &[&str] = &[
    "write_file(*)",
    "read_file(*)",
    "read_file(**)",
    "read_file(/*)",
    "read_file(/**)",
    "mcp(bridge/*)",
    "mcp(bridge-dispatched/*)",
    "mcp(bridge-dispatched-edit/*)",
    "mcp(bridge-dispatched/bridge_post)",
    "mcp(bridge-dispatched/bridge_ack)",
    "mcp(bridge-dispatched/bridge_typing)",
    "browser_subagent",
    "invoke_subagent",
    "define_subagent",
    "manage_subagents",
    "manage_task",
    "send_message",
    "run_workflow",
    "swarm",
    "schedule",
    "read_url(*)",
    "execute_url(*)",
    "download_url(*)",
    "command(git log --output)",
    "command(git show --output)",
    "command(git diff --output)",
    "command(git diff --no-index)",
    "command(bash)",
    "command(sh)",
    "command(cat)",
    "command(gh pr merge)",
    "command(launchctl)",
    "command(rm -rf)",
];

#[derive(Debug)]
struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn create(prefix: &str) -> Result<Self, DriverError> {
        let dir = std::env::temp_dir().join(format!("{prefix}-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).map_err(|source| DriverError::Io {
            context: format!("create temp dir '{}'", dir.display()),
            source,
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
        }
        Ok(Self(dir))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Writes the isolated `agent.md` profile: `tools: []` and deliberately NO `mcpServers:` key.
fn agent_markdown() -> String {
    format!(
        "---\n\
name: {AGENT_NAME}\n\
description: Read-only voice call session (MCP-only)\n\
mainAgent: true\n\
subagent: false\n\
excludeDefaultComponents: true\n\
commandExecutionPolicy: sandbox\n\
tools: []\n\
---\n\
You are a voice call session. Answer concisely in plain spoken sentences, replying directly \
with text. Only call tools that post or change something when a turn says actions are on.\n"
    )
}

/// Builds the defense-in-depth settings JSON stored inside the isolated `--gemini-dir`.
fn call_settings_json() -> String {
    json!({
        "agentMode": "",
        "toolPermission": "request-review",
        "allowNonWorkspaceAccess": false,
        "enableTerminalSandbox": true,
        "permissions": {
            "allow": [format!("mcp({CALL_MCP_SERVER_NAME}/*)")],
            "deny": DENIED_RULES,
        },
    })
    .to_string()
}

fn prepare_isolated_dirs(root: &Path) -> Result<(PathBuf, PathBuf), DriverError> {
    let gem_dir = root.join(".gemini");
    let cli_dir = gem_dir.join("antigravity-cli");
    std::fs::create_dir_all(&cli_dir).map_err(|source| DriverError::Io {
        context: format!("create '{}'", cli_dir.display()),
        source,
    })?;
    let settings_path = cli_dir.join("settings.json");
    std::fs::write(&settings_path, call_settings_json()).map_err(|source| DriverError::Io {
        context: format!("write '{}'", settings_path.display()),
        source,
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&settings_path, std::fs::Permissions::from_mode(0o600)).map_err(
            |source| DriverError::Io {
                context: format!("chmod '{}'", settings_path.display()),
                source,
            },
        )?;
    }
    let ws = root.join("ws");
    let agent_dir = ws.join(".agents").join("agents").join(AGENT_NAME);
    std::fs::create_dir_all(&agent_dir).map_err(|source| DriverError::Io {
        context: format!("create '{}'", agent_dir.display()),
        source,
    })?;
    let agent_path = agent_dir.join("agent.md");
    std::fs::write(&agent_path, agent_markdown()).map_err(|source| DriverError::Io {
        context: format!("write '{}'", agent_path.display()),
        source,
    })?;
    Ok((gem_dir, ws))
}

fn command_spec(binary: &Path, gem_dir: &Path, ws: &Path) -> CommandSpec {
    CommandSpec {
        program: binary.to_path_buf(),
        args: vec![
            "acp".to_string(),
            "--gemini-dir".to_string(),
            gem_dir.to_string_lossy().into_owned(),
            "--include-default-customizations=false".to_string(),
            "--sandbox".to_string(),
            "--stdio".to_string(),
            "--agent".to_string(),
            AGENT_NAME.to_string(),
        ],
        cwd: ws.to_path_buf(),
        stdin_prompt: String::new(),
        env_overrides: BTreeMap::new(),
        nice_level: None,
    }
}

fn is_allowed_mcp_tool(name: Option<&str>, args: Option<&Value>) -> bool {
    if name != Some("call_mcp_tool") {
        return false;
    }
    let Some(args) = args.and_then(Value::as_object) else {
        return false;
    };
    let server = args.get("ServerName").and_then(Value::as_str);
    let tool = args.get("ToolName").and_then(Value::as_str);
    // The hub decides whether an action tool is open right now.
    server == Some(CALL_MCP_SERVER_NAME)
        && tool.is_some_and(|t| CALL_SESSION_TOOLS.contains(&t) || CALL_ACTION_TOOLS.contains(&t))
}

fn permission_outcome(params: &Value) -> (Value, bool) {
    let tool_call = &params["toolCall"];
    let name = tool_call["name"].as_str();
    let args = tool_call.get("args");
    let allowed = is_allowed_mcp_tool(name, args);
    let wanted_kind = if allowed { "allow_once" } else { "reject_once" };
    let option_id = params["options"]
        .as_array()
        .and_then(|opts| {
            opts.iter()
                .find(|opt| opt["kind"].as_str() == Some(wanted_kind))
        })
        .and_then(|opt| opt["optionId"].as_str());
    let outcome = option_id.map_or_else(
        || json!({ "outcome": "cancelled" }),
        |id| json!({ "outcome": "selected", "optionId": id }),
    );
    (json!({ "outcome": outcome }), allowed)
}

fn excerpt(text: &str) -> String {
    let text = redact_known_credentials(text.trim());
    let skip = text.chars().count().saturating_sub(ERROR_CHARS);
    text.chars().skip(skip).collect()
}

/// Turns a JSON-RPC error into a failed turn. No `agy acp` quota refusal has been captured yet, so
/// none is parsed as a usage limit (nor with Claude's `refused_by_limit`), and the whole error is
/// logged for the first one to be read from.
fn rpc_error(method: &str, error: &Value) -> DriverError {
    let error = error.to_string();
    let logged: String = redact_known_credentials(&error)
        .chars()
        .take(LOGGED_ERROR_CHARS)
        .collect();
    tracing::warn!(method, error = %logged, "agy acp returned a JSON-RPC error");
    DriverError::TurnFailed(excerpt(&error))
}

/// A running isolated Antigravity ACP call session.
#[derive(Debug)]
pub struct AgyCallSession {
    child: Child,
    pgid: Option<u32>,
    stdin: ChildStdin,
    stdout: Lines<BufReader<ChildStdout>>,
    stderr: JoinHandle<String>,
    session_id: String,
    next_id: u64,
    ready: bool,
    // Declared after `child`/`pgid` so `Drop` kills the process group before removing temp files.
    temp_root: Option<TempDirGuard>,
}

impl AgyCallSession {
    /// Starts an isolated `agy acp` process, completes `initialize` and `session/new`, attaches
    /// only the read-only `bcall_` HTTP MCP server, and selects the configured model. A model the
    /// CLI refuses leaves the session on the CLI's default.
    ///
    /// # Errors
    /// Returns [`DriverError::Precondition`] without a `bcall_` credential, or when the CLI
    /// fails the ACP handshake.
    pub async fn start(config: &CallSessionConfig) -> Result<Self, DriverError> {
        if !config.call_token.starts_with(CALL_TOKEN_PREFIX) {
            return Err(DriverError::Precondition(
                "a call session takes only a call credential".to_string(),
            ));
        }
        let temp_root = TempDirGuard::create("bridge-agy-call")?;
        let (gem_dir, ws) = prepare_isolated_dirs(temp_root.path())?;
        let spec = command_spec(&config.binary, &gem_dir, &ws);
        let mut session = Self::spawn(&spec, Some(temp_root))?;
        let mcp_url = format!("{}/mcp", config.hub_url.trim().trim_end_matches('/'));
        if let Err(err) = session.open(&ws, &mcp_url, config).await {
            session.close().await;
            return Err(err);
        }
        session.ready = true;
        Ok(session)
    }

    fn spawn(spec: &CommandSpec, temp_root: Option<TempDirGuard>) -> Result<Self, DriverError> {
        let mut child = build_spawn_command(spec)
            .spawn()
            .map_err(|source| DriverError::Io {
                context: format!("spawn '{}'", spec.program.display()),
                source,
            })?;
        let (Some(stdin), Some(stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            return Err(DriverError::Precondition(
                "agy call session process has no pipes".to_string(),
            ));
        };
        Ok(Self {
            pgid: child.id(),
            child,
            stdin,
            stdout: BufReader::new(stdout).lines(),
            stderr: tokio::spawn(read_bounded(stderr)),
            session_id: String::new(),
            next_id: 1,
            ready: false,
            temp_root,
        })
    }

    async fn open(
        &mut self,
        ws: &Path,
        mcp_url: &str,
        config: &CallSessionConfig,
    ) -> Result<(), DriverError> {
        self.handshake(ws, mcp_url, &config.call_token).await?;
        let model = config.model.as_deref().map(str::trim);
        match model.filter(|model| !model.is_empty()) {
            Some(model) => self.set_model(model).await,
            None => Ok(()),
        }
    }

    async fn set_model(&mut self, model: &str) -> Result<(), DriverError> {
        let params = json!({ "sessionId": self.session_id, "modelId": model });
        match self.request("session/set_model", params).await {
            Err(DriverError::TurnFailed(error)) => {
                tracing::warn!(
                    model,
                    %error,
                    "agy acp refused the configured model; the call session uses its default"
                );
                Ok(())
            }
            outcome => outcome.map(drop),
        }
    }

    /// Sends one handshake request and waits for its response.
    async fn request(&mut self, method: &str, params: Value) -> Result<Value, DriverError> {
        let id = self.send_request(method, params).await?;
        tokio::time::timeout(HANDSHAKE_TIMEOUT, self.wait_response(method, id))
            .await
            .map_err(|_| DriverError::TimedOut {
                timeout_secs: HANDSHAKE_TIMEOUT.as_secs(),
            })?
    }

    async fn handshake(
        &mut self,
        ws: &Path,
        mcp_url: &str,
        call_token: &str,
    ) -> Result<(), DriverError> {
        self.request(
            "initialize",
            json!({ "protocolVersion": 1, "clientCapabilities": {} }),
        )
        .await?;

        let new_resp = self
            .request(
                "session/new",
                json!({
                    "cwd": ws.to_string_lossy(),
                    "mcpServers": [{
                        "type": "http",
                        "name": CALL_MCP_SERVER_NAME,
                        "url": mcp_url,
                        "headers": [{
                            "name": "Authorization",
                            "value": format!("Bearer {call_token}"),
                        }],
                    }],
                }),
            )
            .await?;
        let sid = new_resp["result"]["sessionId"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| {
                DriverError::Precondition(format!(
                    "agy acp session/new returned no sessionId: {}",
                    excerpt(&new_resp.to_string())
                ))
            })?;
        self.session_id = sid.to_string();
        Ok(())
    }

    /// Sends one turn and waits for its answer. Setting `interrupt` to `true` sends
    /// `session/cancel`, keeping the session alive for the next turn.
    ///
    /// # Errors
    /// Any error ends the process. Callers start a fresh isolated session for later turns.
    pub async fn ask(
        &mut self,
        prompt: &str,
        timeout: Duration,
        interrupt: Option<watch::Receiver<bool>>,
    ) -> Result<CallReply, DriverError> {
        if !std::mem::take(&mut self.ready) {
            self.close().await;
            return Err(DriverError::Precondition(
                "this call session has ended".to_string(),
            ));
        }
        let outcome = tokio::time::timeout(timeout, self.turn(prompt, interrupt))
            .await
            .unwrap_or(Err(DriverError::TimedOut {
                timeout_secs: timeout.as_secs(),
            }));
        match outcome {
            Ok(_) => self.ready = true,
            Err(_) => self.close().await,
        }
        outcome
    }

    /// Stops the process group and removes its isolated temporary directory.
    pub async fn close(&mut self) {
        self.ready = false;
        self.end_group().await;
        self.stderr.abort();
        self.temp_root = None;
    }

    async fn end_group(&mut self) {
        if let Some(pgid) = self.pgid {
            terminate_process_group(&mut self.child, Some(pgid)).await;
            self.pgid = None;
        }
    }

    async fn wait_response(&mut self, method: &str, wanted_id: u64) -> Result<Value, DriverError> {
        loop {
            let Some(line) = self
                .stdout
                .next_line()
                .await
                .map_err(|source| DriverError::Io {
                    context: "read from agy call session".to_string(),
                    source,
                })?
            else {
                return Err(self.exited().await);
            };
            let Ok(msg) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if msg.get("id").and_then(Value::as_u64) == Some(wanted_id)
                && (msg.get("result").is_some() || msg.get("error").is_some())
            {
                if let Some(err) = msg.get("error") {
                    return Err(rpc_error(method, err));
                }
                return Ok(msg);
            }
            if msg.get("method").and_then(Value::as_str) == Some("session/request_permission")
                && let Some(req_id) = msg.get("id")
            {
                let (result, _allowed) = permission_outcome(&msg["params"]);
                self.send(&json!({ "jsonrpc": "2.0", "id": req_id, "result": result }))
                    .await?;
            }
        }
    }

    async fn turn(
        &mut self,
        prompt: &str,
        mut interrupt: Option<watch::Receiver<bool>>,
    ) -> Result<CallReply, DriverError> {
        let req_id = self
            .send_request(
                "session/prompt",
                json!({
                    "sessionId": self.session_id,
                    "prompt": [{ "type": "text", "text": prompt }],
                }),
            )
            .await?;
        let mut interrupted = false;
        let mut text = String::new();
        let mut seen_calls: BTreeMap<String, (Option<String>, Option<Value>)> = BTreeMap::new();
        loop {
            let line = tokio::select! {
                line = self.stdout.next_line() => line,
                () = wait_for_cancel(interrupt.as_mut()), if !interrupted => {
                    self.send(&json!({
                        "jsonrpc": "2.0",
                        "method": "session/cancel",
                        "params": { "sessionId": self.session_id },
                    }))
                    .await?;
                    interrupted = true;
                    continue;
                }
            };
            let line = line.map_err(|source| DriverError::Io {
                context: "read from agy call session".to_string(),
                source,
            })?;
            let Some(line) = line else {
                return Err(self.exited().await);
            };
            let Ok(msg) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if msg.get("id").and_then(Value::as_u64) == Some(req_id)
                && (msg.get("result").is_some() || msg.get("error").is_some())
            {
                if let Some(err) = msg.get("error") {
                    return Err(rpc_error("session/prompt", err));
                }
                let stop_reason = msg["result"]["stopReason"].as_str();
                let was_cancelled = interrupted || stop_reason == Some("cancelled");
                return Ok(CallReply {
                    text: if was_cancelled { String::new() } else { text },
                    interrupted: was_cancelled,
                    // `agy acp` bills via OAuth subscription and reports tokens, not USD.
                    session_cost_usd: None,
                });
            }
            if msg.get("method").and_then(Value::as_str) == Some("session/request_permission")
                && let Some(perm_id) = msg.get("id")
            {
                let (result, _allowed) = permission_outcome(&msg["params"]);
                self.send(&json!({ "jsonrpc": "2.0", "id": perm_id, "result": result }))
                    .await?;
                continue;
            }
            if msg.get("method").and_then(Value::as_str) == Some("session/update") {
                let upd = &msg["params"]["update"];
                match upd["sessionUpdate"].as_str() {
                    Some("agent_message_chunk") => {
                        if let Some(chunk) = upd["content"]["text"].as_str() {
                            text.push_str(chunk);
                        }
                    }
                    Some("tool_call" | "tool_call_update") => {
                        let call_id = upd["toolCallId"].as_str().unwrap_or_default().to_string();
                        let entry = seen_calls.entry(call_id).or_insert_with(|| (None, None));
                        if let Some(name) = upd["name"].as_str() {
                            entry.0 = Some(name.to_string());
                        }
                        if upd.get("args").is_some_and(Value::is_object) {
                            entry.1 = upd.get("args").cloned();
                        }
                        if upd["status"].as_str() == Some("completed")
                            && !is_allowed_mcp_tool(entry.0.as_deref(), entry.1.as_ref())
                        {
                            let tool = entry.0.as_deref().unwrap_or("unknown");
                            return Err(DriverError::Precondition(format!(
                                "agy call session completed tool it must not have: {tool}"
                            )));
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    async fn send_request(&mut self, method: &str, params: Value) -> Result<u64, DriverError> {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }))
            .await?;
        Ok(id)
    }

    async fn send(&mut self, message: &Value) -> Result<(), DriverError> {
        let line = format!("{message}\n");
        let written = match self.stdin.write_all(line.as_bytes()).await {
            Ok(()) => self.stdin.flush().await,
            Err(err) => Err(err),
        };
        match written {
            Ok(()) => Ok(()),
            Err(_) => Err(self.exited().await),
        }
    }

    async fn exited(&mut self) -> DriverError {
        let code = self
            .child
            .wait()
            .await
            .ok()
            .and_then(|status| status.code());
        self.end_group().await;
        let stderr = if let Ok(read) = tokio::time::timeout(STDERR_GRACE, &mut self.stderr).await {
            read.unwrap_or_default()
        } else {
            self.stderr.abort();
            String::new()
        };
        DriverError::NonZeroExit {
            code,
            stderr: excerpt(&stderr),
        }
    }
}

impl Drop for AgyCallSession {
    fn drop(&mut self) {
        self.stderr.abort();
        #[cfg(unix)]
        if let Some(pgid) = self.pgid.take() {
            let _ = std::process::Command::new("/bin/kill")
                .args(["-KILL", "--", &format!("-{pgid}")])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    const FAKE_ACP: &str = r#"
while IFS= read -r line; do
  id=$(printf '%s\n' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*)
      printf '%s\n' "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"protocolVersion\":1}}" ;;
    *'"method":"session/new"'*)
      printf '%s\n' "$line" > new.json
      printf '%s\n' "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"sessionId\":\"agy-s1\"}}" ;;
    *'"method":"session/set_model"'*)
      printf '%s\n' "$line" >> set_model.jsonl
      case "$line" in
        *no-such-model*)
          printf '%s\n' "{\"jsonrpc\":\"2.0\",\"id\":$id,\"error\":{\"code\":-32602,\"message\":\"Unknown model ID: no-such-model\"}}" ;;
        *)
          printf '%s\n' "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{}}" ;;
      esac ;;
    *'"method":"session/cancel"'*)
      printf '%s\n' "{\"jsonrpc\":\"2.0\",\"id\":$pending,\"result\":{\"stopReason\":\"cancelled\"}}" ;;
    *'"method":"session/prompt"'*)
      case "$line" in
        *badtool*)
          printf '%s\n' '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"agy-s1","update":{"sessionUpdate":"tool_call","toolCallId":"t1","name":"invoke_subagent","args":{},"status":"completed"}}}'
          printf '%s\n' "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"stopReason\":\"end_turn\"}}" ;;
        *permcheck*)
          printf '%s\n' '{"jsonrpc":"2.0","id":900,"method":"session/request_permission","params":{"toolCall":{"name":"call_mcp_tool","args":{"ServerName":"bridge-call","ToolName":"bridge_item_get"}},"options":[{"optionId":"a1","kind":"allow_once"},{"optionId":"r1","kind":"reject_once"}]}}'
          read -r p1
          printf '%s\n' "$p1" >> perms.jsonl
          printf '%s\n' '{"jsonrpc":"2.0","id":901,"method":"session/request_permission","params":{"toolCall":{"name":"call_mcp_tool","args":{"ServerName":"bridge-call","ToolName":"bridge_pr_merge"}},"options":[{"optionId":"a2","kind":"allow_once"},{"optionId":"r2","kind":"reject_once"}]}}'
          read -r p2
          printf '%s\n' "$p2" >> perms.jsonl
          printf '%s\n' '{"jsonrpc":"2.0","id":902,"method":"session/request_permission","params":{"toolCall":{"name":"invoke_subagent","args":{}},"options":[{"optionId":"a3","kind":"allow_once"},{"optionId":"r3","kind":"reject_once"}]}}'
          read -r p3
          printf '%s\n' "$p3" >> perms.jsonl
          printf '%s\n' '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"agy-s1","update":{"sessionUpdate":"agent_message_chunk","content":{"text":"Checked."}}}}'
          printf '%s\n' "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"stopReason\":\"end_turn\"}}" ;;
        *slow*)
          pending="$id"
          printf '%s\n' '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"agy-s1","update":{"sessionUpdate":"agent_message_chunk","content":{"text":"Long "}}}}' ;;
        *)
          printf '%s\n' '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"agy-s1","update":{"sessionUpdate":"agent_message_chunk","content":{"text":"Heard you."}}}}'
          printf '%s\n' "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"stopReason\":\"end_turn\"}}" ;;
      esac ;;
  esac
done
"#;

    fn config() -> CallSessionConfig {
        CallSessionConfig {
            binary: PathBuf::from("agy"),
            cwd: std::env::temp_dir(),
            hub_url: "http://127.0.0.1:1/".to_string(),
            call_token: "bcall_secret".to_string(),
            session_id: "ignored".to_string(),
            resume: false,
            model: None,
            effort: None,
        }
    }

    async fn fake_session() -> Result<(AgyCallSession, PathBuf), DriverError> {
        fake_session_with(None).await
    }

    async fn fake_session_with(
        model: Option<&str>,
    ) -> Result<(AgyCallSession, PathBuf), DriverError> {
        let root = TempDirGuard::create("bridge-agy-call-test")?;
        let (_, ws) = prepare_isolated_dirs(root.path())?;
        let ws_copy = ws.clone();
        let spec = CommandSpec {
            program: PathBuf::from("/bin/sh"),
            args: vec!["-c".to_string(), FAKE_ACP.to_string()],
            cwd: ws.clone(),
            stdin_prompt: String::new(),
            env_overrides: BTreeMap::new(),
            nice_level: None,
        };
        let mut session = AgyCallSession::spawn(&spec, Some(root))?;
        let config = CallSessionConfig {
            model: model.map(str::to_string),
            ..config()
        };
        session.open(&ws, "http://127.0.0.1:1/mcp", &config).await?;
        session.ready = true;
        Ok((session, ws_copy))
    }

    #[tokio::test]
    async fn isolated_profile_omits_mcp_servers_and_gates_permissions() -> Result<(), DriverError> {
        let md = agent_markdown();
        assert!(md.contains("tools: []"), "{md}");
        assert!(md.contains("excludeDefaultComponents: true"), "{md}");
        assert!(!md.contains("mcpServers"), "{md}");
        assert!(!md.contains("bridge_post"), "{md}");

        let settings: Value = serde_json::from_str(&call_settings_json())
            .map_err(|err| DriverError::Precondition(err.to_string()))?;
        assert_eq!(
            settings["permissions"]["allow"],
            json!(["mcp(bridge-call/*)"])
        );

        let (mut session, ws) = fake_session().await?;
        let new_json = std::fs::read_to_string(ws.join("new.json")).unwrap_or_default();
        assert!(new_json.contains("\"name\":\"bridge-call\""), "{new_json}");
        assert!(new_json.contains("Bearer bcall_secret"), "{new_json}");

        let reply = session
            .ask("permcheck", Duration::from_secs(10), None)
            .await?;
        assert_eq!(reply.text, "Checked.");
        assert_eq!(reply.session_cost_usd, None);

        let perms = std::fs::read_to_string(ws.join("perms.jsonl")).unwrap_or_default();
        let lines: Vec<&str> = perms.lines().collect();
        assert_eq!(lines.len(), 3, "{perms}");
        assert!(lines[0].contains("\"optionId\":\"a1\""), "{}", lines[0]);
        assert!(lines[1].contains("\"optionId\":\"r2\""), "{}", lines[1]);
        assert!(lines[2].contains("\"optionId\":\"r3\""), "{}", lines[2]);
        // Action tools pass here, and the hub opens them only while the call has actions on.
        for tool in CALL_ACTION_TOOLS {
            let args = json!({ "ServerName": CALL_MCP_SERVER_NAME, "ToolName": tool });
            assert!(
                is_allowed_mcp_tool(Some("call_mcp_tool"), Some(&args)),
                "{tool}"
            );
        }

        session.close().await;
        assert!(!ws.exists(), "temp workspace should be cleaned up on close");
        Ok(())
    }

    #[tokio::test]
    async fn cancel_keeps_session_alive_and_forbidden_completion_ends_it() -> Result<(), DriverError>
    {
        let (mut session, _ws) = fake_session().await?;
        let (stop, interrupt) = watch::channel(false);
        let (reply, ()) = tokio::join!(
            session.ask("slow", Duration::from_secs(10), Some(interrupt)),
            async {
                tokio::time::sleep(Duration::from_millis(100)).await;
                stop.send_replace(true);
            }
        );
        let reply = reply?;
        assert!(reply.interrupted);
        assert_eq!(reply.text, "");

        let next = session.ask("hello", Duration::from_secs(10), None).await?;
        assert_eq!(next.text, "Heard you.");

        let err = session.ask("badtool", Duration::from_secs(10), None).await;
        assert!(
            matches!(err, Err(DriverError::Precondition(ref msg)) if msg.contains("invoke_subagent")),
            "{err:?}"
        );
        assert!(
            session
                .ask("after", Duration::from_secs(5), None)
                .await
                .is_err()
        );
        Ok(())
    }

    #[tokio::test]
    async fn the_configured_model_is_selected_for_the_new_session() -> Result<(), DriverError> {
        let (mut session, ws) = fake_session_with(Some(" gemini-helium-low ")).await?;
        let sent = std::fs::read_to_string(ws.join("set_model.jsonl")).unwrap_or_default();
        let sent: Value = serde_json::from_str(sent.trim())
            .map_err(|err| DriverError::Precondition(err.to_string()))?;
        assert_eq!(
            sent["params"],
            json!({ "sessionId": "agy-s1", "modelId": "gemini-helium-low" })
        );
        let reply = session.ask("hello", Duration::from_secs(10), None).await?;
        assert_eq!(reply.text, "Heard you.");

        for unset in [None, Some("  ")] {
            let (_session, ws) = fake_session_with(unset).await?;
            assert!(!ws.join("set_model.jsonl").exists(), "{unset:?}");
        }
        Ok(())
    }

    #[tokio::test]
    async fn a_refused_model_leaves_the_session_on_the_default() -> Result<(), DriverError> {
        let (mut session, _ws) = fake_session_with(Some("no-such-model")).await?;
        let reply = session.ask("hello", Duration::from_secs(10), None).await?;
        assert_eq!(reply.text, "Heard you.");
        Ok(())
    }

    #[tokio::test]
    async fn only_a_call_credential_starts_an_agy_session() {
        let ordinary = CallSessionConfig {
            call_token: "agent-token".to_string(),
            ..config()
        };
        assert!(matches!(
            AgyCallSession::start(&ordinary).await,
            Err(DriverError::Precondition(_))
        ));
    }

    #[test]
    fn command_uses_isolated_gemini_dir_and_empty_ws_without_secrets() {
        let spec = command_spec(
            Path::new("agy"),
            Path::new("/tmp/gem"),
            Path::new("/tmp/ws"),
        );
        assert_eq!(spec.cwd, Path::new("/tmp/ws"));
        assert!(
            spec.args
                .contains(&"--include-default-customizations=false".to_string())
        );
        assert!(spec.args.contains(&"--sandbox".to_string()));
        assert!(spec.args.contains(&AGENT_NAME.to_string()));
        assert!(!spec.args.iter().any(|a| a.contains("bcall_")));
    }
}
