//! A Claude Code process kept running for one agent in one voice call.
//!
//! Each turn goes in on stdin as `stream-json` and its answer is read up to the `result` line.
//! The 0c spike (`scripts/voice_spike_0c_claude.py`) measured first words twice as fast this way
//! as with a resume per turn. The session can read its checkout and the call's project, and
//! nothing else.

use std::path::{Path, PathBuf};
use std::time::Duration;

use bridge_core::{now_utc, redact_known_credentials};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use uuid::Uuid;

use crate::driver::{
    CLAUDE_READ_ONLY_DISALLOWED_TOOLS, CommandSpec, DriverError, TempFileGuard,
    build_spawn_command, read_bounded, refused_by_limit, terminate_process_group, wait_for_cancel,
};

/// The built-in tools a call session has.
const TOOLS: &str = "Read,Grep,Glob";

/// Tools a call session must never have, whatever the CLI makes of [`TOOLS`].
const FORBIDDEN_TOOLS: &[&str] = &[
    "Bash",
    "Write",
    "Edit",
    "MultiEdit",
    "NotebookEdit",
    "Agent",
    "Task",
    "SendMessage",
    "WebFetch",
    "WebSearch",
];

/// What every call credential starts with. An agent's own token opens far more.
const CALL_TOKEN_PREFIX: &str = "bcall_";

/// Longest piece of stderr or CLI error text kept in an error.
const ERROR_CHARS: usize = 400;

/// What a call session is started with.
#[derive(Clone)]
pub struct CallSessionConfig {
    /// The `claude` binary.
    pub binary: PathBuf,
    /// The checkout the agent answers from.
    pub cwd: PathBuf,
    /// The hub's base URL.
    pub hub_url: String,
    /// The call credential (`POST /api/calls/{id}/session`).
    pub call_token: String,
    /// The CLI session: a new UUID, or the one to carry on.
    pub session_id: String,
    /// Whether `session_id` already has a conversation.
    pub resume: bool,
    /// Model override.
    pub model: Option<String>,
}

impl std::fmt::Debug for CallSessionConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CallSessionConfig")
            .field("cwd", &self.cwd)
            .field("session_id", &self.session_id)
            .field("resume", &self.resume)
            .finish_non_exhaustive()
    }
}

/// An agent's answer to one turn.
#[derive(Debug, Clone, PartialEq)]
pub struct CallReply {
    /// What the agent said. Empty or partial when it was interrupted.
    pub text: String,
    /// Whether an interrupt was sent during this turn.
    pub interrupted: bool,
    /// The CLI's running cost for the session, when it reports one.
    pub session_cost_usd: Option<f64>,
}

/// A running call session.
#[derive(Debug)]
pub struct ClaudeCallSession {
    child: Child,
    pgid: Option<u32>,
    stdin: ChildStdin,
    stdout: Lines<BufReader<ChildStdout>>,
    stderr: JoinHandle<String>,
    /// Cleared while a turn is in flight, so a dropped or failed turn ends the session.
    ready: bool,
    mcp_config: Option<TempFileGuard>,
}

fn mcp_config(config: &CallSessionConfig) -> String {
    let base = config.hub_url.trim().trim_end_matches('/');
    json!({
        "mcpServers": {
            "bridge": {
                "type": "http",
                "url": format!("{base}/mcp"),
                "headers": { "Authorization": format!("Bearer {}", config.call_token) },
            }
        }
    })
    .to_string()
}

fn command_spec(config: &CallSessionConfig, mcp_config_path: &Path) -> CommandSpec {
    let denied: Vec<&str> = FORBIDDEN_TOOLS
        .iter()
        .chain(CLAUDE_READ_ONLY_DISALLOWED_TOOLS)
        // Replies are read aloud, so token files are closed to searches as well as reads.
        .chain(&["Grep(*.token)", "Grep(**/*.token)"])
        .copied()
        .collect();
    let mut args: Vec<String> = [
        "-p",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
        "--restricted",
        "--tools",
        TOOLS,
        "--permission-mode",
        "dontAsk",
        "--permission-prompts",
        "none",
        "--strict-mcp-config",
    ]
    .map(String::from)
    .to_vec();
    args.extend([
        "--mcp-config".to_string(),
        mcp_config_path.to_string_lossy().into_owned(),
        "--allowedTools".to_string(),
        format!("{TOOLS},mcp__bridge"),
        "--disallowedTools".to_string(),
        denied.join(","),
        if config.resume {
            "--resume".to_string()
        } else {
            "--session-id".to_string()
        },
        config.session_id.trim().to_string(),
    ]);
    if let Some(model) = config.model.as_deref().filter(|m| !m.trim().is_empty()) {
        args.extend(["--model".to_string(), model.trim().to_string()]);
    }
    CommandSpec {
        program: config.binary.clone(),
        args,
        cwd: config.cwd.clone(),
        stdin_prompt: String::new(),
        env_overrides: std::collections::BTreeMap::new(),
        nice_level: None,
    }
}

