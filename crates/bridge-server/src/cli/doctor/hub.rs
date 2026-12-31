//! Whether the running hub is up, its dispatcher is picking up messages, and it can send push.

use std::collections::BTreeSet;
use std::path::Path;
use std::time::Duration;

use bridge_core::{
    AgentRole, BridgeResult, BridgeStore, DispatchControl, DispatchRunState, Message,
    ReadMessagesFilter, UsageLimit, format_timestamp,
};
use bridge_dispatch::{AgentDispatchConfig, DispatchConfig, resolve_scope};
use bridge_store::SqliteStore;
use jiff::Timestamp;
use reqwest::{Client, StatusCode};
use serde_json::Value;

use super::{Report, SignIn, agent_cli, push, voice};

const DISPATCHER: &str = "dispatcher";
/// A live dispatcher takes a message within one poll, so one this old was missed.
const MIN_PICKUP_SECS: u64 = 120;
/// Time past its own timeout before a running turn no longer explains a held message.
const OVERRUN_SECS: u64 = 600;
/// A hub that has just started takes a moment to start its dispatcher.
const START_CHECKS: u32 = 10;
const START_CHECK_EVERY: Duration = Duration::from_millis(500);
/// How long after a usage limit resets the messages it held may still be waiting for their turn.
const CATCH_UP_SECS: i64 = 120;
const CATCH_UP_WAIT: Duration = Duration::from_secs(3);

/// What to check, and what is already known about it.
pub(super) struct Target<'a> {
    pub(super) url: &'a str,
    pub(super) config_path: &'a Path,
    pub(super) config: Option<&'a DispatchConfig>,
    pub(super) agents: &'a [AgentDispatchConfig],
    pub(super) sign_ins: &'a [SignIn],
    pub(super) external_dispatcher: bool,
    pub(super) now: Timestamp,
}

pub(super) async fn check(report: &mut Report, store: Option<&SqliteStore>, target: &Target<'_>) {
    let client = Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(15))
        .build()
        .unwrap_or_default();
    let up = check_health(report, &client, target.url).await;
    // With auto-routing off, that failure already says why nothing is dispatched.
    if let Some(config) = target.config.filter(|c| c.enabled) {
        if up {
            check_dispatcher(report, &client, store, target, config).await;
        }
        if let Some(store) = store {
            for agent in agent_cli::capped(store, target.agents).await {
                report.warn(
                    DISPATCHER,
                    format!("{agent} has used all of today's turns and waits until 00:00 UTC"),
                );
            }
        }
    }
    push::check(report, &client, store, target, up).await;
    if up {
        voice::check(report, &client, target.url, target.sign_ins).await;
    }
}

async fn check_health(report: &mut Report, client: &Client, url: &str) -> bool {
    let health = match client.get(format!("{url}/health")).send().await {
        Ok(resp) if resp.status().is_success() => resp.json::<Value>().await.ok(),
        Ok(resp) => {
            report.fail("hub", format!("{url}/health answered {}", resp.status()));
            return false;
        }
        Err(err) => {
            let why = if err.is_timeout() {
                "did not answer in time"
            } else {
                "is not reachable"
            };
            report.fail("hub", format!("{url} {why}. Is the hub running?"));
            return false;
        }
    };
    let Some(health) = health.filter(|h| h["status"] == "ok") else {
        report.fail("hub", format!("{url} answers, but is not a Bridge hub"));
        return false;
    };
    let ours = env!("CARGO_PKG_VERSION");
    match health["version"].as_str() {
        Some(version) if version != ours => report.warn(
            "hub",
            format!("{url} runs version {version}, but this command is {ours}. Restart the hub"),
        ),
        _ => report.ok("hub", format!("{url} is up")),
    }
    true
}

