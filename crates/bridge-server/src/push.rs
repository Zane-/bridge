//! Direct Apple Push Notification service (APNs) HTTP/2 sender and `HubEvent` push fanout worker.
//!
//! Uses ES256 (P-256) `.p8` token authentication directly against Apple's APNs endpoints with zero
//! third-party push relay. Automatically adapts sandbox vs. production endpoints on
//! `BadDeviceToken` and prunes `410 Unregistered` tokens from SQLite.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use bridge_core::{
    ApprovalRequest, ApprovalState, BridgeResult, BridgeStore, HubEvent, ItemFilter, ItemStatus,
    Message, MessageSource, NotificationPreferences, PushDevice, RESTART_DROP_EXTERNAL_REF_PREFIX,
    SENDTO_EXTERNAL_REF_PREFIX, SUBAGENT_CHANNEL_PREFIX, SessionRoute, SessionState,
    THREAD_OP_EXTERNAL_REF_PREFIX, WorkItem,
};
use bridge_mcp::{ProjectReach, reach};
use p256::ecdsa::signature::Signer;
use p256::ecdsa::{Signature, SigningKey};
use p256::pkcs8::DecodePrivateKey;
use reqwest::Client;
use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::{broadcast, watch};
use tracing::{debug, info, warn};

const APNS_PRODUCTION_HOST: &str = "https://api.push.apple.com";
const APNS_SANDBOX_HOST: &str = "https://api.sandbox.push.apple.com";
const APNS_JWT_REFRESH_SECS: u64 = 45 * 60;

/// Environment variable pointing to the Apple APNs `.p8` private key file.
pub const ENV_APNS_KEY_PATH: &str = "BRIDGE_APNS_KEY_PATH";
/// Environment variable for the 10-character Apple APNs Key ID.
pub const ENV_APNS_KEY_ID: &str = "BRIDGE_APNS_KEY_ID";
/// Environment variable for the 10-character Apple Developer Team ID.
pub const ENV_APNS_TEAM_ID: &str = "BRIDGE_APNS_TEAM_ID";
/// Optional fallback iOS bundle identifier (`apns-topic`) if a device didn't specify one.
pub const ENV_APNS_BUNDLE_ID: &str = "BRIDGE_APNS_BUNDLE_ID";
/// Optional forced APNs sandbox override (`"true"` / `"false"`).
pub const ENV_APNS_SANDBOX: &str = "BRIDGE_APNS_SANDBOX";

/// Non-secret diagnostic snapshot of Hub APNs configuration exposed to Settings UI.
#[allow(clippy::struct_excessive_bools)] // Independent diagnostic flags for APNs credential setup status
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ApnsStatus {
    /// `true` when the `.p8` key, Key ID, and Team ID are all loaded and ready to send.
    pub configured: bool,
    /// Whether `BRIDGE_APNS_KEY_ID` is set.
    pub key_id_configured: bool,
    /// Whether `BRIDGE_APNS_TEAM_ID` is set.
    pub team_id_configured: bool,
    /// Whether the `.p8` key file exists and parsed cleanly as an ECDSA P-256 key.
    pub key_file_present: bool,
    /// Expected path to the `.p8` key file (for setup guidance).
    pub key_path: String,
    /// List of missing setup items when `configured == false`.
    pub missing: Vec<String>,
    /// Optional parse error if the `.p8` file exists but failed to load.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Notification category matching user-configurable preferences.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PushCategory {
    /// Direct `@mention` or `@all` mention.
    DirectMention,
    /// New reply in a followed forum thread.
    FollowedThread,
    /// Tracked PR or work item transitioned to `merged`.
    PrMerged,
    /// Approval/decision card, paused session (`needs_input`), or blocked/changes-requested item.
    NeedsYou,
    /// Explicit test push triggered from Settings.
    Test,
}

/// Outbound push notification payload rendered into APNs JSON.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PushPayload {
    /// Preference category that triggered this alert.
    pub category: PushCategory,
    /// Bold notification title.
    pub title: String,
    /// Optional secondary subtitle (e.g. project/channel).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    /// Concise notification body text.
    pub body: String,
    /// Owning project slug for deep-linking.
    pub project_slug: String,
    /// Optional channel name (`general`, `thread:<id>`, `item:<id>`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    /// Optional forum thread ID for tap deep-linking.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    /// Optional work item / PR ID for tap deep-linking.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub item_id: Option<String>,
    /// Optional approval card ID for tap deep-linking.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approval_id: Option<String>,
    /// Optional iOS app icon badge count.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub badge: Option<u32>,
}

