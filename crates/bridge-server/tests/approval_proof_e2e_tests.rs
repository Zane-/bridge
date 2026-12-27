//! End-to-end tests for the optional passkey proof on approval cards, with a software passkey.

#![allow(clippy::expect_used, clippy::unwrap_used)]

mod common;

use anyhow::Result;
use bridge_core::{AgentRole, ApprovalProofConfig, ApprovalProofPolicy, BridgeConfig};
use bridge_server::AuthConfig;
use bridge_store::SqliteStore;
use reqwest::StatusCode;
use serde_json::{Value, json};

use crate::common::TestServer;
use crate::common::passkey::{Answer, ORIGIN, SoftPasskey, config};

struct Fixture {
    server: TestServer,
    admin: String,
    agent: String,
}

impl Fixture {
    async fn new(config: &ApprovalProofConfig) -> Result<Self> {
        Self::with_store(config, SqliteStore::open_in_memory()?).await
    }

    async fn with_store(config: &ApprovalProofConfig, store: SqliteStore) -> Result<Self> {
        let store = store.with_approval_proof(ApprovalProofPolicy::from_config(config)?);
        let server = TestServer::spawn_with_store(AuthConfig::default(), vec![], store).await?;
        let (_, admin) = server.mint_token("zane", AgentRole::Admin).await?;
        let (_, agent) = server.mint_token("opus-mac", AgentRole::Agent).await?;
        Ok(Self {
            server,
            admin,
            agent,
        })
    }

    async fn card(&self, action_kind: &str) -> Result<String> {
        let created = self
            .server
            .post_expect_json(
                "/api/approvals",
                Some(&self.agent),
                json!({
                    "project_slug": "bridge",
                    "channel": "general",
                    "action_kind": action_kind,
                    "title": "Merge the change",
                    "target": "bridge: main",
                }),
                StatusCode::OK,
            )
            .await?;
        Ok(created["id"].as_str().unwrap().to_string())
    }

    async fn start(&self, id: &str, decision: &str, note: Option<&str>) -> Result<Value> {
        self.server
            .post_expect_json(
                &format!("/api/approvals/{id}/proof/start"),
                Some(&self.admin),
                json!({ "decision": decision, "note": note }),
                StatusCode::OK,
            )
            .await
    }

    async fn decide(&self, id: &str, body: Value) -> Result<StatusCode> {
        self.server
            .post_status(
                &format!("/api/approvals/{id}/decide"),
                Some(&self.admin),
                body,
            )
            .await
    }

    async fn consume(&self, id: &str) -> Result<StatusCode> {
        self.server
            .post_status(
                &format!("/api/approvals/{id}/consume"),
                Some(&self.agent),
                json!({}),
            )
            .await
    }

    async fn get(&self, id: &str) -> Result<Value> {
        self.server
            .get_json(&format!("/api/approvals/{id}"), Some(&self.agent))
            .await
    }
}

#[tokio::test]
async fn a_confirmed_decision_is_verified_and_usable() -> Result<()> {
    let passkey = SoftPasskey::new(7);
    let config = config(&passkey, true);
    let fx = Fixture::new(&config).await?;
    let id = fx.card("merge_pr").await?;

    let pending = fx.get(&id).await?;
    assert!(pending.get("proof").is_none(), "undecided: {pending}");

    // The option's case and the spaces around the note don't matter; the stored form is signed.
    let challenge = fx.start(&id, "approve", Some("  go ahead ")).await?;
    let proof = passkey.sign(&challenge, &Answer::default());
    let body = json!({ "decision": "Approve", "note": "go ahead", "proof": proof });
    assert_eq!(fx.decide(&id, body).await?, StatusCode::OK);

    let decided = fx.get(&id).await?;
    assert_eq!(decided["proof"]["verification_status"], "verified");
    assert_eq!(decided["proof"]["verified_key_label"], "Mac");
    assert_eq!(
        decided["proof"]["verified_key_fingerprint"].as_str(),
        config.keys[0].fingerprint.as_deref()
    );
    assert_eq!(fx.consume(&id).await?, StatusCode::OK);
    assert_eq!(
        fx.get(&id).await?["proof"]["verification_status"],
        "verified"
    );
    Ok(())
}

