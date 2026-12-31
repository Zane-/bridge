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
    check_speech(report, &status);
}

/// The voice worker, and what it says of speech.
fn check_speech(report: &mut Report, status: &Value) {
    if status["worker_connected"] != true {
        report.warn(
            VOICE,
            "no voice worker is connected, so calls have no captions or agent voices. If you \
             started one, its output says why it stopped",
        );
        return;
    }
    report.ok(VOICE, "a voice worker is connected");
    // A hub older than this command does not say.
    let Some(speech) = status.get("speech") else {
        return;
    };
    match speech["engine"].as_str() {
        Some("local") => report.ok(
            VOICE,
            "speech runs on the voice worker's machine and needs no vendor key",
        ),
        Some("stand_ins") => report.warn(
            VOICE,
            "the voice worker runs stand-ins (--fake-vendors), so captions and agent voices are \
             not real. Start it without that flag",
        ),
        _ => report.warn(
            VOICE,
            "the voice worker does not say which speech engines it runs. Update and restart it",
        ),
    }
    for (service, name) in [("stt", "speech to text"), ("tts", "text to speech")] {
        if speech[service] == "down" {
            report.fail(
                VOICE,
                format!("{name} is down in a running call. The voice worker's output says why"),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::super::Level;
    use super::*;

    fn lines(status: &Value) -> Vec<(Level, String)> {
        let mut report = Report { lines: Vec::new() };
        check_speech(&mut report, status);
        report
            .lines
            .into_iter()
            .map(|(level, _, text)| (level, text))
            .collect()
    }

    fn connected(engine: &Value, stt: &str, tts: &str) -> Value {
        json!({
            "worker_connected": true,
            "speech": { "engine": engine, "stt": stt, "tts": tts },
        })
    }

    #[test]
    fn a_service_that_is_down_fails() {
        let shown = lines(&connected(&json!("local"), "ok", "down"));
        let failed: Vec<&str> = shown
            .iter()
            .filter(|(level, _)| *level == Level::Fail)
            .map(|(_, text)| text.as_str())
            .collect();
        assert_eq!(failed.len(), 1, "{shown:?}");
        assert!(failed[0].starts_with("text to speech is down"), "{shown:?}");
    }

    #[test]
    fn local_speech_with_nothing_down_is_all_well() {
        let shown = lines(&connected(&json!("local"), "ok", "ok"));
        assert!(
            shown.iter().all(|(level, _)| *level == Level::Ok),
            "{shown:?}"
        );
    }

    #[test]
    fn stand_ins_and_an_unsaid_engine_are_warned_of() {
        for engine in [json!("stand_ins"), Value::Null] {
            let shown = lines(&connected(&engine, "ok", "ok"));
            assert!(
                shown.iter().any(|(level, _)| *level == Level::Warn),
                "{engine}: {shown:?}"
            );
        }
    }

    #[test]
    fn an_older_hub_is_only_asked_about_the_connection() {
        assert_eq!(lines(&json!({ "worker_connected": true })).len(), 1);
        let shown = lines(&json!({ "worker_connected": false, "speech": null }));
        assert!(matches!(shown.as_slice(), [(Level::Warn, _)]), "{shown:?}");
    }
}
