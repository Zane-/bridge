//! Async CLI command execution boundary for `gh`.

use std::process::Stdio;

use async_trait::async_trait;
use bridge_core::{BridgeError, BridgeResult};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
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

    /// Executes a read-only command whose output may be large or no longer wanted.
    ///
    /// Implementations should stop the command once it has written `max_stdout` bytes, returning
    /// just those with status `0`, and kill it when the returned future is dropped (for example
    /// by a timeout). Don't use this for commands that change state: they could be killed halfway.
    /// The default implementation just calls [`Self::run`], which is enough for test fakes.
    ///
    /// # Errors
    /// Returns [`BridgeError::Connector`] if spawning or communicating with the child process fails.
    async fn run_read(
        &self,
        program: &str,
        args: &[String],
        max_stdout: usize,
    ) -> BridgeResult<CommandOutput> {
        let _ = max_stdout;
        self.run(program, args, None).await
    }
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

    async fn run_read(
        &self,
        program: &str,
        args: &[String],
        max_stdout: usize,
    ) -> BridgeResult<CommandOutput> {
        let failed = |err: std::io::Error| {
            BridgeError::Connector(format!("failed executing '{program}': {err}"))
        };
        let mut child = Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(failed)?;
        let (Some(out_pipe), Some(mut err_pipe)) = (child.stdout.take(), child.stderr.take())
        else {
            return Err(BridgeError::Connector(format!(
                "'{program}' has no output pipes"
            )));
        };

        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let mut limited = out_pipe.take(u64::try_from(max_stdout).unwrap_or(u64::MAX));
        // Both pipes are drained together so neither can fill up and block the child.
        let (full, _) = tokio::try_join!(
            async {
                limited.read_to_end(&mut stdout).await?;
                let full = stdout.len() >= max_stdout;
                if full {
                    // Closes stderr too, which ends the other read.
                    let _ = child.start_kill();
                }
                Ok(full)
            },
            err_pipe.read_to_end(&mut stderr),
        )
        .map_err(failed)?;
        let status = child.wait().await.map_err(failed)?;

        Ok(CommandOutput {
            status_code: if full { 0 } else { status.code().unwrap_or(-1) },
            stdout: String::from_utf8_lossy(&stdout).into_owned(),
            stderr: String::from_utf8_lossy(&stderr).into_owned(),
        })
    }
}