#[tokio::test]
async fn required_refuses_an_unproven_yes_but_never_a_no() -> Result<()> {
    let passkey = SoftPasskey::new(7);
    let fx = Fixture::new(&config(&passkey, true)).await?;

    let id = fx.card("merge_pr").await?;
    let status = fx.decide(&id, json!({ "decision": "Approve" })).await?;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(fx.get(&id).await?["state"], "pending");
    let status = fx.decide(&id, json!({ "decision": "Reject" })).await?;
    assert_eq!(status, StatusCode::OK);

    // Listed kinds go through without a passkey, whatever their case.
    let low = fx.card("show_card").await?;
    let status = fx.decide(&low, json!({ "decision": "Approve" })).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        fx.get(&low).await?["proof"]["verification_status"],
        "unproven"
    );
    assert_eq!(fx.consume(&low).await?, StatusCode::OK);
    Ok(())
}

#[tokio::test]
async fn optional_shows_unproven_and_off_shows_nothing() -> Result<()> {
    let passkey = SoftPasskey::new(7);
    let fx = Fixture::new(&config(&passkey, false)).await?;
    let id = fx.card("merge_pr").await?;
    let status = fx.decide(&id, json!({ "decision": "Approve" })).await?;
    assert_eq!(status, StatusCode::OK);
    let proof = fx.get(&id).await?["proof"].clone();
    assert_eq!(proof["verification_status"], "unproven");
    assert_eq!(proof["required"], false);
    assert_eq!(fx.consume(&id).await?, StatusCode::OK);

    let off = Fixture::new(&ApprovalProofConfig::default()).await?;
    let id = off.card("merge_pr").await?;
    let start = off
        .server
        .post_status(
            &format!("/api/approvals/{id}/proof/start"),
            Some(&off.admin),
            json!({ "decision": "Approve" }),
        )
        .await?;
    assert_eq!(start, StatusCode::BAD_REQUEST);
    let status = off.decide(&id, json!({ "decision": "Approve" })).await?;
    assert_eq!(status, StatusCode::OK);
    assert!(off.get(&id).await?.get("proof").is_none());
    assert_eq!(off.consume(&id).await?, StatusCode::OK);
    Ok(())
}

#[tokio::test]
async fn broken_or_foreign_assertions_are_refused() -> Result<()> {
    let passkey = SoftPasskey::new(7);
    // Refused even while proofs are optional: a wrong proof is never recorded as a plain yes.
    let fx = Fixture::new(&config(&passkey, false)).await?;
    let id = fx.card("merge_pr").await?;

    let answers = [
        Answer {
            origin: "http://localhost:9999",
            ..Answer::default()
        },
        Answer {
            kind: "webauthn.create",
            ..Answer::default()
        },
        Answer {
            rp_id: "example.com",
            ..Answer::default()
        },
        Answer {
            flags: 0x01,
            ..Answer::default()
        },
        Answer {
            flags: 0x04,
            ..Answer::default()
        },
    ];
    for answer in &answers {
        let challenge = fx.start(&id, "Approve", None).await?;
        let proof = passkey.sign(&challenge, answer);
        let status = fx
            .decide(&id, json!({ "decision": "Approve", "proof": proof }))
            .await?;
        assert_eq!(status, StatusCode::CONFLICT);
    }

    // A passkey that isn't pinned, and one that claims a pinned credential ID.
    let mut foreign = SoftPasskey::new(9);
    for claimed in [foreign.credential_id.clone(), passkey.credential_id.clone()] {
        foreign.credential_id = claimed;
        let challenge = fx.start(&id, "Approve", None).await?;
        let proof = foreign.sign(&challenge, &Answer::default());
        let status = fx
            .decide(&id, json!({ "decision": "Approve", "proof": proof }))
            .await?;
        assert_eq!(status, StatusCode::CONFLICT);
    }
    assert_eq!(fx.get(&id).await?["state"], "pending");
    Ok(())
}