impl PushPayload {
    /// Serializes this payload into Apple's APNs JSON format.
    #[must_use]
    pub fn to_apns_json(&self) -> Value {
        let mut alert = serde_json::Map::new();
        alert.insert("title".to_string(), json!(self.title));
        if let Some(ref sub) = self.subtitle {
            alert.insert("subtitle".to_string(), json!(sub));
        }
        alert.insert("body".to_string(), json!(self.body));

        let thread_group = self
            .thread_id
            .as_ref()
            .map(|id| format!("thread:{id}"))
            .or_else(|| self.item_id.as_ref().map(|id| format!("item:{id}")))
            .or_else(|| self.channel.clone())
            .unwrap_or_else(|| self.project_slug.clone());

        let mut aps = serde_json::Map::new();
        aps.insert("alert".to_string(), Value::Object(alert));
        aps.insert("sound".to_string(), json!("default"));
        aps.insert("thread-id".to_string(), json!(thread_group));
        if let Some(badge) = self.badge {
            aps.insert("badge".to_string(), json!(badge));
        }

        let mut bridge_meta = serde_json::Map::new();
        bridge_meta.insert("category".to_string(), json!(self.category));
        bridge_meta.insert("project_slug".to_string(), json!(self.project_slug));
        if let Some(ref ch) = self.channel {
            bridge_meta.insert("channel".to_string(), json!(ch));
        }
        if let Some(ref tid) = self.thread_id {
            bridge_meta.insert("thread_id".to_string(), json!(tid));
        }
        if let Some(ref iid) = self.item_id {
            bridge_meta.insert("item_id".to_string(), json!(iid));
        }
        if let Some(ref aid) = self.approval_id {
            bridge_meta.insert("approval_id".to_string(), json!(aid));
        }

        json!({
            "aps": Value::Object(aps),
            "bridge": Value::Object(bridge_meta),
        })
    }
}

/// Summary returned by `POST /api/push/test`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TestPushReport {
    /// Whether APNs credentials are configured on the Hub.
    pub apns_configured: bool,
    /// Number of registered iOS devices targeted.
    pub devices_targeted: usize,
    /// Number of deliveries accepted by APNs (`200 OK`).
    pub sent: usize,
    /// Number of deliveries that failed or were skipped.
    pub failed: usize,
    /// Human-readable delivery notes or APNs rejection reasons.
    pub details: Vec<String>,
}

struct CachedJwt {
    token: String,
    issued_at: u64,
}

struct ApnsCredentials {
    signing_key: SigningKey,
    key_id: String,
    team_id: String,
    default_bundle_id: Option<String>,
    sandbox_override: Option<bool>,
    jwt_cache: Mutex<Option<CachedJwt>>,
}

/// Runtime push notification service attached to [`crate::AppState`].
pub struct PushService {
    http: Client,
    status: ApnsStatus,
    creds: Option<ApnsCredentials>,
}

impl std::fmt::Debug for PushService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PushService")
            .field("status", &self.status)
            .finish_non_exhaustive()
    }
}

