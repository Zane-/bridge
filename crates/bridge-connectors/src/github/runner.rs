//! Async CLI command execution boundary for `gh`.

use std::process::Stdio;

use async_trait::async_trait;
use bridge_core::{BridgeError, BridgeResult};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

/// Captured stdout, stderr, and exit code from running an external command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandOutput {
    /// Process exit code (`0` indicates success).
    pub status_code: i32,
    /// Captured UTF-8 standard output.
    pub stdout: String,
    /// Captured UTF-8 standard error.
    pub stderr: String,
}

impl CommandOutput {
    /// Returns `true` when the process exited with status code `0`.
    #[must_use]
    pub const fn is_success(&self) -> bool {
        self.status_code == 0
    }
}

/// Async command execution boundary so [`super::GitHubBridge`] can be tested hermetically.
#[async_trait]
pub trait CommandRunner: Send + Sync {
    /// Executes `program` with `args` and an optional UTF-8 `stdin` payload.
    ///
    /// # Errors
    /// Returns [`BridgeError::Connector`] if spawning or communicating with the child process fails.
    async fn run(
        &self,
        program: &str,
        args: &[String],
        stdin: Option<&str>,
    ) -> BridgeResult<CommandOutput>;
}

/// Production [`CommandRunner`] executing commands via [`tokio::process::Command`].
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemGhRunner;

impl SystemGhRunner {
    /// Creates a new [`SystemGhRunner`].
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

#[async_trait]
impl CommandRunner for SystemGhRunner {
    async fn run(
        &self,
        program: &str,
        args: &[String],
        stdin: Option<&str>,
    ) -> BridgeResult<CommandOutput> {
        let mut cmd = Command::new(program);
        cmd.args(args).stdout(Stdio::piped()).stderr(Stdio::piped());

        let output = if let Some(input) = stdin {
            cmd.stdin(Stdio::piped());
            let mut child = cmd.spawn().map_err(|err| {
                BridgeError::Connector(format!("failed to spawn '{program}': {err}"))
            })?;

            if let Some(mut child_stdin) = child.stdin.take() {
                child_stdin
                    .write_all(input.as_bytes())
                    .await
                    .map_err(|err| {
                        BridgeError::Connector(format!(
                            "failed writing stdin to '{program}': {err}"
                        ))
                    })?;
                child_stdin.shutdown().await.map_err(|err| {
                    BridgeError::Connector(format!("failed closing stdin for '{program}': {err}"))
                })?;
            }

            child.wait_with_output().await.map_err(|err| {
                BridgeError::Connector(format!("failed awaiting '{program}': {err}"))
            })?
        } else {
            cmd.stdin(Stdio::null());
            cmd.output().await.map_err(|err| {
                BridgeError::Connector(format!("failed executing '{program}': {err}"))
            })?
        };

        Ok(CommandOutput {
            status_code: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }
}
