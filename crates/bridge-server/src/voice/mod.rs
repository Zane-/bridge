//! Voice calls: LiveKit settings and secrets, and the voice worker's routes.
//!
//! The protocol is in `docs/voice-protocol.md`.

pub mod sessions;
pub mod setup;
pub mod token;
pub mod worker;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use bridge_core::{Call, VoiceConfig, now_utc};
use serde_json::json;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq as _;
use tracing::{info, warn};

use crate::voice::sessions::CallSessions;
use crate::voice::token::{VideoGrant, mint};

/// How long a LiveKit token can be used to connect.
pub const JOIN_TOKEN_SECS: i64 = 600;

/// Shortest worker secret the hub accepts.
pub const MIN_WORKER_TOKEN_CHARS: usize = 32;

/// Voice settings with their secrets, built only when calls are fully configured.
pub struct VoiceRuntime {
    url: String,
    api_url: String,
    api_key: String,
    api_secret: String,
    worker_digest: [u8; 32],
    /// Open event streams of the voice worker.
    worker_streams: AtomicUsize,
    /// Credentials of the agents' sessions in calls.
    pub sessions: CallSessions,
}

impl std::fmt::Debug for VoiceRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VoiceRuntime")
            .field("url", &self.url)
            .finish_non_exhaustive()
    }
}

/// A LiveKit token and where to use it.
#[derive(Debug, serde::Serialize)]
pub struct Ticket {
    /// LiveKit server URL.
    pub url: String,
    /// Identity in the room.
    pub identity: String,
    /// Signed LiveKit access token.
    pub token: String,
    /// RFC 3339 time after which the token no longer connects.
    pub expires_at: String,
}

/// One of the voice worker's event streams.
#[derive(Debug)]
pub struct WorkerConnection(Arc<VoiceRuntime>);

impl Drop for WorkerConnection {
    fn drop(&mut self) {
        self.0.worker_streams.fetch_sub(1, Ordering::Relaxed);
    }
}

/// The LiveKit room of a call.
#[must_use]
pub fn room_name(call_id: &str) -> String {
    format!("bridge-call-{call_id}")
}

/// Reads voice settings and their secrets. A half-configured hub logs why and leaves calls off.
#[must_use]
pub fn load(config: &VoiceConfig) -> Option<Arc<VoiceRuntime>> {
    match VoiceRuntime::from_config(config, |name| std::env::var(name).ok()) {
        Ok(Some(voice)) => {
            info!(url = %voice.url, "voice calls are on");
            Some(Arc::new(voice))
        }
        Ok(None) => None,
        Err(reason) => {
            warn!(%reason, "voice calls are off");
            None
        }
    }
}