#[tokio::test]
async fn a_proof_fits_only_its_card_decision_and_note_and_works_once() -> Result<()> {
    let passkey = SoftPasskey::new(7);
    let fx = Fixture::new(&config(&passkey, false)).await?;
    let first = fx.card("merge_pr").await?;
    let second = fx.card("merge_pr").await?;

    // Signed for "Reject" or for another note.
    let challenge = fx.start(&first, "Reject", None).await?;
    let proof = passkey.sign(&challenge, &Answer::default());
    let body = json!({ "decision": "Approve", "proof": proof });
    assert_eq!(fx.decide(&first, body).await?, StatusCode::CONFLICT);
    let challenge = fx.start(&first, "Approve", Some("only the docs")).await?;
    let proof = passkey.sign(&challenge, &Answer::default());
    let body = json!({ "decision": "Approve", "note": "everything", "proof": proof });
    assert_eq!(fx.decide(&first, body).await?, StatusCode::CONFLICT);

    // Used on its own card, then tried on another one.
    let challenge = fx.start(&first, "Approve", None).await?;
    let proof = passkey.sign(&challenge, &Answer::default());
    let body = json!({ "decision": "Approve", "proof": proof });
    assert_eq!(
        fx.decide(&second, body.clone()).await?,
        StatusCode::CONFLICT
    );
    assert_eq!(fx.decide(&first, body.clone()).await?, StatusCode::OK);
    assert_eq!(fx.decide(&second, body).await?, StatusCode::CONFLICT);
    Ok(())
}

#[tokio::test]
async fn a_counter_that_goes_backwards_is_refused() -> Result<()> {
    let passkey = SoftPasskey::new(7);
    let fx = Fixture::new(&config(&passkey, false)).await?;
    for (count, expected) in [
        (5, StatusCode::OK),
        (5, StatusCode::CONFLICT),
        (6, StatusCode::OK),
        (0, StatusCode::CONFLICT),
        (7, StatusCode::OK),
    ] {
        let id = fx.card("merge_pr").await?;
        let challenge = fx.start(&id, "Approve", None).await?;
        let answer = Answer {
            count,
            ..Answer::default()
        };
        let proof = passkey.sign(&challenge, &answer);
        let body = json!({ "decision": "Approve", "proof": proof });
        assert_eq!(fx.decide(&id, body).await?, expected, "count {count}");
    }
    Ok(())
}

#[tokio::test]
async fn only_an_admin_may_ask_for_a_challenge_or_describe_a_key() -> Result<()> {
    let passkey = SoftPasskey::new(7);
    let fx = Fixture::new(&config(&passkey, false)).await?;
    let id = fx.card("merge_pr").await?;
    let start = format!("/api/approvals/{id}/proof/start");
    let key = json!({
        "label": "Mac", "credential_id": passkey.credential_id,
        "public_key": passkey.public_key(), "rp_id": "localhost", "origin": ORIGIN,
    });
    for (path, body) in [
        (start.as_str(), json!({ "decision": "Approve" })),
        ("/api/approval-proof/describe-key", key),
    ] {
        let status = fx.server.post_status(path, Some(&fx.agent), body).await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}");
    }
    Ok(())
}

#[tokio::test]
async fn describing_a_key_returns_config_text_and_activates_nothing() -> Result<()> {
    let passkey = SoftPasskey::new(7);
    let fx = Fixture::new(&ApprovalProofConfig::default()).await?;
    let body = json!({
        "label": "Mac", "credential_id": passkey.credential_id,
        "public_key": passkey.public_key(), "rp_id": "localhost", "origin": ORIGIN,
    });
    let path = "/api/approval-proof/describe-key";
    let answer = fx
        .server
        .post_expect_json(path, Some(&fx.admin), body.clone(), StatusCode::OK)
        .await?;

    let parsed: BridgeConfig = toml::from_str(answer["config_toml"].as_str().unwrap())?;
    assert!(parsed.approval_proof.enabled);
    assert!(!parsed.approval_proof.required);
    assert_eq!(parsed.approval_proof.keys.len(), 1);
    ApprovalProofPolicy::from_config(&parsed.approval_proof)?;

    let info = fx
        .server
        .get_json("/api/approval-proof", Some(&fx.agent))
        .await?;
    assert_eq!(info["enabled"], false);
    assert_eq!(info["keys"], json!([]));

    // An IP address can't be a passkey's site.
    let mut on_ip = body;
    on_ip["rp_id"] = json!("127.0.0.1");
    on_ip["origin"] = json!("http://127.0.0.1:8420");
    let status = fx.server.post_status(path, Some(&fx.admin), on_ip).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    Ok(())
}

