//! Optional passkey proof that a person confirmed an approval card in their own browser.
//!
//! A bearer token shows that a request came from *some* program that can read the token. A
//! `WebAuthn` assertion with user verification (Touch ID, Face ID, or a security key PIN) shows
//! that a person confirmed one exact decision. The keys that count are pinned in the startup
//! config, never in `bridge.db` and never over HTTP. The feature is off by default.
//!
//! The result is evidence and not absolute protection: a program that runs as the same system
//! user can still edit the config file and restart the hub.

mod policy;

use serde::{Deserialize, Serialize};

pub use policy::{ApprovalProofPolicy, describe_proof_key, generate_proof_nonce, proof_key_toml};

/// Lifetime in seconds of a single-use proof challenge.
pub const APPROVAL_PROOF_CHALLENGE_TTL_SECS: u64 = 120;

/// `[approval_proof]` section of the startup config.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ApprovalProofConfig {
    /// Offers the passkey step on approval cards.
    pub enabled: bool,
    /// Refuses approving decisions, and their use, without a verified proof.
    pub required: bool,
    /// `WebAuthn` relying party ID: the host name the web app is opened on.
    pub rp_id: String,
    /// Exact origins the web app is opened on, such as `http://localhost:8420`.
    pub origins: Vec<String>,
    /// Action kinds that never need a proof. Every other kind does once `required` is set.
    pub low_risk_action_kinds: Vec<String>,
    /// Passkeys that count.
    pub keys: Vec<ApprovalProofKeyConfig>,
}

/// One pinned passkey.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalProofKeyConfig {
    /// Name shown next to a confirmed decision.
    pub label: String,
    /// Credential ID (base64url without padding).
    pub credential_id: String,
    /// P-256 public key as `SubjectPublicKeyInfo` DER (base64url without padding).
    pub public_key: String,
    /// Expected fingerprint. When present it must match `public_key`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<String>,
}

/// Whether a decided card carries a proof that holds right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalProofStatus {
    /// A pinned passkey signed exactly the decision that is stored.
    Verified,
    /// The decision was recorded without a passkey.
    Unproven,
    /// Evidence is stored, but it doesn't match the stored card or decision.
    Invalid,
    /// Evidence is stored for a passkey that the config doesn't list.
    KeyNotPinned,
}

impl ApprovalProofStatus {
    /// Returns the wire name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Verified => "verified",
            Self::Unproven => "unproven",
            Self::Invalid => "invalid",
            Self::KeyNotPinned => "key_not_pinned",
        }
    }
}

/// Proof state of a decided card, computed again on every read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalProofSummary {
    /// Result of checking the stored evidence.
    pub verification_status: ApprovalProofStatus,
    /// Whether the config demands a verified proof before this approval can be used.
    pub required: bool,
    /// Fingerprint of the passkey, only when the proof is verified.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified_key_fingerprint: Option<String>,
    /// Config label of the passkey, only when the proof is verified.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified_key_label: Option<String>,
}

/// Assertion returned by `navigator.credentials.get`, each field base64url without padding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalProof {
    /// Nonce handed out with the challenge.
    pub nonce: String,
    /// Credential that signed.
    pub credential_id: String,
    /// Raw `clientDataJSON`.
    pub client_data_json: String,
    /// Raw `authenticatorData`.
    pub authenticator_data: String,
    /// DER-encoded ECDSA signature.
    pub signature: String,
}

/// Input for `BridgeStore::start_approval_proof`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartApprovalProof {
    /// Card to decide.
    pub approval_id: String,
    /// Chosen option label.
    pub decision: String,
    /// Operator note that will be stored with the decision.
    #[serde(default)]
    pub note: Option<String>,
}

/// Everything a browser needs to ask for the assertion.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalProofChallenge {
    /// Card this challenge belongs to.
    pub approval_id: String,
    /// Single-use nonce to send back with the decision.
    pub nonce: String,
    /// Challenge to sign (base64url without padding).
    pub challenge: String,
    /// Relying party ID.
    pub rp_id: String,
    /// Credential IDs that count.
    pub credential_ids: Vec<String>,
    /// RFC 3339 UTC time after which the nonce is refused.
    pub expires_at: String,
}

/// Public view of the policy for the web app.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalProofInfo {
    /// Whether cards offer the passkey step.
    pub enabled: bool,
    /// Whether approving without a proof is refused.
    pub required: bool,
    /// Relying party ID.
    pub rp_id: String,
    /// Accepted origins.
    pub origins: Vec<String>,
    /// Action kinds that never need a proof.
    pub low_risk_action_kinds: Vec<String>,
    /// Pinned passkeys.
    pub keys: Vec<ApprovalProofKeyInfo>,
}

/// Public view of one pinned passkey.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalProofKeyInfo {
    /// Config label.
    pub label: String,
    /// Fingerprint of the public key.
    pub fingerprint: String,
}

/// The part of a card and its decision that the passkey signs.
#[derive(Debug, Clone, Copy)]
pub struct ProofDecision<'a> {
    /// Stored option label.
    pub decision: &'a str,
    /// Whether that option approves.
    pub approves: bool,
    /// Normalized note as stored.
    pub note: Option<&'a str>,
}

/// Facts taken from a verified assertion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedAssertion {
    /// Fingerprint of the pinned key that signed.
    pub fingerprint: String,
    /// Config label of that key.
    pub label: String,
    /// Authenticator signature counter (`0` when the authenticator has none).
    pub sign_count: u32,
}

/// Reason an assertion was not accepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProofRejection {
    /// The credential isn't in the config.
    KeyNotPinned,
    /// The assertion doesn't fit; the text names the check that failed.
    Invalid(&'static str),
}

impl ProofRejection {
    /// Status shown for stored evidence with this problem.
    #[must_use]
    pub const fn status(self) -> ApprovalProofStatus {
        match self {
            Self::KeyNotPinned => ApprovalProofStatus::KeyNotPinned,
            Self::Invalid(_) => ApprovalProofStatus::Invalid,
        }
    }

    /// Short reason for error messages.
    #[must_use]
    pub const fn reason(self) -> &'static str {
        match self {
            Self::KeyNotPinned => "this passkey is not listed in the hub's config",
            Self::Invalid(reason) => reason,
        }
    }
}