/// Fails closed if the CLI started with a tool a call session must not have.
fn check_tools(init: &Value) -> Result<(), DriverError> {
    let Some(tools) = init["tools"].as_array() else {
        return Err(DriverError::Precondition(
            "claude listed no tools at startup, so they can't be checked".to_string(),
        ));
    };
    let extra: Vec<&str> = tools
        .iter()
        .filter_map(Value::as_str)
        .filter(|tool| {
            FORBIDDEN_TOOLS.contains(tool)
                || (tool.starts_with("mcp__") && !tool.starts_with("mcp__bridge__"))
        })
        .collect();
    if extra.is_empty() {
        Ok(())
    } else {
        Err(DriverError::Precondition(format!(
            "call session started with tools it must not have: {}",
            extra.join(", ")
        )))
    }
}

fn excerpt(text: &str) -> String {
    let text = redact_known_credentials(text.trim());
    let skip = text.chars().count().saturating_sub(ERROR_CHARS);
    text.chars().skip(skip).collect()
}

impl ClaudeCallSession {
    /// Starts the process. It says nothing until the first [`ask`](Self::ask).
    ///
    /// # Errors
    /// Returns [`DriverError::Precondition`] without a call credential and a session id, and
    /// [`DriverError::Io`] when the CLI can't be started.
    pub fn start(config: &CallSessionConfig) -> Result<Self, DriverError> {
        if !config.call_token.starts_with(CALL_TOKEN_PREFIX) {
            return Err(DriverError::Precondition(
                "a call session takes only a call credential".to_string(),
            ));
        }
        if config.session_id.trim().is_empty() {
            return Err(DriverError::Precondition(
                "a call session needs a session id".to_string(),
            ));
        }
        let guard = TempFileGuard::write_restricted("bridge-call-mcp", &mcp_config(config))?;
        let mut session = Self::spawn(&command_spec(config, guard.path()))?;
        session.mcp_config = Some(guard);
        Ok(session)
    }

