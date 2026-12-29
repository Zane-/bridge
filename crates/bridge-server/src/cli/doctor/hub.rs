//! Whether the running hub is up, its dispatcher is picking up messages, and it can send push.

use std::collections::BTreeSet;
use std::path::Path;
use std::time::Duration;

use bridge_core::{
    AgentRole, BridgeResult, BridgeStore, DispatchControl, DispatchRunState, ReadMessagesFilter,
};
use bridge_dispatch::{AgentDispatchConfig, DispatchConfig};
use bridge_store::SqliteStore;
use jiff::Timestamp;
use reqwest::{Client, StatusCode};
use serde_json::Value;

use super::{Report, SignIn, agent_cli};

const DISPATCHER: &str = "dispatcher";
const PUSH: &str = "push";
/// A live dispatcher takes a message within one poll, so one this old was missed.
const MIN_PICKUP_SECS: u64 = 120;
/// Time past its own timeout before a running turn no longer explains a held message.
const OVERRUN_SECS: u64 = 600;
/// A hub that has just started takes a moment to start its dispatcher.
const START_CHECKS: u32 = 10;
const START_CHECK_EVERY: Duration = Duration::from_millis(500);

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
    check_push(report, &client, store, target, up).await;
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

async fn get_json(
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
    if !target.external_dispatcher {
        check_built_in(report, client, target).await;
    }
    let Some(store) = store else { return };
    if report.failures() > before {
        return;
    }
    match pickup(store, config, target.agents, target.now).await {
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
                "not picking up messages: number {seq} has waited {} minutes. Restart the \
                 hub",
                secs / 60
            ),
        ),
        Ok(Pickup::Held) => report.warn(
            DISPATCHER,
            "messages are waiting, which may only be an agent that is out of turns for today",
        ),
        Ok(Pickup::Busy) => report.ok(DISPATCHER, "running, with turns in progress"),
        Ok(Pickup::CaughtUp) => report.ok(DISPATCHER, "on, and no message is waiting"),
        Err(err) => report.fail(DISPATCHER, format!("cannot read its progress: {err}")),
    }
}

/// Asks the hub whether it loaded its built-in dispatcher, and from the file checked here.
async fn check_built_in(report: &mut Report, client: &Client, target: &Target<'_>) {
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
        return;
    };
    let url = format!("{}/api/dispatch/config", target.url);
    let answer = match get_json(client, &url, &sign_in.plaintext).await {
        Ok(answer) => answer,
        Err((Some(StatusCode::UNAUTHORIZED), _)) => {
            report.fail(
                DISPATCHER,
                "the hub refuses the dispatcher's token. Is it using another database?",
            );
            return;
        }
        Err((_, why)) => {
            report.fail(DISPATCHER, format!("could not ask the hub about it: {why}"));
            return;
        }
    };
    if answer["dispatcher_active"] != true {
        report.fail(
            DISPATCHER,
            "the hub is not running it. Restart the hub, or pass --external-dispatcher if you run \
             `bridge dispatch` yourself",
        );
        return;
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
    /// Behind, with an agent out of turns that may explain it.
    Held,
    /// Behind for no known reason: the first message missed and the seconds it has waited.
    Missed(i64, u64),
}