pub(super) async fn get_json(
    client: &Client,
    url: &str,
    token: &str,
) -> Result<Value, (Option<StatusCode>, String)> {
    let resp = client
        .get(url)
        .bearer_auth(token)
        .send()
        .await
        .map_err(|_| (None, "it did not answer".to_string()))?;
    let status = resp.status();
    if !status.is_success() {
        return Err((Some(status), format!("it answered {status}")));
    }
    resp.json()
        .await
        .map_err(|_| (Some(status), "its answer was not understood".to_string()))
}

async fn check_dispatcher(
    report: &mut Report,
    client: &Client,
    store: Option<&SqliteStore>,
    target: &Target<'_>,
    config: &DispatchConfig,
) {
    let before = report.failures();
    let loaded = !target.external_dispatcher && check_built_in(report, client, target).await;
    let Some(store) = store else { return };
    if report.failures() > before {
        return;
    }
    match pickup(store, config, target).await {
        Ok(Pickup::Paused(by)) => report.fail(
            DISPATCHER,
            format!("paused{by}, so no agent starts. Resume it in the app"),
        ),
        Ok(Pickup::NeverStarted) => report.fail(
            DISPATCHER,
            "it has never started on this database. Check the hub's log",
        ),
        Ok(Pickup::Missed(seq, secs)) => report.fail(
            DISPATCHER,
            format!(
                "not picking up messages: number {seq} has waited {} minutes. Restart it",
                secs / 60
            ),
        ),
        Ok(Pickup::Held(seq, why)) => report.warn(
            DISPATCHER,
            format!("message number {seq} is waiting, probably because {why}"),
        ),
        Ok(Pickup::Busy) => report.ok(DISPATCHER, "running, with turns in progress"),
        Ok(Pickup::CaughtUp) if loaded => {
            report.ok(DISPATCHER, "loaded, and no message is waiting");
        }
        // Nothing waiting looks the same whether it is idle or gone.
        Ok(Pickup::CaughtUp) => report.warn(
            DISPATCHER,
            "no message is waiting, but that does not show it is running. Message an agent and \
             run this again in a few minutes to be sure",
        ),
        Err(err) => report.fail(DISPATCHER, format!("cannot read its progress: {err}")),
    }
}

/// Asks the hub whether it loaded its built-in dispatcher, and from the file checked here. Returns
/// whether it said so.
async fn check_built_in(report: &mut Report, client: &Client, target: &Target<'_>) -> bool {
    // Only an admin may ask. An unknown role is worth a try.
    let admin = target.sign_ins.iter().find(|s| {
        s.record
            .as_ref()
            .is_none_or(|r| r.role == AgentRole::Admin && r.member_id.is_none())
    });
    let Some(sign_in) = admin else {
        // Without any token the tokens check has already failed.
        if !target.sign_ins.is_empty() {
            report.warn(
                DISPATCHER,
                "cannot ask the hub whether it is loaded, because no token here is an admin's",
            );
        }
        return false;
    };
    let url = format!("{}/api/dispatch/config", target.url);
    let answer = match get_json(client, &url, &sign_in.plaintext).await {
        Ok(answer) => answer,
        Err((Some(StatusCode::UNAUTHORIZED), _)) => {
            report.fail(
                DISPATCHER,
                "the hub refuses the dispatcher's token. Is it using another database?",
            );
            return false;
        }
        Err((_, why)) => {
            report.fail(DISPATCHER, format!("could not ask the hub about it: {why}"));
            return false;
        }
    };
    if answer["dispatcher_active"] != true {
        report.fail(
            DISPATCHER,
            "the hub is not running it. Restart the hub, without --no-dispatch and on the port in \
             hub_url, or pass --external-dispatcher if you run `bridge dispatch` yourself",
        );
        return false;
    }
    if let Some(theirs) = answer["path"].as_str()
        && !same_file(Path::new(theirs), target.config_path)
    {
        report.fail(
            "config",
            format!(
                "the hub uses {theirs}, not the file checked here. Pass it as --dispatch-config"
            ),
        );
        return false;
    }
    check_loaded_config(report, client, target, &sign_in.plaintext).await;
    true
}