impl PushService {
    /// Creates a disabled `PushService` (used in unit tests or minimal `AppState::new`).
    #[must_use]
    pub fn disabled() -> Self {
        let http = Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(15))
            .build()
            .unwrap_or_else(|_| Client::new());
        Self {
            http,
            status: ApnsStatus {
                configured: false,
                key_id_configured: false,
                team_id_configured: false,
                key_file_present: false,
                key_path: "~/.local/share/bridge/apns.p8".to_string(),
                missing: vec![
                    ENV_APNS_KEY_ID.to_string(),
                    ENV_APNS_TEAM_ID.to_string(),
                    "apns.p8".to_string(),
                ],
                error: None,
            },
            creds: None,
        }
    }

    /// Loads APNs configuration from environment variables and `<data_dir>/apns.p8`.
    #[must_use]
    pub fn from_env(data_dir: &Path) -> Self {
        let default_key_path = data_dir.join("apns.p8");
        let key_path = std::env::var(ENV_APNS_KEY_PATH)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map_or(default_key_path, PathBuf::from);
        let key_id = std::env::var(ENV_APNS_KEY_ID)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let team_id = std::env::var(ENV_APNS_TEAM_ID)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let default_bundle_id = std::env::var(ENV_APNS_BUNDLE_ID)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let sandbox_override = std::env::var(ENV_APNS_SANDBOX).ok().and_then(|raw| {
            match raw.trim().to_ascii_lowercase().as_str() {
                "1" | "true" | "yes" | "sandbox" | "dev" | "development" => Some(true),
                "0" | "false" | "no" | "prod" | "production" => Some(false),
                _ => None,
            }
        });

        let mut missing = Vec::new();
        if key_id.is_none() {
            missing.push(ENV_APNS_KEY_ID.to_string());
        }
        if team_id.is_none() {
            missing.push(ENV_APNS_TEAM_ID.to_string());
        }

        let mut parse_error: Option<String> = None;
        let parsed_key = if key_path.is_file() {
            match std::fs::read_to_string(&key_path) {
                Ok(pem) => match SigningKey::from_pkcs8_pem(&pem) {
                    Ok(sk) => Some(sk),
                    Err(err) => {
                        parse_error = Some(format!("invalid APNs .p8 private key: {err}"));
                        None
                    }
                },
                Err(err) => {
                    parse_error = Some(format!("could not read '{}': {err}", key_path.display()));
                    None
                }
            }
        } else {
            missing.push(format!("APNs .p8 key file at {}", key_path.display()));
            None
        };

        let key_file_present = parsed_key.is_some();
        let configured = key_id.is_some() && team_id.is_some() && key_file_present;
        let status = ApnsStatus {
            configured,
            key_id_configured: key_id.is_some(),
            team_id_configured: team_id.is_some(),
            key_file_present,
            key_path: key_path.display().to_string(),
            missing,
            error: parse_error,
        };

        let http = Client::builder()
            .http2_prior_knowledge()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(15))
            .build()
            .unwrap_or_else(|_| Client::new());

        let creds = match (parsed_key, key_id, team_id) {
            (Some(signing_key), Some(key_id), Some(team_id)) => Some(ApnsCredentials {
                signing_key,
                key_id,
                team_id,
                default_bundle_id,
                sandbox_override,
                jwt_cache: Mutex::new(None),
            }),
            _ => None,
        };

        if configured {
            info!(key_path = %status.key_path, "Direct APNs iOS push notifications enabled");
        } else {
            debug!(
                missing = ?status.missing,
                error = ?status.error,
                "APNs push credentials not yet configured; device registration & preferences remain active"
            );
        }

        Self {
            http,
            status,
            creds,
        }
    }

    /// Returns a non-secret status snapshot for Settings UI and diagnostics.
    #[must_use]
    pub fn status(&self) -> ApnsStatus {
        self.status.clone()
    }

    /// Sends a test notification to every registered iOS device owned by `agent_id`.
    pub async fn send_test_to_agent(
        &self,
        store: &dyn BridgeStore,
        agent_id: &str,
    ) -> TestPushReport {
        let devices: Vec<PushDevice> = store
            .list_push_devices(Some(agent_id))
            .await
            .unwrap_or_default()
            .into_iter()
            .filter(|d| d.platform.eq_ignore_ascii_case("ios"))
            .collect();

        if !self.status.configured {
            return TestPushReport {
                apns_configured: false,
                devices_targeted: devices.len(),
                sent: 0,
                failed: 0,
                details: vec![format!(
                    "APNs is not configured on the Hub yet (missing: {}).",
                    self.status.missing.join(", ")
                )],
            };
        }

        if devices.is_empty() {
            return TestPushReport {
                apns_configured: true,
                devices_targeted: 0,
                sent: 0,
                failed: 0,
                details: vec![
                    "No iOS device token is registered yet. Enable iOS Notifications first."
                        .to_string(),
                ],
            };
        }

        let badge = match member_reaches(store).await {
            Ok(members) => {
                let reach = members.get(&agent_id.to_ascii_lowercase());
                badge_for(store, reach.unwrap_or(&ProjectReach::All)).await
            }
            Err(_) => None,
        };
        let payload = PushPayload {
            category: PushCategory::Test,
            title: "Bridge Notifications Ready".to_string(),
            subtitle: Some("Direct APNs push".to_string()),
            body: "Direct iOS push notifications from your Bridge Hub are working.".to_string(),
            project_slug: "bridge".to_string(),
            channel: None,
            thread_id: None,
            item_id: None,
            approval_id: None,
            badge,
        };

        let mut sent = 0usize;
        let mut failed = 0usize;
        let mut details = Vec::new();
        for device in &devices {
            match self.send_to_device(store, device, &payload).await {
                Ok(host_label) => {
                    sent += 1;
                    details.push(format!(
                        "Delivered to {} via APNs ({host_label})",
                        device.device_name.as_deref().unwrap_or("iOS device")
                    ));
                }
                Err(reason) => {
                    failed += 1;
                    details.push(format!(
                        "Failed for {}: {reason}",
                        device.device_name.as_deref().unwrap_or("iOS device")
                    ));
                }
            }
        }

        TestPushReport {
            apns_configured: true,
            devices_targeted: devices.len(),
            sent,
            failed,
            details,
        }
    }

    /// Sends `payload` to one registered iOS [`PushDevice`], handling `410 Unregistered` cleanup
    /// and single-retry sandbox/production auto-fallback on `BadDeviceToken`.
    ///
    /// # Errors
    /// Returns a human-readable delivery failure reason if APNs credentials are missing, the device
    /// platform is unsupported, or Apple APNs rejects the request.
    pub async fn send_to_device(
        &self,
        store: &dyn BridgeStore,
        device: &PushDevice,
        payload: &PushPayload,
    ) -> Result<&'static str, String> {
        let Some(ref creds) = self.creds else {
            return Err("APNs credentials not configured".to_string());
        };
        if !device.platform.eq_ignore_ascii_case("ios") {
            return Err(format!("unsupported push platform '{}'", device.platform));
        }

        let topic = if !device.bundle_id.trim().is_empty() {
            device.bundle_id.trim().to_string()
        } else if let Some(ref fallback) = creds.default_bundle_id {
            fallback.clone()
        } else {
            return Err("missing bundle_id / apns-topic".to_string());
        };

        let jwt = creds.bearer_jwt()?;
        let body = payload.to_apns_json();
        let initial_sandbox = creds.sandbox_override.unwrap_or(device.sandbox);

        match self
            .post_apns(initial_sandbox, &device.device_token, &topic, &jwt, &body)
            .await
        {
            Ok(()) => Ok(if initial_sandbox {
                "sandbox"
            } else {
                "production"
            }),
            Err(ApnsError::Unregistered) => {
                let _ = store
                    .unregister_push_device(None, &device.device_token)
                    .await;
                Err("device token unregistered (pruned)".to_string())
            }
            Err(ApnsError::BadDeviceToken) if creds.sandbox_override.is_none() => {
                let alt_sandbox = !initial_sandbox;
                match self
                    .post_apns(alt_sandbox, &device.device_token, &topic, &jwt, &body)
                    .await
                {
                    Ok(()) => {
                        let _ = store
                            .update_push_device_sandbox(&device.device_token, alt_sandbox)
                            .await;
                        info!(
                            agent = %device.agent_id,
                            sandbox = alt_sandbox,
                            "APNs auto-switched device environment after BadDeviceToken"
                        );
                        Ok(if alt_sandbox { "sandbox" } else { "production" })
                    }
                    Err(err) => Err(err.to_string()),
                }
            }
            Err(err) => Err(err.to_string()),
        }
    }

    async fn post_apns(
        &self,
        sandbox: bool,
        device_token: &str,
        topic: &str,
        jwt: &str,
        body: &Value,
    ) -> Result<(), ApnsError> {
        let host = if sandbox {
            APNS_SANDBOX_HOST
        } else {
            APNS_PRODUCTION_HOST
        };
        let url = format!("{host}/3/device/{device_token}");
        let resp = self
            .http
            .post(&url)
            .header("authorization", format!("bearer {jwt}"))
            .header("apns-topic", topic)
            .header("apns-push-type", "alert")
            .header("apns-priority", "10")
            .json(body)
            .send()
            .await
            .map_err(|err| ApnsError::Transport(err.to_string()))?;

        let status = resp.status();
        if status.is_success() {
            return Ok(());
        }

        let text = resp.text().await.unwrap_or_default();
        let reason = serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|v| v.get("reason")?.as_str().map(ToString::to_string))
            .unwrap_or(text);

        if status.as_u16() == 410 || reason.eq_ignore_ascii_case("Unregistered") {
            return Err(ApnsError::Unregistered);
        }
        if status.as_u16() == 400
            && (reason.eq_ignore_ascii_case("BadDeviceToken")
                || reason.eq_ignore_ascii_case("DeviceTokenNotForTopic"))
        {
            return Err(ApnsError::BadDeviceToken);
        }
        Err(ApnsError::Rejected {
            status: status.as_u16(),
            reason,
        })
    }
}