async fn pickup(
    store: &SqliteStore,
    config: &DispatchConfig,
    agents: &[AgentDispatchConfig],
    now: Timestamp,
) -> BridgeResult<Pickup> {
    let mut control = store.get_dispatch_control().await?;
    for _ in 0..START_CHECKS {
        if control.paused || control.cursor_seq.is_some() {
            break;
        }
        tokio::time::sleep(START_CHECK_EVERY).await;
        control = store.get_dispatch_control().await?;
    }
    let DispatchControl {
        paused,
        updated_by,
        cursor_seq,
        ..
    } = control;
    if paused {
        let by = updated_by.map_or_else(String::new, |by| format!(" by {by}"));
        return Ok(Pickup::Paused(by));
    }
    let Some(cursor) = cursor_seq else {
        return Ok(Pickup::NeverStarted);
    };
    let waiting = store
        .read_messages(ReadMessagesFilter {
            since: Some(cursor),
            limit: Some(1),
            ..Default::default()
        })
        .await?;
    let Some(first) = waiting.first() else {
        return Ok(Pickup::CaughtUp);
    };
    let waited = age_secs(&first.created_at, now);
    let allowed = MIN_PICKUP_SECS
        .max(config.waiter_grace_secs)
        .saturating_add(config.poll_interval_secs.saturating_mul(4));
    if waited <= allowed {
        return Ok(Pickup::CaughtUp);
    }
    let in_progress = store
        .list_dispatch_runs(None, None, 200)
        .await?
        .iter()
        .any(|run| {
            let limit = agents
                .iter()
                .find(|a| a.agent_id.eq_ignore_ascii_case(&run.agent_id))
                .map_or(0, |a| a.turn_timeout_secs);
            matches!(
                run.state,
                DispatchRunState::Claimed | DispatchRunState::Running
            ) && (limit == 0
                || age_secs(&run.started_at, now) <= limit.saturating_add(OVERRUN_SECS))
        });
    if in_progress {
        return Ok(Pickup::Busy);
    }
    if !agent_cli::capped(store, agents).await.is_empty() {
        return Ok(Pickup::Held);
    }
    Ok(Pickup::Missed(first.seq, waited))
}

fn age_secs(at: &str, now: Timestamp) -> u64 {
    at.parse::<Timestamp>().map_or(0, |at| {
        u64::try_from(now.as_second() - at.as_second()).unwrap_or(0)
    })
}

async fn check_push(
    report: &mut Report,
    client: &Client,
    store: Option<&SqliteStore>,
    target: &Target<'_>,
    up: bool,
) {
    // Its keys are in the hub's environment, so only the hub can say whether they work. When it is
    // down or refuses every token, that has already failed.
    let (true, Some(sign_in)) = (up, target.sign_ins.first()) else {
        return;
    };
    let url = format!("{}/api/notifications/prefs", target.url);
    let apns = match get_json(client, &url, &sign_in.plaintext).await {
        Ok(mut answer) => answer["apns"].take(),
        Err((_, why)) => {
            report.fail(PUSH, format!("could not ask the hub about it: {why}"));
            return;
        }
    };
    let phones = match store {
        Some(store) => match phones(store).await {
            Ok(phones) => phones,
            Err(err) => {
                report.fail(PUSH, format!("cannot read the registered phones: {err}"));
                return;
            }
        },
        None => Phones::default(),
    };
    if apns["configured"] == true {
        if phones.registered == 0 {
            report.warn(PUSH, "set up, but no iPhone is registered");
        } else if phones.listening == 0 {
            report.warn(PUSH, "every registered iPhone has notifications turned off");
        } else {
            report.ok(PUSH, format!("set up for {} iPhones", phones.listening));
        }
        return;
    }
    if let Some(error) = apns["error"].as_str() {
        report.fail(PUSH, error);
        return;
    }
    let missing: Vec<&str> = apns["missing"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let missing = missing.join(", ");
    let begun = [
        "key_id_configured",
        "team_id_configured",
        "key_file_present",
    ]
    .iter()
    .any(|part| apns[*part] == true);
    if phones.registered > 0 || begun {
        report.fail(
            PUSH,
            format!("phones will not be notified. Missing on the hub: {missing}"),
        );
    } else {
        report.warn(PUSH, "not set up, so phones are not notified");
    }
}

#[derive(Default)]
struct Phones {
    registered: usize,
    /// Those whose owner has notifications on.
    listening: usize,
}

async fn phones(store: &SqliteStore) -> BridgeResult<Phones> {
    let devices: Vec<_> = store
        .list_push_devices(None)
        .await?
        .into_iter()
        .filter(|d| d.platform.eq_ignore_ascii_case("ios"))
        .collect();
    let owners: BTreeSet<&str> = devices.iter().map(|d| d.agent_id.as_str()).collect();
    let mut muted = BTreeSet::new();
    for owner in owners {
        if !store.get_notification_prefs(owner).await?.enabled {
            muted.insert(owner);
        }
    }
    let listening = devices
        .iter()
        .filter(|d| !muted.contains(d.agent_id.as_str()))
        .count();
    Ok(Phones {
        registered: devices.len(),
        listening,
    })
}
