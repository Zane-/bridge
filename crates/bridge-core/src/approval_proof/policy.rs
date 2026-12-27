//! Pinned keys and the checks that turn an assertion into a verified proof.

use std::collections::BTreeSet;
use std::net::IpAddr;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use p256::ecdsa::signature::Verifier as _;
use p256::ecdsa::{Signature, VerifyingKey};
use p256::pkcs8::DecodePublicKey as _;
use rand::RngCore as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use super::{
    ApprovalProof, ApprovalProofChallenge, ApprovalProofConfig, ApprovalProofInfo,
    ApprovalProofKeyConfig, ApprovalProofKeyInfo, ProofDecision, ProofRejection, VerifiedAssertion,
};
use crate::error::{BridgeError, BridgeResult};
use crate::types::ApprovalRequest;

const DOMAIN_SEPARATOR: &[u8] = b"bridge.approval-proof.v1\0";
const NONCE_BYTES: usize = 32;
const MIN_AUTHENTICATOR_DATA_BYTES: usize = 37;
const FLAG_USER_PRESENT: u8 = 0x01;
const FLAG_USER_VERIFIED: u8 = 0x04;
const MAX_ENCODED_BYTES: usize = 8 * 1024;
const MAX_KEY_LABEL_CHARS: usize = 80;

#[derive(Debug, Clone)]
struct PinnedKey {
    label: String,
    credential_id: Vec<u8>,
    verifying_key: VerifyingKey,
    fingerprint: String,
}

/// Checked, ready-to-use form of [`ApprovalProofConfig`]. The default is switched off.
#[derive(Debug, Clone, Default)]
pub struct ApprovalProofPolicy {
    enabled: bool,
    required: bool,
    rp_id: String,
    origins: Vec<String>,
    low_risk: BTreeSet<String>,
    keys: Vec<PinnedKey>,
}

#[derive(Deserialize)]
struct ClientData {
    #[serde(rename = "type")]
    kind: String,
    challenge: String,
    origin: String,
    #[serde(default, rename = "crossOrigin")]
    cross_origin: bool,
}

impl ApprovalProofPolicy {
    /// Checks a config section and prepares its keys.
    ///
    /// # Errors
    /// Returns [`BridgeError::InvalidInput`] when a switch, origin, or key can't work as written.
    pub fn from_config(config: &ApprovalProofConfig) -> BridgeResult<Self> {
        if config.required && !config.enabled {
            return Err(invalid("required = true needs enabled = true"));
        }
        let mut keys: Vec<PinnedKey> = Vec::with_capacity(config.keys.len());
        for entry in &config.keys {
            let key = PinnedKey::from_config(entry)?;
            if keys.iter().any(|k| k.credential_id == key.credential_id) {
                return Err(invalid("two keys have the same credential_id"));
            }
            keys.push(key);
        }
        if config.enabled {
            validate_rp_id(&config.rp_id)?;
            if config.origins.is_empty() {
                return Err(invalid("origins must list at least one origin"));
            }
            for origin in &config.origins {
                validate_origin(origin, &config.rp_id)?;
            }
            if keys.is_empty() {
                return Err(invalid("enabled = true needs at least one [[keys]] entry"));
            }
        }
        Ok(Self {
            enabled: config.enabled,
            required: config.required,
            rp_id: config.rp_id.clone(),
            origins: config.origins.clone(),
            low_risk: config
                .low_risk_action_kinds
                .iter()
                .map(|kind| normalize_kind(kind))
                .filter(|kind| !kind.is_empty())
                .collect(),
            keys,
        })
    }

    /// Whether the passkey step is offered at all.
    #[must_use]
    pub const fn enabled(&self) -> bool {
        self.enabled
    }

    /// Whether an approval of this kind can't be given or used without a verified proof.
    #[must_use]
    pub fn requires_proof(&self, action_kind: &str) -> bool {
        self.enabled && self.required && !self.low_risk.contains(&normalize_kind(action_kind))
    }

    /// Public view for the web app.
    #[must_use]
    pub fn info(&self) -> ApprovalProofInfo {
        ApprovalProofInfo {
            enabled: self.enabled,
            required: self.required,
            rp_id: self.rp_id.clone(),
            origins: self.origins.clone(),
            low_risk_action_kinds: self.low_risk.iter().cloned().collect(),
            keys: self
                .keys
                .iter()
                .map(|key| ApprovalProofKeyInfo {
                    label: key.label.clone(),
                    fingerprint: key.fingerprint.clone(),
                })
                .collect(),
        }
    }

    /// Builds the browser's request for a nonce that the store has just saved.
    #[must_use]
    pub fn challenge_for(
        &self,
        approval: &ApprovalRequest,
        decision: ProofDecision<'_>,
        nonce: String,
        expires_at: String,
    ) -> ApprovalProofChallenge {
        ApprovalProofChallenge {
            approval_id: approval.id.clone(),
            challenge: encode(&challenge_digest(&nonce, approval, decision)),
            nonce,
            rp_id: self.rp_id.clone(),
            credential_ids: self.keys.iter().map(|k| encode(&k.credential_id)).collect(),
            expires_at,
        }
    }