/// The hub reads `dispatch.toml` when it starts or when the app saves it, so a later edit by hand
/// is not in use yet.
async fn check_loaded_config(
    report: &mut Report,
    client: &Client,
    target: &Target<'_>,
    token: &str,
) {
    let get = async |path: &str| get_json(client, &format!("{}{path}", target.url), token).await;
    let (Ok(status), Ok(models), Some(config)) = (
        get("/api/dispatch/status?limit=1").await,
        get("/api/dispatch/models").await,
        target.config,
    ) else {
        report.warn(
            "config",
            "could not ask the hub which projects and agents it loaded",
        );
        return;
    };
    let named = |rows: &Value, key: &str, loaded: fn(&Value) -> bool| -> BTreeSet<String> {
        rows.as_array()
            .into_iter()
            .flatten()
            .filter(|row| loaded(row))
            .filter_map(|row| row[key].as_str())
            .map(str::to_ascii_lowercase)
            .collect()
    };
    let projects = named(&status["project_settings"], "project_slug", |row| {
        row["local"]["enabled"] == true
    });
    let agents = named(&models["agents"], "agent_id", |_| true);
    let stale: Vec<&str> = config
        .projects
        .iter()
        .filter(|(slug, project)| project.enabled && !projects.contains(&slug.to_ascii_lowercase()))
        .map(|(slug, _)| slug.as_str())
        .chain(
            target
                .agents
                .iter()
                .map(|a| a.agent_id.as_str())
                .filter(|id| !agents.contains(&id.to_ascii_lowercase())),
        )
        .collect();
    if !stale.is_empty() {
        report.fail(
            "config",
            format!(
                "the hub has not loaded this file's entries for {}. Restart the hub",
                stale.join(", ")
            ),
        );
    }
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// How far the dispatcher has read.
#[derive(Debug, PartialEq, Eq)]
enum Pickup {
    Paused(String),
    NeverStarted,
    CaughtUp,
    /// Behind, with a turn in progress that explains it.
    Busy,
    /// Behind at this message, with a limit that may explain it.
    Held(i64, String),
    /// Behind for no known reason: the first message missed and the seconds it has waited.
    Missed(i64, u64),
}

async fn pickup(
    store: &SqliteStore,
    config: &DispatchConfig,
    target: &Target<'_>,
) -> BridgeResult<Pickup> {
    let mut control = store.get_dispatch_control().await?;
    let mut cursor = read_cursor(store, target, &control).await?;
    for _ in 0..START_CHECKS {
        if control.paused || cursor.is_some() {
            break;
        }
        tokio::time::sleep(START_CHECK_EVERY).await;
        control = store.get_dispatch_control().await?;
        cursor = read_cursor(store, target, &control).await?;
    }
    if control.paused {
        let by = control
            .updated_by
            .map_or_else(String::new, |by| format!(" by {by}"));
        return Ok(Pickup::Paused(by));
    }
    let Some(cursor) = cursor else {
        return Ok(Pickup::NeverStarted);
    };
    let Some(first) = next_message(store, cursor).await? else {
        return Ok(Pickup::CaughtUp);
    };
    let waited = age_secs(&first.created_at, target.now);
    let allowed = MIN_PICKUP_SECS
        .max(config.waiter_grace_secs)
        .saturating_add(config.poll_interval_secs.saturating_mul(4));
    if waited <= allowed {
        return Ok(Pickup::CaughtUp);
    }
    if turn_in_progress(store, target).await? {
        return Ok(Pickup::Busy);
    }
    if let Some(why) = hold_reason(store, target.agents, &first, target.now).await? {
        return Ok(Pickup::Held(first.seq, why));
    }
    // One that was just started or resumed may still be catching up.
    tokio::time::sleep(CATCH_UP_WAIT).await;
    let control = store.get_dispatch_control().await?;
    if read_cursor(store, target, &control).await? != Some(cursor)
        || turn_in_progress(store, target).await?
    {
        return Ok(Pickup::Busy);
    }
    Ok(Pickup::Missed(first.seq, waited))
}

/// The last message the dispatcher is done with. One that signs in as a member keeps its own.
async fn read_cursor(
    store: &SqliteStore,
    target: &Target<'_>,
    control: &DispatchControl,
) -> BridgeResult<Option<i64>> {
    let record = target.sign_ins.first().and_then(|s| s.record.as_ref());
    match record.filter(|r| r.member_id.is_some()) {
        Some(member) => store.get_runner_cursor(&member.agent_id).await,
        None => Ok(control.cursor_seq),
    }
}

async fn next_message(store: &SqliteStore, cursor: i64) -> BridgeResult<Option<Message>> {
    let mut next = store
        .read_messages(ReadMessagesFilter {
            since: Some(cursor),
            limit: Some(1),
            ..Default::default()
        })
        .await?;
    Ok(next.pop())
}

/// Whether a turn is running that has not outlived its own timeout.
async fn turn_in_progress(store: &SqliteStore, target: &Target<'_>) -> BridgeResult<bool> {
    let runs = store.list_dispatch_runs(None, None, 200).await?;
    Ok(runs.iter().any(|run| {
        let limit = target
            .agents
            .iter()
            .find(|a| a.agent_id.eq_ignore_ascii_case(&run.agent_id))
            .map_or(0, |a| a.turn_timeout_secs);
        // A turn that failed runs again under a fresh limit, and each attempt adds an event.
        let active_at = run.last_event_at.as_ref().unwrap_or(&run.started_at);
        matches!(
            run.state,
            DispatchRunState::Claimed | DispatchRunState::Running
        ) && (limit == 0 || age_secs(active_at, target.now) <= limit.saturating_add(OVERRUN_SECS))
    }))
}

/// The daily or usage limit a working dispatcher may be holding `message` for.
async fn hold_reason(
    store: &SqliteStore,
    agents: &[AgentDispatchConfig],
    message: &Message,
    now: Timestamp,
) -> BridgeResult<Option<String>> {
    let scope = resolve_scope(&message.channel, &message.body).scope_key;
    let control = store.get_dispatch_control().await?;
    for agent in agents {
        let runs = store
            .list_dispatch_runs(None, Some(&agent.agent_id), 200)
            .await?;
        let limit = UsageLimit::standing(&runs, &control)
            .filter(|(run, limit)| {
                limit.stops_every_turn()
                    || (run.project_slug == message.project_slug && run.scope_key == scope)
            })
            .map(|(_, limit)| limit.resets_at)
            .filter(|resets_at| resets_at.as_second() + CATCH_UP_SECS > now.as_second())
            .max();
        if let Some(resets_at) = limit {
            return Ok(Some(format!(
                "{} has reached its usage limit, which resets at {}",
                agent.agent_id,
                format_timestamp(resets_at)
            )));
        }
    }
    if store
        .goal_budget_spent(&message.project_slug, &scope, Vec::new())
        .await?
    {
        return Ok(Some("its goal has used today's turns".to_string()));
    }
    if let Some(agent) = agent_cli::capped(store, agents).await.first() {
        return Ok(Some(format!("{agent} has used all of today's turns")));
    }
    let from = store
        .message_origin(message.seq)
        .await?
        .map_or_else(BTreeSet::new, |origin| origin.member_ids);
    let limited = store
        .list_members()
        .await?
        .into_iter()
        .find(|m| m.daily_turn_limit.is_some() && from.contains(&m.id));
    Ok(limited.map(|m| format!("{} has a daily turn limit", m.display_name)))
}

fn age_secs(at: &str, now: Timestamp) -> u64 {
    at.parse::<Timestamp>().map_or(0, |at| {
        u64::try_from(now.as_second() - at.as_second()).unwrap_or(0)
    })
}