impl ApnsCredentials {
    fn bearer_jwt(&self) -> Result<String, String> {
        let now_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|err| format!("system clock error: {err}"))?
            .as_secs();

        if let Ok(guard) = self.jwt_cache.lock()
            && let Some(ref cached) = *guard
            && now_secs.saturating_sub(cached.issued_at) < APNS_JWT_REFRESH_SECS
        {
            return Ok(cached.token.clone());
        }

        let token = build_apns_jwt(&self.signing_key, &self.key_id, &self.team_id, now_secs);
        if let Ok(mut guard) = self.jwt_cache.lock() {
            *guard = Some(CachedJwt {
                token: token.clone(),
                issued_at: now_secs,
            });
        }
        Ok(token)
    }
}

#[derive(Debug)]
enum ApnsError {
    Unregistered,
    BadDeviceToken,
    Rejected { status: u16, reason: String },
    Transport(String),
}

impl std::fmt::Display for ApnsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unregistered => write!(f, "APNs 410 Unregistered"),
            Self::BadDeviceToken => write!(f, "APNs 400 BadDeviceToken"),
            Self::Rejected { status, reason } => write!(f, "APNs HTTP {status}: {reason}"),
            Self::Transport(msg) => write!(f, "APNs transport error: {msg}"),
        }
    }
}

/// Builds a compact RFC 7515 ES256 JWT (`header.claims.sig`) for Apple APNs token auth.
#[must_use]
pub fn build_apns_jwt(
    signing_key: &SigningKey,
    key_id: &str,
    team_id: &str,
    issued_at_secs: u64,
) -> String {
    let header_json = json!({
        "alg": "ES256",
        "kid": key_id,
    })
    .to_string();
    let claims_json = json!({
        "iss": team_id,
        "iat": issued_at_secs,
    })
    .to_string();
    let signing_input = format!(
        "{}.{}",
        URL_SAFE_NO_PAD.encode(header_json.as_bytes()),
        URL_SAFE_NO_PAD.encode(claims_json.as_bytes())
    );
    let sig: Signature = signing_key.sign(signing_input.as_bytes());
    let sig_b64 = URL_SAFE_NO_PAD.encode(sig.to_bytes());
    format!("{signing_input}.{sig_b64}")
}

/// Redacts a raw device token down to a short non-sensitive preview (`a1b2c3d4…9e8f`).
#[must_use]
pub fn redact_device_token(token: &str) -> String {
    let trimmed = token.trim();
    if trimmed.len() <= 12 {
        return "***".to_string();
    }
    let prefix = &trimmed[..6];
    let suffix = &trimmed[trimmed.len() - 4..];
    format!("{prefix}…{suffix}")
}

