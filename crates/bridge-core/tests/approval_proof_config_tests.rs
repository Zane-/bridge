//! The `[approval_proof]` config section: what may start the hub and what may not.

#![allow(clippy::expect_used, clippy::unwrap_used)]

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use bridge_core::{ApprovalProofConfig, ApprovalProofPolicy, BridgeConfig, describe_proof_key};
use p256::ecdsa::SigningKey;
use p256::pkcs8::EncodePublicKey as _;

fn good() -> ApprovalProofConfig {
    let key = SigningKey::from_slice(&[7; 32]).unwrap();
    let der = key.verifying_key().to_public_key_der().unwrap();
    let encode = |raw: &[u8]| URL_SAFE_NO_PAD.encode(raw);
    ApprovalProofConfig {
        enabled: true,
        required: true,
        rp_id: "localhost".to_string(),
        origins: vec!["http://localhost:8420".to_string()],
        low_risk_action_kinds: vec![],
        keys: vec![describe_proof_key("Mac", &encode(&[7; 16]), &encode(der.as_bytes())).unwrap()],
    }
}

#[test]
fn it_is_off_unless_the_config_file_turns_it_on() {
    let config = BridgeConfig::default();
    config.validate().unwrap();
    let policy = ApprovalProofPolicy::from_config(&config.approval_proof).unwrap();
    assert!(!policy.enabled());
    assert!(!policy.requires_proof("merge_pr"));
}

#[test]
fn a_correct_section_is_accepted_and_covers_every_kind_not_listed() {
    let mut config = good();
    config.low_risk_action_kinds = vec!["Show_Card".to_string()];
    let policy = ApprovalProofPolicy::from_config(&config).unwrap();
    assert!(policy.requires_proof("merge_pr"));
    assert!(policy.requires_proof("a kind nobody has heard of"));
    assert!(!policy.requires_proof("show_card"));
}

#[test]
fn a_section_that_cannot_work_stops_the_start() {
    type Break = fn(&mut ApprovalProofConfig);
    let cases: [(&str, Break); 12] = [
        ("required without enabled", |c| c.enabled = false),
        ("no keys", |c| c.keys.clear()),
        ("the same key twice", |c| c.keys.push(c.keys[0].clone())),
        ("no origins", |c| c.origins.clear()),
        ("an origin of another site", |c| {
            c.origins = vec!["https://example.com".to_string()];
        }),
        ("plain http outside this computer", |c| {
            c.rp_id = "bridge.example.com".to_string();
            c.origins = vec!["http://bridge.example.com".to_string()];
        }),
        ("an address instead of a name", |c| {
            c.rp_id = "127.0.0.1".to_string();
            c.origins = vec!["http://127.0.0.1:8420".to_string()];
        }),
        ("a name with an empty part", |c| {
            c.rp_id = ".localhost".to_string();
            c.origins = vec!["https://a..localhost".to_string()];
        }),
        ("a name part that starts with a hyphen", |c| {
            c.rp_id = "-bridge.example.com".to_string();
            c.origins = vec!["https://-bridge.example.com".to_string()];
        }),
        ("port 0", |c| {
            c.origins = vec!["http://localhost:0".to_string()];
        }),
        ("a key that is not a key", |c| {
            c.keys[0].public_key = "AAAA".to_string();
        }),
        ("a fingerprint of another key", |c| {
            c.keys[0].fingerprint = Some(format!("SHA256:{}", "0".repeat(64)));
        }),
    ];
    for (name, break_it) in cases {
        let mut section = good();
        break_it(&mut section);
        let config = BridgeConfig {
            approval_proof: section,
            ..BridgeConfig::default()
        };
        assert!(config.validate().is_err(), "{name} was accepted");
    }
}
