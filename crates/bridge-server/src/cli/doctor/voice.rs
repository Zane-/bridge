//! Whether voice calls work, as the running hub sees it: the hub's environment holds the secrets,
//! and the terminal running this command may not.

use bridge_core::AgentRole;
use reqwest::{Client, StatusCode};
use serde_json::Value;

use super::hub::get_json;
use super::{Report, SignIn};

const VOICE: &str = "voice";

pub(super) async fn check(report: &mut Report, client: &Client, url: &str, sign_ins: &[SignIn]) {
    // Only the hub owner may ask. An unknown role is worth a try.
    let Some(sign_in) = sign_ins.iter().find(|s| {
        s.record
            .as_ref()
            .is_none_or(|r| r.role == AgentRole::Admin && r.member_id.is_none())
    }) else {
        return;
    };
    let token = sign_in.plaintext.as_str();
    let status = match get_json(client, &format!("{url}/api/voice/setup"), token).await {
        Ok(status) => status,
        // An older hub has no calls to check. A refused token is reported elsewhere.
        Err((
            Some(StatusCode::NOT_FOUND | StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN),
            _,
        )) => return,
        Err((_, why)) => {
            report.warn(VOICE, format!("could not ask the hub about calls: {why}"));
            return;
        }
    };
    if status["requested"] != true {
        report.ok(VOICE, "calls are off, which is the default");
        return;
    }
    if status["enabled"] != true {
        let problem = status["problem"]
            .as_str()
            .unwrap_or("the hub did not say why");
        report.fail(
            VOICE,
            format!("calls are turned on but not working: {problem}. Fix it and restart the hub"),
        );
        return;
    }
    let answer = client
        .post(format!("{url}/api/voice/setup/check"))
        .bearer_auth(token)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status);
    let checked = match answer {
        Ok(response) => response.json::<Value>().await.ok(),
        Err(_) => None,
    };
    match checked {
        Some(checked) => {
            for part in ["server", "address"] {
                let detail = checked[part]["detail"].as_str().unwrap_or_default();
                if checked[part]["ok"] == true {
                    report.ok(VOICE, detail);
                } else {
                    report.fail(VOICE, detail);
                }
            }
        }
        None => report.warn(VOICE, "could not ask the hub to try LiveKit"),
    }
    if status["worker_connected"] == true {
        report.ok(VOICE, "a voice worker is connected");
    } else {
        report.warn(
            VOICE,
            "no voice worker is connected, so calls have no captions or agent voices",
        );
    }
    report.warn(
        VOICE,
        "speech vendors are not checked: none is built into the voice worker yet",
    );
}