/// Evaluates whether `recipient` should receive a push for `msg`, respecting preferences and
/// prioritizing direct mentions over followed-thread alerts so a single message never duplicates.
#[must_use]
pub fn classify_message_push(
    msg: &Message,
    recipient: &str,
    prefs: &NotificationPreferences,
    follows_thread: bool,
    thread_title: Option<&str>,
    badge: Option<u32>,
) -> Option<PushPayload> {
    if !prefs.enabled || msg.author_id.eq_ignore_ascii_case(recipient) {
        return None;
    }
    if msg
        .external_ref
        .as_deref()
        .is_some_and(|r| r.starts_with(SENDTO_EXTERNAL_REF_PREFIX))
    {
        return None;
    }
    if msg.channel.starts_with(SUBAGENT_CHANNEL_PREFIX) {
        return None;
    }

    let is_thread_op = msg
        .external_ref
        .as_deref()
        .is_some_and(|r| r.starts_with(THREAD_OP_EXTERNAL_REF_PREFIX));
    let thread_id = msg.channel.strip_prefix("thread:").map(ToString::to_string);
    let item_id = msg.channel.strip_prefix("item:").map(ToString::to_string);
    let author = msg
        .author_display
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&msg.author_id);

    // Nothing restarts a dropped turn, so someone has to hear of it. The note names nobody.
    if msg.source == MessageSource::System
        && msg
            .external_ref
            .as_deref()
            .is_some_and(|r| r.starts_with(RESTART_DROP_EXTERNAL_REF_PREFIX))
    {
        return prefs.needs_you.then(|| PushPayload {
            category: PushCategory::NeedsYou,
            title: "A restart cut off a turn".to_string(),
            subtitle: Some(format!("{} · #{}", msg.project_slug, msg.channel)),
            body: truncate_push_body(&msg.body, 180),
            project_slug: msg.project_slug.clone(),
            channel: Some(msg.channel.clone()),
            thread_id,
            item_id,
            approval_id: None,
            badge,
        });
    }

    let directly_mentioned = msg.mentions.iter().any(|m| {
        let trimmed = m.trim();
        trimmed.eq_ignore_ascii_case(recipient) || trimmed.eq_ignore_ascii_case("all")
    });

    if directly_mentioned && prefs.direct_mentions {
        let subtitle = thread_title
            .map(ToString::to_string)
            .or_else(|| Some(format!("{} · #{}", msg.project_slug, msg.channel)));
        return Some(PushPayload {
            category: PushCategory::DirectMention,
            title: format!("{author} mentioned you"),
            subtitle,
            body: truncate_push_body(&msg.body, 180),
            project_slug: msg.project_slug.clone(),
            channel: Some(msg.channel.clone()),
            thread_id,
            item_id,
            approval_id: None,
            badge,
        });
    }

    if !is_thread_op && follows_thread && prefs.followed_threads && thread_id.is_some() {
        return Some(PushPayload {
            category: PushCategory::FollowedThread,
            title: thread_title.map_or_else(
                || "New reply in followed thread".to_string(),
                |t| format!("Reply in {t}"),
            ),
            subtitle: Some(format!("{author} · {}", msg.project_slug)),
            body: truncate_push_body(&msg.body, 180),
            project_slug: msg.project_slug.clone(),
            channel: Some(msg.channel.clone()),
            thread_id,
            item_id: None,
            approval_id: None,
            badge,
        });
    }

    None
}

/// Evaluates whether a newly pending [`ApprovalRequest`] should push to `recipient`.
#[must_use]
pub fn classify_approval_push(
    approval: &ApprovalRequest,
    recipient: &str,
    prefs: &NotificationPreferences,
    badge: Option<u32>,
) -> Option<PushPayload> {
    if !prefs.enabled
        || !prefs.needs_you
        || approval.state != ApprovalState::Pending
        || approval.requester_id.eq_ignore_ascii_case(recipient)
    {
        return None;
    }

    let thread_id = approval
        .channel
        .strip_prefix("thread:")
        .map(ToString::to_string);
    let item_id = approval
        .channel
        .strip_prefix("item:")
        .map(ToString::to_string);

    Some(PushPayload {
        category: PushCategory::NeedsYou,
        title: format!("Decision needed: {}", approval.title),
        subtitle: Some(format!(
            "{} · {}",
            approval.requester_id, approval.project_slug
        )),
        body: truncate_push_body(
            if approval.details.trim().is_empty() {
                &approval.target
            } else {
                &approval.details
            },
            180,
        ),
        project_slug: approval.project_slug.clone(),
        channel: Some(approval.channel.clone()),
        thread_id,
        item_id,
        approval_id: Some(approval.id.clone()),
        badge,
    })
}

/// Evaluates whether a [`WorkItem`] status transition should push (`prs_merged` or `needs_you`).
#[must_use]
pub fn classify_item_transition_push(
    item: &WorkItem,
    prev_status: Option<ItemStatus>,
    prefs: &NotificationPreferences,
    badge: Option<u32>,
) -> Option<PushPayload> {
    classify_item_transition_push_with_dependency_state(item, prev_status, prefs, badge, false)
}