    /// Checks an assertion against the pinned keys, this card, and this decision.
    ///
    /// # Errors
    /// Returns the [`ProofRejection`] of the first check that fails.
    pub fn verify(
        &self,
        approval: &ApprovalRequest,
        decision: ProofDecision<'_>,
        proof: &ApprovalProof,
    ) -> Result<VerifiedAssertion, ProofRejection> {
        let credential_id = decode_part(&proof.credential_id)?;
        let key = self
            .keys
            .iter()
            .find(|key| key.credential_id == credential_id)
            .ok_or(ProofRejection::KeyNotPinned)?;

        let client_data_raw = decode_part(&proof.client_data_json)?;
        let client_data: ClientData = serde_json::from_slice(&client_data_raw)
            .map_err(|_| ProofRejection::Invalid("client data is not valid JSON"))?;
        if client_data.kind != "webauthn.get" {
            return Err(ProofRejection::Invalid("client data has the wrong type"));
        }
        if decode_part(&client_data.challenge)?
            != challenge_digest(&proof.nonce, approval, decision)
        {
            return Err(ProofRejection::Invalid(
                "the passkey signed a different card or decision",
            ));
        }
        if client_data.cross_origin || !self.origins.contains(&client_data.origin) {
            return Err(ProofRejection::Invalid(
                "the passkey was used on an unlisted origin",
            ));
        }

        let authenticator_data = decode_part(&proof.authenticator_data)?;
        let sign_count = check_authenticator_data(&authenticator_data, &self.rp_id)?;

        let signature = Signature::from_der(&decode_part(&proof.signature)?)
            .map_err(|_| ProofRejection::Invalid("the signature is malformed"))?;
        let mut signed = authenticator_data;
        signed.extend_from_slice(&Sha256::digest(&client_data_raw));
        key.verifying_key
            .verify(&signed, &signature)
            .map_err(|_| ProofRejection::Invalid("the signature does not match the passkey"))?;

        Ok(VerifiedAssertion {
            fingerprint: key.fingerprint.clone(),
            label: key.label.clone(),
            sign_count,
        })
    }
}

impl PinnedKey {
    fn from_config(entry: &ApprovalProofKeyConfig) -> BridgeResult<Self> {
        let label = entry.label.trim();
        if label.is_empty()
            || label.chars().count() > MAX_KEY_LABEL_CHARS
            || label.chars().any(char::is_control)
        {
            return Err(invalid(
                "a key needs a single-line label of 1 to 80 characters",
            ));
        }
        let credential_id = decode(&entry.credential_id)
            .filter(|raw| !raw.is_empty())
            .ok_or_else(|| invalid("credential_id must be base64url without padding"))?;
        let der = decode(&entry.public_key)
            .ok_or_else(|| invalid("public_key must be base64url without padding"))?;
        let verifying_key = VerifyingKey::from_public_key_der(&der)
            .map_err(|_| invalid("public_key must be a P-256 SubjectPublicKeyInfo"))?;
        let fingerprint = format!("SHA256:{}", hex::encode(Sha256::digest(&der)));
        if let Some(expected) = entry.fingerprint.as_deref()
            && !expected.trim().eq_ignore_ascii_case(&fingerprint)
        {
            return Err(invalid("fingerprint does not match public_key"));
        }
        Ok(Self {
            label: label.to_string(),
            credential_id,
            verifying_key,
            fingerprint,
        })
    }
}

/// Returns a fresh random nonce (base64url without padding).
#[must_use]
pub fn generate_proof_nonce() -> String {
    let mut raw = [0_u8; NONCE_BYTES];
    rand::rng().fill_bytes(&mut raw);
    encode(&raw)
}

/// Checks a newly created passkey and returns it as a config entry with its fingerprint.
///
/// This activates nothing. The entry counts only once a person has added it to the config file.
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] when the key isn't a usable P-256 passkey.
pub fn describe_proof_key(
    label: &str,
    credential_id: &str,
    public_key: &str,
) -> BridgeResult<ApprovalProofKeyConfig> {
    let mut entry = ApprovalProofKeyConfig {
        label: label.trim().to_string(),
        credential_id: credential_id.to_string(),
        public_key: public_key.to_string(),
        fingerprint: None,
    };
    entry.fingerprint = Some(PinnedKey::from_config(&entry)?.fingerprint);
    Ok(entry)
}