    fn spawn(spec: &CommandSpec) -> Result<Self, DriverError> {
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
                "call session process has no pipes".to_string(),
            ));
        };
        Ok(Self {
            pgid: child.id(),
            child,
            stdin,
            stdout: BufReader::new(stdout).lines(),
            stderr: tokio::spawn(read_bounded(stderr)),
            ready: true,
            mcp_config: None,
        })
    }

    /// Sends one turn and waits for its answer. Setting `interrupt` to `true` stops the answer.
    ///
    /// # Errors
    /// Any error ends the process. Start again with [`CallSessionConfig::resume`] to carry on the
    /// conversation. A refusal over a usage limit is [`DriverError::UsageLimited`].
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

    /// Stops the process and removes its config file.
    pub async fn close(&mut self) {
        self.ready = false;
        if let Some(pgid) = self.pgid.take() {
            terminate_process_group(&mut self.child, Some(pgid)).await;
        }
        self.mcp_config = None;
    }

    async fn turn(
        &mut self,
        prompt: &str,
        mut interrupt: Option<watch::Receiver<bool>>,
    ) -> Result<CallReply, DriverError> {
        self.send(&json!({ "type": "user", "message": { "role": "user", "content": prompt } }))
            .await?;
        let mut interrupted = false;
        let mut limits = String::new();
        loop {
            let line = tokio::select! {
                line = self.stdout.next_line() => line,
                () = wait_for_cancel(interrupt.as_mut()), if !interrupted => {
                    // What the Agent SDK sends. The spike saw the CLI accept it.
                    self.send(&json!({
                        "type": "control_request",
                        "request_id": Uuid::new_v4().to_string(),
                        "request": { "subtype": "interrupt" },
                    }))
                    .await?;
                    interrupted = true;
                    continue;
                }
            };
            let line = line.map_err(|source| DriverError::Io {
                context: "read from call session".to_string(),
                source,
            })?;
            let Some(line) = line else {
                return Err(self.exited().await);
            };
            let Ok(event) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            match event["type"].as_str() {
                Some("system") if event["subtype"] == "init" => check_tools(&event)?,
                Some("rate_limit_event") => limits = line,
                Some("result") => {
                    let text = event["result"].as_str().unwrap_or_default();
                    if event["is_error"] == true {
                        let seen = format!("{limits}\n{line}");
                        if let Some(limit) = refused_by_limit(&seen, now_utc()) {
                            return Err(DriverError::UsageLimited(limit));
                        }
                        // An interrupted turn can end as an error.
                        if !interrupted {
                            let why = event["subtype"].as_str().unwrap_or("error");
                            return Err(DriverError::TurnFailed(excerpt(&format!("{why} {text}"))));
                        }
                    }
                    return Ok(CallReply {
                        text: text.to_string(),
                        interrupted,
                        session_cost_usd: event["total_cost_usd"].as_f64(),
                    });
                }
                _ => {}
            }
        }
    }

    async fn send(&mut self, message: &Value) -> Result<(), DriverError> {
        let line = format!("{message}\n");
        let written = match self.stdin.write_all(line.as_bytes()).await {
            Ok(()) => self.stdin.flush().await,
            Err(err) => Err(err),
        };
        match written {
            Ok(()) => Ok(()),
            // The process has gone, and how it exited says more than the broken pipe does.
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
        self.pgid = None;
        let stderr = (&mut self.stderr).await.unwrap_or_default();
        DriverError::NonZeroExit {
            code,
            stderr: excerpt(&stderr),
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// Stands in for `claude`: it lists its tools, then answers one line of input at a time.
    const FAKE: &str = r#"
printf '%s\n' "{\"type\":\"system\",\"subtype\":\"init\",\"tools\":[$TOOLS]}"
while IFS= read -r line; do
  case "$line" in
    *'"subtype":"interrupt"'*)
      printf '%s\n' '{"type":"control_response","response":{"subtype":"success"}}'
      printf '%s\n' '{"type":"result","subtype":"error_during_execution","is_error":true}' ;;
    *count*) ;;
    *die*) echo boom >&2; exit 3 ;;
    *oops*) printf '%s\n' '{"type":"result","subtype":"error","is_error":true,"result":"overloaded"}' ;;
    *limit*)
      resets=$(($(date +%s) + 600))
      printf '%s\n' "{\"type\":\"rate_limit_event\",\"rate_limit_info\":{\"status\":\"rejected\",\"resetsAt\":$resets}}"
      printf '%s\n' '{"type":"result","is_error":true,"result":"limit reached"}' ;;
    *) printf '%s\n' '{"type":"result","is_error":false,"result":"heard you","total_cost_usd":0.02}' ;;
  esac