/// Evaluates whether a [`WorkItem`] status transition should push (`prs_merged` or `needs_you`),
/// suppressing `NeedsYou` alerts when the item is blocked strictly on an open upstream dependency.
#[must_use]
pub fn classify_item_transition_push_with_dependency_state(
    item: &WorkItem,
    prev_status: Option<ItemStatus>,
    prefs: &NotificationPreferences,
    badge: Option<u32>,
    has_open_dependency: bool,
) -> Option<PushPayload> {
    if !prefs.enabled || prev_status == Some(item.status) {
        return None;
    }

    let label = item.pr_number.map_or_else(
        || item.title.clone(),
        |n| format!("PR #{n}: {}", item.title),
    );

    match item.status {
        ItemStatus::Merged if prefs.prs_merged => Some(PushPayload {
            category: PushCategory::PrMerged,
            title: "PR merged".to_string(),
            subtitle: Some(item.project_slug.clone()),
            body: truncate_push_body(&label, 180),
            project_slug: item.project_slug.clone(),
            channel: None,
            thread_id: None,
            item_id: Some(item.id.clone()),
            approval_id: None,
            badge,
        }),
        ItemStatus::Blocked if prefs.needs_you && !has_open_dependency => Some(PushPayload {
            category: PushCategory::NeedsYou,
            title: "Blocked — needs you".to_string(),
            subtitle: Some(item.project_slug.clone()),
            body: truncate_push_body(&label, 180),
            project_slug: item.project_slug.clone(),
            channel: None,
            thread_id: None,
            item_id: Some(item.id.clone()),
            approval_id: None,
            badge,
        }),
        _ => None,
    }
}

/// Evaluates whether a [`SessionRoute`] transitioning into `NeedsInput` should push (`needs_you`).
#[must_use]
pub fn classify_session_transition_push(
    route: &SessionRoute,
    prev_state: Option<SessionState>,
    prefs: &NotificationPreferences,
    badge: Option<u32>,
) -> Option<PushPayload> {
    if !prefs.enabled
        || !prefs.needs_you
        || route.state != SessionState::NeedsInput
        || prev_state == Some(SessionState::NeedsInput)
    {
        return None;
    }

    let thread_id = route
        .scope_key
        .strip_prefix("thread:")
        .map(ToString::to_string);
    let item_id = route
        .scope_key
        .strip_prefix("item:")
        .map(ToString::to_string);
    let body = route
        .last_error
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("Paused and waiting for your input");

    Some(PushPayload {
        category: PushCategory::NeedsYou,
        title: format!("{} needs your input", route.agent_id),
        subtitle: Some(route.project_slug.clone()),
        body: truncate_push_body(body, 180),
        project_slug: route.project_slug.clone(),
        channel: Some(route.reply_channel.clone()),
        thread_id,
        item_id,
        approval_id: None,
        badge,
    })
}

fn truncate_push_body(raw: &str, max_chars: usize) -> String {
    let flat: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = flat.chars();
    let taken: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{taken}…")
    } else {
        taken
    }
}

/// Background task subscribing to `HubEvent`s and dispatching APNs pushes per user preferences.
pub async fn run_push_worker(
    store: Arc<dyn BridgeStore>,
    push: Arc<PushService>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let mut item_statuses: BTreeMap<String, ItemStatus> = store
        .list_items(ItemFilter::default())
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|i| (i.id, i.status))
        .collect();
    let mut route_states: BTreeMap<String, SessionState> = store
        .list_session_routes(bridge_core::DispatchRouteFilter::default())
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|r| (r.id, r.state))
        .collect();
    let mut seen_pending_approvals: BTreeSet<String> = store
        .list_approvals(bridge_core::ApprovalFilter {
            project_slug: None,
            channel: None,
            state: Some(ApprovalState::Pending),
            limit: Some(200),
        })
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|a| a.id)
        .collect();

    let mut rx = store.subscribe();
    loop {
        tokio::select! {
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    break;
                }
            }
            event = rx.recv() => {
                match event {
                    Ok(ev) => {
                        handle_hub_event(
                            &*store,
                            &push,
                            ev,
                            &mut item_statuses,
                            &mut route_states,
                            &mut seen_pending_approvals,
                        ).await;
                    }
                    Err(broadcast::error::RecvError::Lagged(n)) => {
                        warn!(skipped = n, "push worker lagged behind HubEvent broadcast");
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        }
    }
}

async fn handle_hub_event(
    store: &dyn BridgeStore,
    push: &PushService,
    event: HubEvent,
    item_statuses: &mut BTreeMap<String, ItemStatus>,
    route_states: &mut BTreeMap<String, SessionState>,
    seen_pending_approvals: &mut BTreeSet<String>,
) {
    // Always keep transition state maps up to date even before APNs credentials are loaded.
    match &event {
        HubEvent::ItemUpdated(item) => {
            let prev = item_statuses.insert(item.id.clone(), item.status);
            if !push.status.configured {
                return;
            }
            let has_open_dep = item.blocked_by.iter().any(|bid| {
                item_statuses
                    .get(bid)
                    .is_some_and(|st| !matches!(st, ItemStatus::Merged | ItemStatus::Closed))
            });
            let audience = Audience::Project(&item.project_slug);
            dispatch_for_all_recipients(store, push, audience, |_recipient, prefs, badge| {
                classify_item_transition_push_with_dependency_state(
                    item,
                    prev,
                    prefs,
                    badge,
                    has_open_dep,
                )
            })
            .await;
        }
        HubEvent::SessionUpdated(route) => {
            let prev = route_states.insert(route.id.clone(), route.state);
            if !push.status.configured {
                return;
            }
            dispatch_for_all_recipients(
                store,
                push,
                Audience::Owner,
                |_recipient, prefs, badge| {
                    classify_session_transition_push(route, prev, prefs, badge)
                },
            )
            .await;
        }
        HubEvent::ApprovalUpdated(approval) => {
            if approval.state != ApprovalState::Pending {
                seen_pending_approvals.remove(&approval.id);
                return;
            }
            if !seen_pending_approvals.insert(approval.id.clone()) || !push.status.configured {
                return;
            }
            // Only the owner can decide a card.
            dispatch_for_all_recipients(store, push, Audience::Owner, |recipient, prefs, badge| {
                classify_approval_push(approval, recipient, prefs, badge)
            })
            .await;
        }
        HubEvent::MessagePosted(msg) => {
            if !push.status.configured {
                return;
            }
            let thread_id = msg.channel.strip_prefix("thread:");
            let (followers, thread_title) = if let Some(tid) = thread_id {
                let f: BTreeSet<String> = store
                    .list_thread_followers(tid)
                    .await
                    .unwrap_or_default()
                    .into_iter()
                    .map(|s| s.to_ascii_lowercase())
                    .collect();
                let title = store.get_thread(tid).await.ok().map(|t| t.title);
                (f, title)
            } else {
                (BTreeSet::new(), None)
            };

            let audience = Audience::Project(&msg.project_slug);
            dispatch_for_all_recipients(store, push, audience, |recipient, prefs, badge| {
                let follows = followers.contains(&recipient.to_ascii_lowercase());
                classify_message_push(
                    msg,
                    recipient,
                    prefs,
                    follows,
                    thread_title.as_deref(),
                    badge,
                )
            })
            .await;
        }
        _ => {}
    }
}