/// Formats a new key as TOML that a person can add to the hub's config file.
///
/// With `site` (relying party ID and origin) the text is a complete section that switches the
/// passkey step on. Without it the text is one more entry for an existing section.
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] if the section would be refused at startup.
pub fn proof_key_toml(
    entry: &ApprovalProofKeyConfig,
    site: Option<(&str, &str)>,
) -> BridgeResult<String> {
    #[derive(Serialize)]
    struct Section {
        approval_proof: ApprovalProofConfig,
    }
    #[derive(Serialize)]
    struct Keys<'a> {
        keys: [&'a ApprovalProofKeyConfig; 1],
    }
    #[derive(Serialize)]
    struct KeysOnly<'a> {
        approval_proof: Keys<'a>,
    }
    let text = if let Some((rp_id, origin)) = site {
        let config = ApprovalProofConfig {
            enabled: true,
            required: false,
            rp_id: rp_id.to_string(),
            origins: vec![origin.to_string()],
            low_risk_action_kinds: Vec::new(),
            keys: vec![entry.clone()],
        };
        ApprovalProofPolicy::from_config(&config)?;
        toml::to_string(&Section {
            approval_proof: config,
        })
    } else {
        toml::to_string(&KeysOnly {
            approval_proof: Keys { keys: [entry] },
        })
    };
    text.map_err(|err| invalid(&format!("cannot write TOML: {err}")))
}

fn challenge_digest(
    nonce: &str,
    approval: &ApprovalRequest,
    decision: ProofDecision<'_>,
) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(DOMAIN_SEPARATOR);
    let approves = if decision.approves { "1" } else { "0" };
    for field in [
        Some(nonce),
        Some(approval.id.as_str()),
        Some(approval.project_slug.as_str()),
        Some(approval.requester_id.as_str()),
        Some(approval.action_kind.as_str()),
        Some(approval.title.as_str()),
        Some(approval.target.as_str()),
        Some(approval.details.as_str()),
        approval.expires_at.as_deref(),
        Some(decision.decision),
        Some(approves),
        decision.note,
    ] {
        // A presence byte and a length before every field keep two cards from sharing one digest.
        hasher.update([u8::from(field.is_some())]);
        let bytes = field.unwrap_or_default().as_bytes();
        hasher.update(u64::try_from(bytes.len()).unwrap_or(u64::MAX).to_be_bytes());
        hasher.update(bytes);
    }
    hasher.finalize().into()
}

fn check_authenticator_data(data: &[u8], rp_id: &str) -> Result<u32, ProofRejection> {
    if data.len() < MIN_AUTHENTICATOR_DATA_BYTES {
        return Err(ProofRejection::Invalid("authenticator data is too short"));
    }
    let (rp_hash, rest) = data.split_at(32);
    if rp_hash != Sha256::digest(rp_id.as_bytes()).as_slice() {
        return Err(ProofRejection::Invalid(
            "the passkey belongs to another site",
        ));
    }
    let flags = rest[0];
    if flags & FLAG_USER_PRESENT == 0 || flags & FLAG_USER_VERIFIED == 0 {
        return Err(ProofRejection::Invalid(
            "the passkey was used without checking who the person is",
        ));
    }
    Ok(u32::from_be_bytes([rest[1], rest[2], rest[3], rest[4]]))
}

fn validate_rp_id(rp_id: &str) -> BridgeResult<()> {
    let well_formed = rp_id.split('.').all(|part| {
        !part.is_empty()
            && !part.starts_with('-')
            && !part.ends_with('-')
            && part
                .chars()
                .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-')
    });
    if !well_formed || rp_id.parse::<IpAddr>().is_ok() {
        return Err(invalid(
            "rp_id must be a lowercase host name such as localhost; IP addresses don't work",
        ));
    }
    Ok(())
}

fn validate_origin(origin: &str, rp_id: &str) -> BridgeResult<()> {
    let (scheme, authority) = origin
        .split_once("://")
        .ok_or_else(|| invalid("an origin must look like https://host or http://localhost:8420"))?;
    let (host, port) = match authority.split_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (authority, None),
    };
    let port_ok = port.is_none_or(|p| p.parse::<u16>().is_ok_and(|n| n != 0 && n.to_string() == p));
    let scheme_ok = scheme == "https" || (scheme == "http" && host == "localhost");
    if !scheme_ok || !port_ok || validate_rp_id(host).is_err() {
        return Err(invalid(&format!(
            "origin '{origin}' must be https, or http on localhost, with no path"
        )));
    }
    if host != rp_id && !host.ends_with(&format!(".{rp_id}")) {
        return Err(invalid(&format!(
            "origin '{origin}' does not belong to rp_id '{rp_id}'"
        )));
    }
    Ok(())
}

fn normalize_kind(kind: &str) -> String {
    kind.trim().to_ascii_lowercase()
}

fn invalid(detail: &str) -> BridgeError {
    BridgeError::InvalidInput(format!("approval_proof: {detail}"))
}

fn encode(raw: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(raw)
}

fn decode(value: &str) -> Option<Vec<u8>> {
    if value.len() > MAX_ENCODED_BYTES {
        return None;
    }
    URL_SAFE_NO_PAD.decode(value).ok()
}

fn decode_part(value: &str) -> Result<Vec<u8>, ProofRejection> {
    decode(value).ok_or(ProofRejection::Invalid(
        "a field is not base64url without padding",
    ))
}
