//! Whether each agent's command-line tool is installed and signed in.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use bridge_core::{BridgeStore, DispatchRun, DispatchRunState, format_timestamp, now_utc};
use bridge_dispatch::{
    AgentDispatchConfig, CommandSpec, DriverError, DriverRuntime, TurnHooks,
    execute_command_spec_with_hooks,
};
use bridge_store::SqliteStore;
use jiff::ToSpan;
use serde_json::Value;
use tokio::sync::mpsc;

use super::Report;
use crate::health_watchdog::{Failure, classify_failure};

const AREA: &str = "agent CLI";
const TIMEOUT_SECS: u64 = 30;
/// A failed turn older than this no longer says anything about the agent.
const FAILURE_FRESH_HOURS: i64 = 24;
/// Finished turns read to find an agent's latest.
const RECENT_RUNS: usize = 200;
/// The launcher `scripts/setup.py` writes. The hub runs with the `PATH` set in it, which can
/// differ from this terminal's.
const LAUNCHER: &str = "run-hub.sh";

/// What a sign-in check found.
enum State {
    SignedIn,
    /// The tool answers but has no way to say whether it is signed in.
    Answers,
    Broken(String),
}

pub(super) async fn check(
    report: &mut Report,
    store: Option<&SqliteStore>,
    agents: &[AgentDispatchConfig],
    launcher_dir: Option<&Path>,
) {
    let path = search_path(launcher_dir);
    let mut tools: BTreeMap<(&str, PathBuf), Vec<&AgentDispatchConfig>> = BTreeMap::new();
    for agent in agents {
        if agent.runtime == DriverRuntime::Mock {
            continue;
        }
        let binary = agent
            .binary
            .clone()
            .unwrap_or_else(|| PathBuf::from(agent.runtime.as_str()));
        tools
            .entry((agent.runtime.as_str(), binary))
            .or_default()
            .push(agent);
    }
    for ((runtime, binary), agents) in tools {
        let state = match find_program(&binary, &path) {
            Some(program) if runtime == DriverRuntime::Claude.as_str() => {
                claude_state(&program, &path).await
            }
            Some(program) => agy_state(&program, &path).await,
            None => State::Broken(format!(
                "{} was not found (looked in {path})",
                binary.display()
            )),
        };
        for agent in agents {
            let last = match store {
                Some(store) => last_failure(store, &agent.agent_id).await,
                None => None,
            };
            describe(report, &agent.agent_id, &binary, &state, last);
        }
    }
}

fn describe(
    report: &mut Report,
    agent: &str,
    binary: &Path,
    state: &State,
    last: Option<(Failure, String)>,
) {
    let tool = binary.display();
    match (state, last) {
        (State::Broken(why), _) => report.fail(AREA, format!("{agent}: {why}")),
        // Outranks what the tool says: `claude auth status` only looks for a stored login, and
        // still says yes once that login is refused.
        (_, Some((Failure::SignIn, at))) => report.fail(
            AREA,
            format!(
                "{agent}: its last turn ({at}) could not sign in. Sign in to {tool} again, then \
                 message the agent once to clear this"
            ),
        ),
        (_, Some((Failure::RateLimit, at))) => report.warn(
            AREA,
            format!(
                "{agent}: its last turn ({at}) hit a usage limit, so turns fail until it resets"
            ),
        ),
        (State::SignedIn, _) => report.ok(AREA, format!("{agent}: {tool} is signed in")),
        (State::Answers, None) => report.ok(
            AREA,
            format!("{agent}: {tool} answers, though it cannot confirm its sign-in"),
        ),
    }
}

/// The `PATH` agent tools are searched on: the launcher's in `launcher_dir`, else this terminal's.
fn search_path(launcher_dir: Option<&Path>) -> String {
    launcher_dir
        .and_then(|dir| std::fs::read_to_string(dir.join(LAUNCHER)).ok())
        .and_then(|script| launcher_path(&script))
        .unwrap_or_else(|| std::env::var("PATH").unwrap_or_default())
}

/// The literal `PATH` a launcher exports, or `None` when it builds one from variables.
pub(super) fn launcher_path(script: &str) -> Option<String> {
    script
        .lines()
        .find_map(|line| line.trim().strip_prefix("export PATH="))
        .map(|value| value.trim().trim_matches('"').to_string())
        .filter(|value| !value.is_empty() && !value.contains('$'))
}