/// Who may hear about an event.
#[derive(Debug, Clone, Copy)]
enum Audience<'a> {
    /// The hub owner only: it asks for something only they can do.
    Owner,
    /// The owner, and members of this project.
    Project(&'a str),
}

/// One handle's registered iOS devices and the badge they should show.
struct Recipient {
    agent_id: String,
    devices: Vec<PushDevice>,
    badge: Option<u32>,
}

/// The projects of every handle a member has held. A handle that isn't here is the owner's.
async fn member_reaches(store: &dyn BridgeStore) -> BridgeResult<BTreeMap<String, ProjectReach>> {
    let memberships = store.list_project_memberships(None, None).await?;
    let mut projects: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for token in store.list_tokens().await? {
        let Some(member_id) = token.member_id else {
            continue;
        };
        // Listed even with no live token, or the handle would pass for the owner's.
        let reached = projects
            .entry(token.agent_id.to_ascii_lowercase())
            .or_default();
        // Revoking a member revokes their tokens too.
        if token.revoked_at.is_none() {
            reached.extend(
                memberships
                    .iter()
                    .filter(|membership| membership.member_id == member_id)
                    .map(|membership| membership.project_slug.clone()),
            );
        }
    }
    Ok(projects
        .into_iter()
        .map(|(handle, reached)| (handle, ProjectReach::Only(reached)))
        .collect())
}

async fn badge_for(store: &dyn BridgeStore, reach: &ProjectReach) -> Option<u32> {
    let pending = reach::count_pending_approvals(store, reach).await;
    u32::try_from(pending.unwrap_or(0)).ok()
}

/// The registered iOS devices `audience` covers, by handle.
async fn recipients(
    store: &dyn BridgeStore,
    audience: Audience<'_>,
) -> BridgeResult<Vec<Recipient>> {
    let mut by_agent: BTreeMap<String, Vec<PushDevice>> = BTreeMap::new();
    for dev in store.list_push_devices(None).await? {
        if dev.platform.eq_ignore_ascii_case("ios") {
            by_agent
                .entry(dev.agent_id.to_ascii_lowercase())
                .or_default()
                .push(dev);
        }
    }
    if by_agent.is_empty() {
        return Ok(Vec::new());
    }

    let members = member_reaches(store).await?;
    let mut found = Vec::with_capacity(by_agent.len());
    for (agent_id, devices) in by_agent {
        let reach = members.get(&agent_id).unwrap_or(&ProjectReach::All);
        let covered = match audience {
            Audience::Owner => reach.is_all(),
            Audience::Project(project) => reach.includes(project),
        };
        if covered {
            found.push(Recipient {
                badge: badge_for(store, reach).await,
                agent_id,
                devices,
            });
        }
    }
    Ok(found)
}

