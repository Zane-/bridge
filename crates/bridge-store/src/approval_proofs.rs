//! Challenges and stored evidence for the optional passkey proof on approval cards.

use bridge_core::{
    APPROVAL_PROOF_CHALLENGE_TTL_SECS, ApprovalProof, ApprovalProofChallenge, ApprovalProofPolicy,
    ApprovalProofStatus, ApprovalProofSummary, ApprovalRequest, BridgeError, BridgeResult,
    ProofDecision, StartApprovalProof, VerifiedAssertion, generate_proof_nonce, is_expired,
    now_rfc3339, now_utc, rfc3339_after_secs,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use crate::approvals::{fetch_decidable_approval, match_option, normalize_note};
use crate::helpers::{map_sqlite_err, require_non_empty};

/// Saves a single-use nonce for one card and returns what the browser has to sign.
pub(crate) fn start_proof(
    conn: &mut Connection,
    input: &StartApprovalProof,
    policy: &ApprovalProofPolicy,
) -> BridgeResult<ApprovalProofChallenge> {
    ensure_enabled(policy)?;
    let id = require_non_empty("approval_id", &input.approval_id)?;
    let decision = require_non_empty("decision", &input.decision)?;
    let note = normalize_note(input.note.as_deref());

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin start_proof tx", &err))?;
    let approval = fetch_decidable_approval(&tx, id)?;
    let option = match_option(&approval, decision)?;

    let now = now_rfc3339();
    tx.execute(
        "DELETE FROM approval_challenges WHERE expires_at <= ?1",
        params![now],
    )
    .map_err(|err| map_sqlite_err("prune approval challenges", &err))?;
    let nonce = generate_proof_nonce();
    let expires_at = rfc3339_after_secs(APPROVAL_PROOF_CHALLENGE_TTL_SECS)?;
    tx.execute(
        "INSERT INTO approval_challenges (nonce, approval_id, expires_at, created_at)
         VALUES (?1, ?2, ?3, ?4)",
        params![nonce, approval.id, expires_at, now],
    )
    .map_err(|err| map_sqlite_err("insert approval challenge", &err))?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit start_proof tx", &err))?;

    Ok(policy.challenge_for(
        &approval,
        ProofDecision {
            decision: &option.label,
            approves: option.approves,
            note: note.as_deref(),
        },
        nonce,
        expires_at,
    ))
}

/// Verifies a proof and stores it next to the decision, inside the caller's transaction.
///
/// Without a proof this only checks that the policy allows the decision. Refusing never needs a
/// proof, so a person can always say no from a device without the passkey.
pub(crate) fn accept_proof_in_tx(
    tx: &Connection,
    approval: &ApprovalRequest,
    decision: ProofDecision<'_>,
    proof: Option<&ApprovalProof>,
    policy: &ApprovalProofPolicy,
) -> BridgeResult<()> {
    let Some(proof) = proof else {
        if decision.approves && policy.requires_proof(&approval.action_kind) {
            return Err(BridgeError::Conflict(format!(
                "approval '{}' needs to be confirmed with a passkey",
                approval.id
            )));
        }
        return Ok(());
    };
    ensure_enabled(policy)?;
    use_nonce(tx, &approval.id, &proof.nonce)?;
    let verified = policy.verify(approval, decision, proof).map_err(|err| {
        BridgeError::Conflict(format!(
            "the passkey confirmation was not accepted: {}",
            err.reason()
        ))
    })?;
    check_sign_count(tx, &proof.credential_id, verified.sign_count)?;
    insert_evidence(tx, &approval.id, proof, &verified)
}

/// Sets `approval.proof` from the stored evidence, the card as it is now, and the pinned keys.
///
/// Nothing in the database is taken as proof that a check once passed.
pub(crate) fn annotate(
    conn: &Connection,
    mut approval: ApprovalRequest,
    policy: &ApprovalProofPolicy,
) -> BridgeResult<ApprovalRequest> {
    approval.proof = None;
    if !policy.enabled() {
        return Ok(approval);
    }
    let (Some(decision), Some(approves)) = (approval.decision.clone(), approval.decision_approved)
    else {
        return Ok(approval);
    };
    let outcome = match load_evidence(conn, &approval.id)? {
        None => Err(ApprovalProofStatus::Unproven),
        Some(proof) => policy
            .verify(
                &approval,
                ProofDecision {
                    decision: &decision,
                    approves,
                    note: approval.decision_note.as_deref(),
                },
                &proof,
            )
            .map_err(bridge_core::ProofRejection::status),
    };
    let (status, fingerprint, label) = match outcome {
        Ok(found) => (
            ApprovalProofStatus::Verified,
            Some(found.fingerprint),
            Some(found.label),
        ),
        Err(status) => (status, None, None),
    };
    approval.proof = Some(ApprovalProofSummary {
        verification_status: status,
        required: policy.requires_proof(&approval.action_kind),
        verified_key_fingerprint: fingerprint,
        verified_key_label: label,
    });
    Ok(approval)
}

/// Refuses to use an approval whose required proof doesn't hold.
///
/// Where no proof is required this never refuses, not even for an invalid one: the card shows it.
pub(crate) fn ensure_usable(
    approval: &ApprovalRequest,
    policy: &ApprovalProofPolicy,
) -> BridgeResult<()> {
    if !policy.requires_proof(&approval.action_kind) {
        return Ok(());
    }
    let status = approval
        .proof
        .as_ref()
        .map_or(ApprovalProofStatus::Unproven, |p| p.verification_status);
    if status == ApprovalProofStatus::Verified {
        return Ok(());
    }
    Err(BridgeError::Conflict(format!(
        "approval '{}' can't be used: its passkey proof is {}",
        approval.id,
        status.as_str()
    )))
}

fn ensure_enabled(policy: &ApprovalProofPolicy) -> BridgeResult<()> {
    if policy.enabled() {
        return Ok(());
    }
    Err(BridgeError::InvalidInput(
        "passkey proofs are switched off on this hub".to_string(),
    ))
}

/// Uses up a challenge. The caller's transaction rolls this back when the proof is refused, so the
/// same request can be tried again until it expires; an accepted proof uses it up for good.
fn use_nonce(tx: &Connection, approval_id: &str, nonce: &str) -> BridgeResult<()> {
    let expires_at: Option<String> = tx
        .query_row(
            "DELETE FROM approval_challenges WHERE nonce = ?1 AND approval_id = ?2
             RETURNING expires_at",
            params![nonce, approval_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(|err| map_sqlite_err("use approval challenge", &err))?;
    // An unreadable expiry counts as expired.
    let usable = expires_at.is_some_and(|at| !is_expired(&at, now_utc()).unwrap_or(true));
    if usable {
        return Ok(());
    }
    Err(BridgeError::Conflict(
        "the passkey request has expired or was already used; please try again".to_string(),
    ))
}

fn check_sign_count(tx: &Connection, credential_id: &str, count: u32) -> BridgeResult<()> {
    let last: Option<i64> = tx
        .query_row(
            "SELECT MAX(sign_count) FROM approval_proofs WHERE credential_id = ?1",
            params![credential_id],
            |row| row.get(0),
        )
        .map_err(|err| map_sqlite_err("read passkey counter", &err))?;
    let last = last.unwrap_or(0);
    // Synced passkeys always report 0. A key that has counted before must keep counting up, so a
    // later 0 is refused too.
    if last > 0 && i64::from(count) <= last {
        return Err(BridgeError::Conflict(
            "the passkey confirmation was not accepted: its counter went backwards".to_string(),
        ));
    }
    Ok(())
}

fn insert_evidence(
    tx: &Connection,
    approval_id: &str,
    proof: &ApprovalProof,
    verified: &VerifiedAssertion,
) -> BridgeResult<()> {
    tx.execute(
        "INSERT INTO approval_proofs (
            approval_id, nonce, credential_id, client_data_json, authenticator_data, signature,
            key_fingerprint, sign_count, verified_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            approval_id,
            proof.nonce,
            proof.credential_id,
            proof.client_data_json,
            proof.authenticator_data,
            proof.signature,
            verified.fingerprint,
            i64::from(verified.sign_count),
            now_rfc3339(),
        ],
    )
    .map_err(|err| map_sqlite_err("insert approval proof", &err))?;
    Ok(())
}

fn load_evidence(conn: &Connection, approval_id: &str) -> BridgeResult<Option<ApprovalProof>> {
    conn.query_row(
        "SELECT nonce, credential_id, client_data_json, authenticator_data, signature
         FROM approval_proofs WHERE approval_id = ?1",
        params![approval_id],
        |row| {
            Ok(ApprovalProof {
                nonce: row.get(0)?,
                credential_id: row.get(1)?,
                client_data_json: row.get(2)?,
                authenticator_data: row.get(3)?,
                signature: row.get(4)?,
            })
        },
    )
    .optional()
    .map_err(|err| map_sqlite_err("read approval proof", &err))
}