/// Finds `binary` as the hub would: a path is used as is, a bare name is searched for.
fn find_program(binary: &Path, path: &str) -> Option<PathBuf> {
    if binary.components().count() > 1 {
        return is_program(binary).then(|| binary.to_path_buf());
    }
    std::env::split_paths(path)
        .map(|dir| dir.join(binary))
        .find(|candidate| is_program(candidate))
}

#[cfg(unix)]
fn is_program(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_program(path: &Path) -> bool {
    path.is_file()
}

/// Runs a tool as the dispatcher does, without this terminal's API keys, so a key only set here
/// cannot make a signed-out tool look ready.
///
/// Returns what it printed even when it fails, which the error alone leaves out.
async fn run(program: &Path, args: &[&str], path: &str) -> (String, Result<String, DriverError>) {
    let spec = CommandSpec {
        program: program.to_path_buf(),
        args: args.iter().map(ToString::to_string).collect(),
        cwd: std::env::temp_dir(),
        stdin_prompt: String::new(),
        env_overrides: BTreeMap::from([("PATH".to_string(), path.to_string())]),
        nice_level: None,
    };
    let (lines, mut printed) = mpsc::unbounded_channel();
    let hooks = TurnHooks {
        stdout_lines: Some(lines),
        ..Default::default()
    };
    let result = execute_command_spec_with_hooks(&spec, TIMEOUT_SECS, &hooks).await;
    let mut stdout = String::new();
    while let Ok(line) = printed.try_recv() {
        stdout.push_str(&line);
        stdout.push('\n');
    }
    (stdout, result)
}

async fn claude_state(program: &Path, path: &str) -> State {
    let shown = program.display();
    let (stdout, result) = run(program, &["auth", "status"], path).await;
    // Signed out, it says so and exits 1.
    match (logged_in(&stdout), result) {
        (Some(true), Ok(_)) => State::SignedIn,
        (Some(false), _) => {
            State::Broken(format!("{shown} is not signed in. Run `claude auth login`"))
        }
        (_, Err(err)) => State::Broken(format!("`{shown} auth status` failed: {err}")),
        (None, Ok(_)) => State::Broken(format!(
            "`{shown} auth status` gave no answer this version of Bridge understands"
        )),
    }
}

fn logged_in(stdout: &str) -> Option<bool> {
    serde_json::from_str::<Value>(stdout)
        .ok()?
        .get("loggedIn")?
        .as_bool()
}

/// `agy` has no sign-in status command, so this only proves that it runs and can list its models.
async fn agy_state(program: &Path, path: &str) -> State {
    let shown = program.display();
    match run(program, &["models"], path).await.1 {
        Ok(_) => State::Answers,
        Err(DriverError::NonZeroExit { stderr, .. })
            if classify_failure(&stderr) == Some(Failure::SignIn) =>
        {
            State::Broken(format!("{shown} is not signed in"))
        }
        Err(err) => State::Broken(format!("`{shown} models` failed: {err}")),
    }
}

/// Why the agent's last turn failed and when it ended, if that was recent and has a known cause.
async fn last_failure(store: &SqliteStore, agent: &str) -> Option<(Failure, String)> {
    let runs = store
        .list_dispatch_runs(None, Some(agent), RECENT_RUNS)
        .await
        .ok()?;
    let ended = |run: &DispatchRun| {
        run.finished_at
            .clone()
            .unwrap_or_else(|| run.started_at.clone())
    };
    let run = runs
        .iter()
        .filter(|run| {
            matches!(
                run.state,
                DispatchRunState::Succeeded | DispatchRunState::Failed
            )
        })
        .max_by_key(|run| ended(run))?;
    let now = now_utc();
    let fresh_after = format_timestamp(now.checked_sub(FAILURE_FRESH_HOURS.hours()).unwrap_or(now));
    let at = ended(run);
    if run.state != DispatchRunState::Failed || at < fresh_after {
        return None;
    }
    Some((classify_failure(run.error.as_deref()?)?, at))
}

/// Agents that have used up today's turns.
pub(super) async fn capped(
    store: &SqliteStore,
    agents: &[AgentDispatchConfig],
) -> BTreeSet<String> {
    let now = format_timestamp(now_utc());
    let day_start = format!("{}T00:00:00.000Z", now.split('T').next().unwrap_or(&now));
    let mut capped = BTreeSet::new();
    for agent in agents.iter().filter(|a| a.daily_turn_cap > 0) {
        if store
            .count_daily_dispatch_runs(&agent.agent_id, &day_start)
            .await
            .is_ok_and(|used| used >= agent.daily_turn_cap)
        {
            capped.insert(agent.agent_id.clone());
        }
    }
    capped
}