impl VoiceRuntime {
    /// Builds the runtime, or `None` when voice is not enabled.
    ///
    /// # Errors
    /// Returns what is missing when voice is enabled but cannot work. No value is quoted.
    pub fn from_config(
        config: &VoiceConfig,
        env: impl Fn(&str) -> Option<String>,
    ) -> Result<Option<Self>, String> {
        if !config.enabled {
            return Ok(None);
        }
        let secret = |name: &str| {
            env(name)
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty())
                .ok_or_else(|| format!("environment variable {name} is not set"))
        };
        let url = config
            .livekit_url
            .as_deref()
            .map(|url| url.trim().trim_end_matches('/').to_string())
            .filter(|url| !url.is_empty())
            .ok_or("voice.livekit_url is not set")?;
        let api_url = match config.livekit_api_url.as_deref().map(str::trim) {
            Some(api) if !api.is_empty() => api.trim_end_matches('/').to_string(),
            // `ws://` becomes `http://` and `wss://` becomes `https://`.
            _ => url
                .strip_prefix("ws://")
                .map(|host| format!("http://{host}"))
                .or_else(|| {
                    url.strip_prefix("wss://")
                        .map(|host| format!("https://{host}"))
                })
                .unwrap_or_else(|| url.clone()),
        };
        if !api_url.starts_with("http://") && !api_url.starts_with("https://") {
            return Err(
                "voice.livekit_api_url (or livekit_url) must be an http, https, ws or wss URL"
                    .to_string(),
            );
        }
        let worker_token = secret(&config.worker_token_env)?;
        if worker_token.len() < MIN_WORKER_TOKEN_CHARS {
            return Err(format!(
                "{} must be at least {MIN_WORKER_TOKEN_CHARS} characters",
                config.worker_token_env
            ));
        }
        Ok(Some(Self {
            url,
            api_url,
            api_key: secret(&config.api_key_env)?,
            api_secret: secret(&config.api_secret_env)?,
            worker_digest: Sha256::digest(worker_token.as_bytes()).into(),
            worker_streams: AtomicUsize::new(0),
            sessions: CallSessions::default(),
        }))
    }

    /// Whether `presented` is the worker's secret.
    #[must_use]
    pub fn is_worker(&self, presented: &str) -> bool {
        // Comparing digests keeps the timing independent of how much of the secret matched.
        let digest: [u8; 32] = Sha256::digest(presented.as_bytes()).into();
        digest.ct_eq(&self.worker_digest).into()
    }

    /// Counts the worker as connected for as long as the returned value lives.
    #[must_use]
    pub fn connect_worker(self: &Arc<Self>) -> WorkerConnection {
        self.worker_streams.fetch_add(1, Ordering::Relaxed);
        WorkerConnection(Arc::clone(self))
    }

    /// Whether a voice worker is listening for calls.
    #[must_use]
    pub fn worker_connected(&self) -> bool {
        self.worker_streams.load(Ordering::Relaxed) > 0
    }

    /// A token for one identity in one call's room.
    #[must_use]
    pub fn ticket(&self, call: &Call, identity: &str, name: &str, grant: VideoGrant) -> Ticket {
        let now = now_utc().as_second();
        let expires = now + JOIN_TOKEN_SECS;
        Ticket {
            url: self.url.clone(),
            identity: identity.to_string(),
            token: mint(
                &self.api_key,
                &self.api_secret,
                identity,
                name,
                &grant.to_claim(&room_name(&call.id)),
                now,
                expires,
            ),
            expires_at: jiff::Timestamp::from_second(expires)
                .map_or_else(|_| String::new(), |at| at.to_string()),
        }
    }

    /// Closes an ended call's room, which disconnects whoever is still in it. A failure is logged:
    /// the call has ended either way.
    pub fn close_room(self: &Arc<Self>, call_id: &str) {
        let voice = Arc::clone(self);
        let room = room_name(call_id);
        tokio::spawn(async move {
            let now = now_utc().as_second();
            let token = mint(
                &voice.api_key,
                &voice.api_secret,
                "bridge-hub",
                "bridge-hub",
                &json!({ "roomCreate": true }),
                now,
                now + 60,
            );
            let sent = reqwest::Client::new()
                .post(format!(
                    "{}/twirp/livekit.RoomService/DeleteRoom",
                    voice.api_url
                ))
                .bearer_auth(token)
                .timeout(Duration::from_secs(5))
                .json(&json!({ "room": room }))
                .send()
                .await;
            match sent {
                // LiveKit answers 404 for a room nobody joined.
                Ok(response)
                    if response.status().is_success() || response.status().as_u16() == 404 => {}
                Ok(response) => warn!(status = %response.status(), "could not close a call's room"),
                Err(error) => warn!(%error, "could not close a call's room"),
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn configured() -> VoiceConfig {
        VoiceConfig {
            enabled: true,
            livekit_url: Some("wss://lk.example/".to_string()),
            ..VoiceConfig::default()
        }
    }

    #[allow(clippy::unnecessary_wraps)] // The shape `from_config` reads the environment with.
    fn env(name: &str) -> Option<String> {
        Some(format!("{name}-value-long-enough-to-be-a-secret"))
    }

    #[test]
    fn voice_is_off_unless_enabled_and_complete() {
        assert!(matches!(
            VoiceRuntime::from_config(&VoiceConfig::default(), env),
            Ok(None)
        ));
        let config = configured();
        for missing in [
            &config.api_key_env,
            &config.api_secret_env,
            &config.worker_token_env,
        ] {
            let without = |name: &str| env(name).filter(|_| name != missing);
            assert!(VoiceRuntime::from_config(&config, without).is_err());
        }
        assert!(VoiceRuntime::from_config(&config, |_| Some("short".to_string())).is_err());
        let not_http = VoiceConfig {
            livekit_api_url: Some("lk.example:7880".to_string()),
            ..configured()
        };
        assert!(VoiceRuntime::from_config(&not_http, env).is_err());
    }

    #[test]
    fn api_url_follows_the_client_url_and_secrets_stay_out_of_debug() -> Result<(), String> {
        let voice = VoiceRuntime::from_config(&configured(), env)?.ok_or("off")?;
        assert_eq!(voice.api_url, "https://lk.example");
        assert!(!format!("{voice:?}").contains("secret"));
        assert!(voice.is_worker("BRIDGE_VOICE_WORKER_TOKEN-value-long-enough-to-be-a-secret"));
        assert!(!voice.is_worker("BRIDGE_VOICE_WORKER_TOKEN-value"));
        Ok(())
    }
}
