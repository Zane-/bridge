//! A software passkey for the approval-proof tests.

#![allow(clippy::unwrap_used)]

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use bridge_core::{ApprovalProofConfig, describe_proof_key};
use p256::ecdsa::signature::Signer as _;
use p256::ecdsa::{Signature, SigningKey};
use p256::pkcs8::EncodePublicKey as _;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

pub const ORIGIN: &str = "http://localhost:8420";

/// How the software passkey answers, so that each test can break one thing.
pub struct Answer {
    pub origin: &'static str,
    pub kind: &'static str,
    pub rp_id: &'static str,
    pub flags: u8,
    pub count: u32,
}

impl Default for Answer {
    fn default() -> Self {
        Self {
            origin: ORIGIN,
            kind: "webauthn.get",
            rp_id: "localhost",
            flags: 0x05,
            count: 0,
        }
    }
}

pub struct SoftPasskey {
    pub key: SigningKey,
    pub credential_id: String,
}

pub fn b64(raw: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(raw)
}

impl SoftPasskey {
    pub fn new(seed: u8) -> Self {
        Self {
            key: SigningKey::from_slice(&[seed; 32]).unwrap(),
            credential_id: b64(&[seed; 16]),
        }
    }

    pub fn public_key(&self) -> String {
        b64(self
            .key
            .verifying_key()
            .to_public_key_der()
            .unwrap()
            .as_bytes())
    }

    pub fn sign(&self, challenge: &Value, answer: &Answer) -> Value {
        let client_data = json!({
            "type": answer.kind,
            "challenge": challenge["challenge"],
            "origin": answer.origin,
            "crossOrigin": false,
        })
        .to_string();
        let mut auth_data = Sha256::digest(answer.rp_id.as_bytes()).to_vec();
        auth_data.push(answer.flags);
        auth_data.extend_from_slice(&answer.count.to_be_bytes());
        let mut signed = auth_data.clone();
        signed.extend_from_slice(&Sha256::digest(client_data.as_bytes()));
        let signature: Signature = self.key.sign(&signed);
        json!({
            "nonce": challenge["nonce"],
            "credential_id": self.credential_id,
            "client_data_json": b64(client_data.as_bytes()),
            "authenticator_data": b64(&auth_data),
            "signature": b64(signature.to_der().as_bytes()),
        })
    }
}

pub fn config(passkey: &SoftPasskey, required: bool) -> ApprovalProofConfig {
    ApprovalProofConfig {
        enabled: true,
        required,
        rp_id: "localhost".to_string(),
        origins: vec![ORIGIN.to_string()],
        low_risk_action_kinds: vec!["Show_Card".to_string()],
        keys: vec![
            describe_proof_key("Mac", &passkey.credential_id, &passkey.public_key()).unwrap(),
        ],
    }
}
