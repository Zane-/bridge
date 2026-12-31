//! Credentials for agents' sessions in calls.
//!
//! A call credential opens `/mcp` as one agent, read-only and held to the call's project
//! (`McpCaller::call_session`). It is not a hub token: it lives in memory, so a hub restart drops
//! it, and it stops working as soon as its agent is no longer in the call. The one exception is the
//! credential for summarizing an ended call, which works for a few minutes instead.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use sha2::{Digest, Sha256};
use uuid::Uuid;

/// What every call credential starts with, so it is never looked up as a hub token.
pub const CALL_TOKEN_PREFIX: &str = "bcall_";

/// What a call credential opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallGrant {
    /// The call.
    pub call_id: String,
    /// The call's project.
    pub project_slug: String,
    /// The agent, as named in the call.
    pub agent_id: String,
    /// Set for the session that summarizes an ended call: it works until then.
    pub wrap_up_until: Option<Instant>,
}

/// Live call credentials, keyed by digest.
#[derive(Debug, Default)]
pub struct CallSessions(Mutex<HashMap<[u8; 32], CallGrant>>);

fn digest(token: &str) -> [u8; 32] {
    Sha256::digest(token.as_bytes()).into()
}

impl CallSessions {
    fn grants(&self) -> MutexGuard<'_, HashMap<[u8; 32], CallGrant>> {
        // Every change is one map operation, so a panic elsewhere cannot leave it half done.
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A new credential for `grant`. It replaces the agent's earlier one for the same call, so an
    /// agent has one session per call.
    #[must_use]
    pub fn mint(&self, grant: CallGrant) -> String {
        let token = format!(
            "{CALL_TOKEN_PREFIX}{}{}",
            Uuid::new_v4().simple(),
            Uuid::new_v4().simple()
        );
        let mut grants = self.grants();
        remove(&mut grants, &grant.call_id, &grant.agent_id);
        grants.insert(digest(&token), grant);
        token
    }

    /// What `token` opens, if it is a live credential.
    #[must_use]
    pub fn grant(&self, token: &str) -> Option<CallGrant> {
        self.grants().get(&digest(token)).cloned()
    }

    /// Drops an agent's credential for a call.
    pub fn revoke(&self, call_id: &str, agent_id: &str) {
        remove(&mut self.grants(), call_id, agent_id);
    }

    /// Drops `token` and nothing else. A request turned away with an old credential must not end
    /// the newer one its agent may have been given meanwhile.
    pub fn discard(&self, token: &str) {
        self.grants().remove(&digest(token));
    }

    /// Drops every agent's credential for a call, once it has ended.
    pub fn revoke_call(&self, call_id: &str) {
        self.grants().retain(|_, grant| grant.call_id != call_id);
    }
}

fn remove(grants: &mut HashMap<[u8; 32], CallGrant>, call_id: &str, agent_id: &str) {
    grants.retain(|_, grant| {
        grant.call_id != call_id || !grant.agent_id.eq_ignore_ascii_case(agent_id)
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grant(agent: &str) -> CallGrant {
        CallGrant {
            call_id: "c1".to_string(),
            project_slug: "alpha".to_string(),
            agent_id: agent.to_string(),
            wrap_up_until: None,
        }
    }

    #[test]
    fn an_agent_has_one_live_credential_per_call() {
        let sessions = CallSessions::default();
        let first = sessions.mint(grant("builder"));
        let other = sessions.mint(grant("reviewer"));
        let second = sessions.mint(grant("builder"));
        assert!(second.starts_with(CALL_TOKEN_PREFIX));
        assert_eq!(sessions.grant(&first), None);
        assert_eq!(sessions.grant(&second), Some(grant("builder")));
        sessions.revoke("c1", "builder");
        assert_eq!(sessions.grant(&second), None);
        assert_eq!(sessions.grant(&other), Some(grant("reviewer")));
    }

    #[test]
    fn discarding_an_old_credential_leaves_the_newer_one() {
        let sessions = CallSessions::default();
        let old = sessions.mint(grant("builder"));
        // The agent was taken out and brought back while a request with `old` was still running.
        sessions.revoke("c1", "builder");
        let new = sessions.mint(grant("builder"));
        sessions.discard(&old);
        assert_eq!(sessions.grant(&new), Some(grant("builder")));
        sessions.discard(&new);
        assert_eq!(sessions.grant(&new), None);
    }
}
