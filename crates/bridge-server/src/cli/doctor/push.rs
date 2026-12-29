//! Whether the hub can notify the phones registered with it.

use std::collections::BTreeSet;

use bridge_core::{BridgeResult, BridgeStore};
use bridge_store::SqliteStore;
use reqwest::Client;
use serde_json::Value;

use super::Report;
use super::hub::{Target, get_json};

const PUSH: &str = "push";

pub(super) async fn check(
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