done
"#;

    fn fake(tools: &str) -> Result<ClaudeCallSession, DriverError> {
        let spec = CommandSpec {
            program: PathBuf::from("/bin/sh"),
            args: vec!["-c".to_string(), FAKE.replace("$TOOLS", tools)],
            cwd: std::env::temp_dir(),
            stdin_prompt: String::new(),
            env_overrides: std::collections::BTreeMap::new(),
            nice_level: None,
        };
        ClaudeCallSession::spawn(&spec)
    }

    fn read_only() -> Result<ClaudeCallSession, DriverError> {
        fake(r#"\"Read\",\"Grep\",\"mcp__bridge__bridge_item_get\""#)
    }

    const PATIENCE: Duration = Duration::from_secs(20);

    fn config() -> CallSessionConfig {
        CallSessionConfig {
            binary: PathBuf::from("claude"),
            cwd: std::env::temp_dir(),
            hub_url: "http://127.0.0.1:1/".to_string(),
            call_token: "bcall_secret".to_string(),
            session_id: "0b7f0f9e-0000-4000-8000-000000000001".to_string(),
            resume: false,
            model: None,
        }
    }

    #[tokio::test]
    async fn one_process_answers_turn_after_turn() -> Result<(), DriverError> {
        let mut session = read_only()?;
        for _ in 0..3 {
            let reply = session.ask("[zane] ready?", PATIENCE, None).await?;
            assert_eq!(reply.text, "heard you");
            assert!(!reply.interrupted);
            assert_eq!(reply.session_cost_usd, Some(0.02));
        }
        session.close().await;
        Ok(())
    }

    #[tokio::test]
    async fn an_interrupted_reply_ends_and_the_session_carries_on() -> Result<(), DriverError> {
        let mut session = read_only()?;
        let (stop, interrupt) = watch::channel(false);
        let (reply, ()) = tokio::join!(session.ask("count", PATIENCE, Some(interrupt)), async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            stop.send_replace(true);
        });
        assert!(reply?.interrupted);
        let next = session.ask("[zane] still there?", PATIENCE, None).await?;
        assert_eq!(next.text, "heard you");
        Ok(())
    }

    #[tokio::test]
    async fn a_failed_turn_says_why_and_ends_the_session() -> Result<(), DriverError> {
        let mut session = read_only()?;
        let err = session.ask("die", PATIENCE, None).await;
        assert!(
            matches!(&err, Err(DriverError::NonZeroExit { code: Some(3), stderr }) if stderr == "boom"),
            "{err:?}"
        );
        let after = session.ask("hello", PATIENCE, None).await;
        assert!(
            matches!(after, Err(DriverError::Precondition(_))),
            "{after:?}"
        );

        let refused = read_only()?.ask("oops", PATIENCE, None).await;
        assert!(
            matches!(&refused, Err(DriverError::TurnFailed(why)) if why.contains("overloaded")),
            "{refused:?}"
        );

        let limited = read_only()?.ask("limit", PATIENCE, None).await;
        assert!(
            matches!(limited, Err(DriverError::UsageLimited(_))),
            "{limited:?}"
        );

        let mut silent = read_only()?;
        let late = silent.ask("count", Duration::from_millis(200), None).await;
        assert!(
            matches!(late, Err(DriverError::TimedOut { .. })),
            "{late:?}"
        );
        assert!(silent.ask("hello", PATIENCE, None).await.is_err());
        Ok(())
    }

    #[tokio::test]
    async fn a_session_with_a_tool_it_must_not_have_is_ended() -> Result<(), DriverError> {
        for tool in ["Bash", "Task", "mcp__other__send"] {
            let mut session = fake(&format!(r#"\"Read\",\"{tool}\""#))?;
            let err = session.ask("hello", PATIENCE, None).await;
            assert!(
                matches!(&err, Err(DriverError::Precondition(why)) if why.contains(tool)),
                "{err:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn only_a_call_credential_starts_one_and_it_gets_read_tools_only() {
        let ordinary = CallSessionConfig {
            call_token: "an-agents-own-token".to_string(),
            ..config()
        };
        assert!(matches!(
            ClaudeCallSession::start(&ordinary),
            Err(DriverError::Precondition(_))
        ));

        let spec = command_spec(&config(), Path::new("/tmp/mcp.json"));
        let after = |flag: &str| {
            let mut args = spec.args.iter().skip_while(|a| *a != flag).skip(1);
            args.next().map_or("", String::as_str)
        };
        assert_eq!(after("--tools"), TOOLS);
        assert_eq!(after("--input-format"), "stream-json");
        assert!(spec.args.iter().any(|a| a == "--strict-mcp-config"));
        for denied in ["Bash", "Agent", "Task", "Grep(**/*.token)", "Read(**/.env)"] {
            assert!(
                after("--disallowedTools").split(',').any(|d| d == denied),
                "{denied}"
            );
        }
        assert!(!spec.args.iter().any(|a| a.contains("bcall_")));
        assert!(!format!("{:?}", config()).contains("bcall_"));

        let resumed = CallSessionConfig {
            resume: true,
            ..config()
        };
        let spec = command_spec(&resumed, Path::new("/tmp/mcp.json"));
        assert!(spec.args.iter().any(|a| a == "--resume"));
        assert!(!spec.args.iter().any(|a| a == "--session-id"));
    }
}