async fn dispatch_for_all_recipients<F>(
    store: &dyn BridgeStore,
    push: &PushService,
    audience: Audience<'_>,
    make_payload: F,
) where
    F: Fn(&str, &NotificationPreferences, Option<u32>) -> Option<PushPayload>,
{
    // With membership unknown, sending nothing is the only safe choice.
    let found = match recipients(store, audience).await {
        Ok(found) => found,
        Err(err) => {
            warn!(error = %err, "skipped a push whose recipients could not be checked");
            return;
        }
    };

    for Recipient {
        agent_id,
        devices,
        badge,
    } in found
    {
        let prefs = store
            .get_notification_prefs(&agent_id)
            .await
            .unwrap_or_else(|_| NotificationPreferences::defaults_for(&agent_id));
        let Some(payload) = make_payload(&agent_id, &prefs, badge) else {
            continue;
        };
        for device in &devices {
            if let Err(err) = push.send_to_device(store, device, &payload).await {
                warn!(
                    agent = %agent_id,
                    category = ?payload.category,
                    error = %err,
                    "failed to deliver APNs push"
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use bridge_core::{AgentRole, CreateToken, MemberRole};
    use bridge_store::SqliteStore;
    use serde_json::from_value;

    use super::*;

    async fn device(store: &SqliteStore, agent_id: &str) {
        let input = from_value(json!({
            "agent_id": agent_id,
            "platform": "ios",
            "device_token": format!("{agent_id}-device"),
            "bundle_id": "com.example.bridge",
        }))
        .expect("device input");
        store
            .register_push_device(input)
            .await
            .expect("register device");
    }

    /// Each recipient of `audience` with the badge they would be shown.
    async fn reached(store: &SqliteStore, audience: Audience<'_>) -> Vec<(String, Option<u32>)> {
        recipients(store, audience)
            .await
            .expect("recipients")
            .into_iter()
            .map(|recipient| (recipient.agent_id, recipient.badge))
            .collect()
    }

    #[tokio::test]
    async fn a_members_devices_hear_only_about_their_projects() {
        let store = SqliteStore::open_in_memory().expect("store");
        for slug in ["alpha", "beta"] {
            let project = from_value(json!({ "slug": slug, "name": slug })).expect("project");
            store.upsert_project(project).await.expect("add project");
            let card = from_value(json!({
                "project_slug": slug,
                "channel": "general",
                "requester_id": "builder",
                "action_kind": "deploy",
                "target": slug,
                "title": "Deploy",
            }))
            .expect("approval input");
            store.create_approval(card).await.expect("add approval");
        }
        let sam = store.create_member("Sam").await.expect("member");
        store
            .set_project_membership(&sam.id, "alpha", MemberRole::Viewer)
            .await
            .expect("membership");
        let token = || CreateToken {
            name: "sam".to_string(),
            agent_id: "Sam".to_string(),
            role: AgentRole::Agent,
            model: None,
        };
        let first = store
            .create_member_token(&sam.id, token())
            .await
            .expect("member token");
        device(&store, "owner").await;
        device(&store, "sam").await;

        let owner = || ("owner".to_string(), Some(2));
        let member = || ("sam".to_string(), Some(1));
        assert_eq!(
            reached(&store, Audience::Project("alpha")).await,
            [owner(), member()]
        );
        assert_eq!(reached(&store, Audience::Project("beta")).await, [owner()]);
        assert_eq!(reached(&store, Audience::Owner).await, [owner()]);

        // With no live token the handle hears nothing, and still isn't taken for the owner's.
        store
            .revoke_token(&first.record.id)
            .await
            .expect("revoke token");
        assert_eq!(reached(&store, Audience::Project("alpha")).await, [owner()]);
        assert_eq!(reached(&store, Audience::Owner).await, [owner()]);

        store
            .create_member_token(&sam.id, token())
            .await
            .expect("replacement token");
        assert_eq!(
            reached(&store, Audience::Project("alpha")).await,
            [owner(), member()]
        );

        store.revoke_member(&sam.id).await.expect("revoke");
        assert_eq!(reached(&store, Audience::Project("alpha")).await, [owner()]);
    }

    #[test]
    fn classify_message_push_skips_subagent_channels() {
        let prefs = NotificationPreferences::defaults_for("owner");
        let msg = bridge_core::Message {
            seq: 42,
            project_slug: "alpha".to_string(),
            channel: "subagent:sub-12345678".to_string(),
            author_id: "opus-mac".to_string(),
            author_display: Some("Opus".to_string()),
            author_role: Some(AgentRole::Agent),
            body: "@all @owner finished subagent task".to_string(),
            mentions: vec!["all".to_string(), "owner".to_string()],
            source: bridge_core::MessageSource::Mcp,
            external_ref: None,
            pinned: false,
            quiet: false,
            created_at: "2026-12-30T12:00:00Z".to_string(),
            reads: Vec::new(),
            not_started: Vec::new(),
        };
        assert!(classify_message_push(&msg, "owner", &prefs, true, None, Some(1)).is_none());
    }

    #[test]
    fn a_dropped_turn_note_needs_you_without_naming_anyone() {
        let mut prefs = NotificationPreferences::defaults_for("owner");
        let mut msg = bridge_core::Message {
            seq: 43,
            project_slug: "alpha".to_string(),
            channel: "item:abc".to_string(),
            author_id: "bridge".to_string(),
            author_display: Some("Bridge".to_string()),
            author_role: Some(AgentRole::Agent),
            body: "[Turn cut off] A restart cut off opus-mac's turn".to_string(),
            mentions: Vec::new(),
            source: bridge_core::MessageSource::System,
            external_ref: Some("restart-drop:drun-1".to_string()),
            pinned: false,
            quiet: false,
            created_at: "2026-12-30T12:00:00Z".to_string(),
            reads: Vec::new(),
            not_started: Vec::new(),
        };
        let push = classify_message_push(&msg, "owner", &prefs, false, None, None)
            .expect("a dropped turn pushes");
        assert_eq!(push.category, PushCategory::NeedsYou);
        assert_eq!(push.item_id.as_deref(), Some("abc"));

        prefs.needs_you = false;
        assert!(classify_message_push(&msg, "owner", &prefs, false, None, None).is_none());
        prefs.needs_you = true;
        msg.source = bridge_core::MessageSource::Mcp;
        assert!(classify_message_push(&msg, "owner", &prefs, false, None, None).is_none());
    }
}
