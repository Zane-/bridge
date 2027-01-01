//! Running the updater's commands, behind a trait so tests can fake them.

use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::process::Command;

/// How long to keep reading after a command exits. Build tools leave helper processes holding
/// its output open.
const OUTPUT_GRACE: Duration = Duration::from_secs(3);
/// How much of each output stream is kept for the caller.
const KEPT_LIMIT: usize = 64 * 1024;

/// Which end of a long stream to keep.
#[derive(Debug, Clone, Copy)]
enum Keep {
    /// A command's answer is what it printed first.
    Start,
    /// Why a build failed is what it printed last.
    End,
}

fn keep_line(kept: &mut String, line: &str, keep: Keep) {
    if matches!(keep, Keep::Start) && kept.len() >= KEPT_LIMIT {
        return;
    }
    kept.push_str(line);
    kept.push('\n');
    if matches!(keep, Keep::End) && kept.len() > KEPT_LIMIT {
        let mut cut = kept.len() - KEPT_LIMIT;
        while !kept.is_char_boundary(cut) {
            cut += 1;
        }
        kept.drain(..cut);
    }
}

/// One command: a fixed program and arguments, never a shell.
#[derive(Debug, Clone)]
pub struct Cmd {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub timeout: Duration,
}

impl Cmd {
    pub fn new<I, S>(program: impl Into<String>, args: I, cwd: impl Into<PathBuf>) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            program: program.into(),
            args: args.into_iter().map(Into::into).collect(),
            cwd: cwd.into(),
            timeout: Duration::from_mins(2),
        }
    }

    #[must_use]
    pub fn minutes(mut self, minutes: u64) -> Self {
        self.timeout = Duration::from_mins(minutes);
        self
    }
}

/// Where a command's output lines go.
pub type LineSink = Arc<dyn Fn(&str) + Send + Sync>;

#[async_trait]
pub trait Runner: Send + Sync {
    /// Runs `cmd` and returns its standard output, or why it failed. Every output line also goes
    /// to `sink`.
    async fn run(&self, cmd: Cmd, sink: LineSink) -> Result<String, String>;
}

/// Whether an environment variable looks like a secret, which builds have no use for.
fn is_secret(name: &str) -> bool {
    let name = name.to_ascii_uppercase();
    ["TOKEN", "SECRET", "PASSWORD", "_KEY"]
        .iter()
        .any(|part| name.contains(part))
}

async fn forward<R: AsyncRead + Unpin>(
    pipe: R,
    sink: LineSink,
    kept: Arc<Mutex<String>>,
    keep: Keep,
) {
    let mut reader = BufReader::new(pipe);
    let mut line = Vec::new();
    loop {
        line.clear();
        match reader.read_until(b'\n', &mut line).await {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        let text = String::from_utf8_lossy(&line);
        let text = text.trim_end_matches(['\n', '\r']);
        sink(text);
        if let Ok(mut kept) = kept.lock() {
            keep_line(&mut kept, text, keep);
        }
    }
}

/// Runs commands on the hub machine.
#[derive(Debug, Default)]
pub struct SystemRunner;

#[async_trait]
impl Runner for SystemRunner {
    async fn run(&self, cmd: Cmd, sink: LineSink) -> Result<String, String> {
        let mut command = Command::new(&cmd.program);
        command
            .args(&cmd.args)
            .current_dir(&cmd.cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            // launchd sets no locale, which CocoaPods refuses to run without.
            .env("LANG", "en_US.UTF-8")
            .env("LC_ALL", "en_US.UTF-8")
            // No prompts: nobody is at a terminal.
            .env("CI", "1")
            .env("GIT_TERMINAL_PROMPT", "0");
        for (name, _) in std::env::vars_os() {
            if name.to_str().is_some_and(is_secret) {
                command.env_remove(&name);
            }
        }
        let mut child = command
            .spawn()
            .map_err(|err| format!("could not start `{}`: {err}", cmd.program))?;

        let stdout = Arc::new(Mutex::new(String::new()));
        let stderr = Arc::new(Mutex::new(String::new()));
        let mut readers = Vec::new();
        if let Some(pipe) = child.stdout.take() {
            let reader = forward(pipe, sink.clone(), stdout.clone(), Keep::Start);
            readers.push(tokio::spawn(reader));
        }
        if let Some(pipe) = child.stderr.take() {
            let reader = forward(pipe, sink.clone(), stderr.clone(), Keep::End);
            readers.push(tokio::spawn(reader));
        }

        let status = tokio::time::timeout(cmd.timeout, child.wait()).await;
        if status.is_err() {
            let _ = child.kill().await;
        }
        let drain = async {
            for reader in &mut readers {
                let _ = reader.await;
            }
        };
        if tokio::time::timeout(OUTPUT_GRACE, drain).await.is_err() {
            readers.iter().for_each(tokio::task::JoinHandle::abort);
        }

        let text = |kept: &Arc<Mutex<String>>| kept.lock().map_or_default(|s| s.clone());
        match status {
            Err(_) => Err(format!(
                "`{}` took longer than {} minutes",
                cmd.program,
                cmd.timeout.as_secs() / 60
            )),
            Ok(Err(err)) => Err(format!("`{}` failed: {err}", cmd.program)),
            Ok(Ok(status)) if status.success() => Ok(text(&stdout)),
            Ok(Ok(status)) => {
                let errors = text(&stderr);
                let last = errors
                    .lines()
                    .rev()
                    .find(|line| !line.trim().is_empty())
                    .unwrap_or("see the log")
                    .trim()
                    .to_string();
                Err(format!("`{}` failed ({status}): {last}", cmd.program))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_are_recognised_by_name() {
        for name in [
            "BRIDGE_DISCORD_BOT_TOKEN",
            "LIVEKIT_API_SECRET",
            "BRIDGE_APNS_KEY_PATH",
            "OPENAI_API_KEY",
        ] {
            assert!(is_secret(name), "{name}");
        }
        for name in ["PATH", "HOME", "SSH_AUTH_SOCK", "BRIDGE_IOS_TEAM_ID"] {
            assert!(!is_secret(name), "{name}");
        }
    }

    #[test]
    fn a_long_error_stream_keeps_its_last_line() {
        let (mut start, mut end) = (String::new(), String::new());
        for n in 0..10_000 {
            let line = format!("warning {n} é é é é é é é é");
            keep_line(&mut start, &line, Keep::Start);
            keep_line(&mut end, &line, Keep::End);
        }
        assert!(start.starts_with("warning 0 ") && !start.contains("warning 9999 "));
        assert!(end.len() <= KEPT_LIMIT);
        let last = end.lines().last().unwrap_or_default();
        assert!(last.starts_with("warning 9999 "));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_command_returns_its_output_and_reports_its_last_error_line() {
        let sink: LineSink = Arc::new(|_| {});
        let cwd = std::env::temp_dir();
        let ok = SystemRunner
            .run(Cmd::new("echo", ["hello"], &cwd), sink.clone())
            .await;
        assert_eq!(ok, Ok("hello\n".to_string()));
        let failed = SystemRunner
            .run(Cmd::new("ls", ["/no/such/bridge/path"], &cwd), sink)
            .await;
        assert!(failed.is_err_and(|err| err.contains("/no/such/bridge/path")));
    }
}