/// Approves one card with a passkey, then changes the database behind the hub's back.
async fn status_after_tampering(sql: &str) -> Result<(Value, StatusCode)> {
    let path = std::env::temp_dir().join(format!("bridge-proof-{}.db", uuid::Uuid::new_v4()));
    let passkey = SoftPasskey::new(7);
    let store = SqliteStore::open(&path)?;
    let fx = Fixture::with_store(&config(&passkey, true), store).await?;
    let id = fx.card("merge_pr").await?;
    let challenge = fx.start(&id, "Approve", None).await?;
    let proof = passkey.sign(&challenge, &Answer::default());
    let body = json!({ "decision": "Approve", "proof": proof });
    assert_eq!(fx.decide(&id, body).await?, StatusCode::OK);

    rusqlite::Connection::open(&path)?.execute(sql, [&id])?;
    let status = fx.get(&id).await?["proof"]["verification_status"].clone();
    let used = fx.consume(&id).await?;
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
    Ok((status, used))
}

#[tokio::test]
async fn a_change_in_the_database_breaks_the_proof() -> Result<()> {
    for (sql, expected) in [
        (
            "UPDATE approvals SET title = 'Other' WHERE id = ?1",
            "invalid",
        ),
        (
            "UPDATE approvals SET target = 'other: main' WHERE id = ?1",
            "invalid",
        ),
        (
            "UPDATE approvals SET decision_note = 'more' WHERE id = ?1",
            "invalid",
        ),
        (
            "UPDATE approval_proofs SET nonce = 'x' WHERE approval_id = ?1",
            "invalid",
        ),
        (
            "UPDATE approval_proofs SET credential_id = 'AAAA' WHERE approval_id = ?1",
            "key_not_pinned",
        ),
        (
            "DELETE FROM approval_proofs WHERE approval_id = ?1",
            "unproven",
        ),
        (
            "UPDATE approvals SET action_kind = 'deploy' WHERE id = ?1",
            "invalid",
        ),
    ] {
        let (status, used) = status_after_tampering(sql).await?;
        assert_eq!(status, expected, "{sql}");
        assert_eq!(used, StatusCode::CONFLICT, "{sql}");
    }
    Ok(())
}

#[tokio::test]
async fn an_expired_passkey_request_is_refused_and_a_new_one_works() -> Result<()> {
    let path = std::env::temp_dir().join(format!("bridge-proof-{}.db", uuid::Uuid::new_v4()));
    let passkey = SoftPasskey::new(7);
    let fx = Fixture::with_store(&config(&passkey, true), SqliteStore::open(&path)?).await?;
    let id = fx.card("merge_pr").await?;
    let challenge = fx.start(&id, "Approve", None).await?;
    let proof = passkey.sign(&challenge, &Answer::default());
    let aged = rusqlite::Connection::open(&path)?.execute(
        "UPDATE approval_challenges SET expires_at = '2020-01-01T00:00:00Z' WHERE approval_id = ?1",
        [&id],
    )?;
    assert_eq!(aged, 1);
    let body = json!({ "decision": "Approve", "proof": proof });
    assert_eq!(fx.decide(&id, body).await?, StatusCode::CONFLICT);

    let challenge = fx.start(&id, "Approve", None).await?;
    let proof = passkey.sign(&challenge, &Answer::default());
    let body = json!({ "decision": "Approve", "proof": proof });
    assert_eq!(fx.decide(&id, body).await?, StatusCode::OK);
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
    Ok(())
}
