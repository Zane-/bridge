//! What the hub owner and `bridge doctor` see about voice setup: what is configured, whether
//! `LiveKit` answers, whether a worker is connected and what it says of speech. No secret, or part
//! of one, is returned.

use std::time::Duration;

use bridge_core::{SpeechStatus, VoiceConfig, now_utc};
use reqwest::{Client, StatusCode};
use serde::Serialize;
use serde_json::json;

use super::token::mint;
use super::{VoiceRuntime, http_url};

const CHECK_TIMEOUT: Duration = Duration::from_secs(5);

/// How the hub is set up for calls.
#[derive(Debug, Serialize)]
pub struct SetupStatus {
    /// Calls are on.
    pub enabled: bool,
    /// The config asks for calls (`voice.enabled = true`).
    pub requested: bool,
    /// Why calls that were asked for are off.
    pub problem: Option<String>,
    /// The `LiveKit` address people's devices connect to.
    pub livekit_url: Option<String>,
    /// The environment variables the hub reads its secrets from.
    pub secrets: Vec<SecretStatus>,
    /// A voice worker is listening for calls.
    pub worker_connected: bool,
    /// What that worker says of speech, or `None` without one.
    pub speech: Option<SpeechStatus>,
}

/// One secret, by the name of its environment variable.
#[derive(Debug, Serialize)]
pub struct SecretStatus {
    /// Environment variable name.
    pub env: String,
    /// What the secret is.
    pub label: &'static str,
    /// The hub's environment has a value for it.
    pub set: bool,
}

/// One thing tried against `LiveKit`.
#[derive(Debug, Serialize)]
pub struct Check {
    /// It worked.
    pub ok: bool,
    /// What happened, in words for the owner.
    pub detail: String,
}

/// What `LiveKit` said.
#[derive(Debug, Serialize)]
pub struct CheckReport {
    /// The hub's own requests, signed with the key and secret.
    pub server: Check,
    /// The address people's devices use, tried from the hub machine.
    pub address: Check,
}

/// Describes the setup. `env` reads the hub's environment.
pub fn status(
    config: &VoiceConfig,
    voice: Option<&VoiceRuntime>,
    speech: Option<SpeechStatus>,
    env: impl Fn(&str) -> Option<String>,
) -> SetupStatus {
    let secrets = [
        (&config.api_key_env, "LiveKit API key"),
        (&config.api_secret_env, "LiveKit API secret"),
        (&config.worker_token_env, "Voice worker secret"),
    ]
    .into_iter()
    .map(|(name, label)| SecretStatus {
        set: env(name).is_some_and(|value| !value.trim().is_empty()),
        env: name.clone(),
        label,
    })
    .collect();
    let problem = match voice {
        Some(_) => None,
        // Fails for the same reason it did when the hub started.
        None => VoiceRuntime::from_config(config, env).err(),
    };
    SetupStatus {
        enabled: voice.is_some(),
        requested: config.enabled || voice.is_some(),
        problem,
        livekit_url: voice
            .map(|voice| voice.url.clone())
            .or_else(|| config.livekit_url.clone()),
        secrets,
        worker_connected: speech.is_some(),
        speech,
    }
}

/// Tries `LiveKit` both ways: the hub's signed requests, and the address devices are given.
pub async fn check(voice: &VoiceRuntime) -> CheckReport {
    let client = Client::builder()
        .timeout(CHECK_TIMEOUT)
        .build()
        .unwrap_or_default();
    let (server, address) = tokio::join!(
        check_server(&client, voice),
        check_address(&client, &voice.url)
    );
    CheckReport { server, address }
}

fn failed(detail: String) -> Check {
    Check { ok: false, detail }
}

/// Lists rooms, which `LiveKit` allows only with the right key and secret.
async fn check_server(client: &Client, voice: &VoiceRuntime) -> Check {
    let now = now_utc().as_second();
    let token = mint(
        &voice.api_key,
        &voice.api_secret,
        "bridge-hub",
        "bridge-hub",
        &json!({ "roomList": true }),
        now,
        now + 60,
    );
    let api_url = &voice.api_url;
    let answer = client
        .post(format!("{api_url}/twirp/livekit.RoomService/ListRooms"))
        .bearer_auth(token)
        .json(&json!({}))
        .send()
        .await;
    match answer.map(|response| response.status()) {
        Ok(status) if status.is_success() => Check {
            ok: true,
            detail: "LiveKit accepts the hub's key and secret".to_string(),
        },
        Ok(StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) => failed(
            "LiveKit refused the API key and secret. They must match the `keys` entry in LiveKit's \
             config"
                .to_string(),
        ),
        Ok(status) => failed(format!(
            "{api_url} answered {status}, so it may not be a LiveKit server"
        )),
        Err(_) => failed(format!(
            "no answer from LiveKit at {api_url}. Is livekit-server running?"
        )),
    }
}

/// `LiveKit` answers a plain request at its root, so this shows the address reaches it.
async fn check_address(client: &Client, url: &str) -> Check {
    let answer = client.get(http_url(url)).send().await;
    match answer.map(|response| response.status()) {
        Ok(status) if status.is_success() => Check {
            ok: true,
            detail: format!("{url} answers from the hub machine"),
        },
        Ok(status) => failed(format!("{url} answered {status}")),
        Err(_) => failed(format!(
            "{url} does not answer from the hub machine. Check that LiveKit is running and, over \
             Tailscale, that `tailscale serve` forwards to it"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_which_secret_is_missing_without_showing_any() {
        let config = VoiceConfig {
            enabled: true,
            livekit_url: Some("wss://lk.example".to_string()),
            ..VoiceConfig::default()
        };
        let env = |name: &str| {
            (name != config.api_secret_env).then(|| format!("{name}-hidden-value-0123456789abcdef"))
        };
        let status = status(&config, None, None, env);
        assert!(!status.enabled);
        assert!(status.requested);
        assert_eq!(
            status.problem.as_deref(),
            Some("environment variable BRIDGE_LIVEKIT_API_SECRET is not set")
        );
        let set: Vec<bool> = status.secrets.iter().map(|secret| secret.set).collect();
        assert_eq!(set, [true, false, true]);
        let shown = serde_json::to_string(&status).unwrap_or_default();
        assert!(!shown.contains("hidden-value"), "{shown}");
    }

    #[test]
    fn a_hub_that_was_not_asked_for_calls_has_no_problem() {
        let status = status(&VoiceConfig::default(), None, None, |_| None);
        assert!(!status.requested);
        assert_eq!(status.problem, None);
    }
}
