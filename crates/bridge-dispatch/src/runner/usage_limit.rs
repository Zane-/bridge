//! Holding an agent's turns back while its provider refuses them over a usage limit.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use bridge_core::{DispatchControl, DispatchRun, UsageLimit, now_utc, parse_timestamp};
use jiff::Timestamp;

/// Allowed for the provider's clock running behind this one.
const RESET_MARGIN: Duration = Duration::from_secs(5);

/// The agent, and the project and scope if the limit may not stop its other turns.
type Key = (String, Option<(String, String)>);

#[derive(Debug)]
struct Refusal {
    limit: UsageLimit,
    at: Timestamp,
}

/// The usage limits that refused turns, shared by every turn of a dispatcher.
#[derive(Debug, Clone, Default)]
pub(super) struct UsageLimits(Arc<Mutex<BTreeMap<Key, Refusal>>>);

impl UsageLimits {
    /// Holds back the turns that `limit` stops, since it refused one of `agent_id`'s at `at`.
    pub(super) fn refused(
        &self,
        agent_id: &str,
        project_slug: &str,
        scope_key: &str,
        limit: UsageLimit,
        at: Timestamp,
    ) {
        let scope =
            (!limit.stops_every_turn()).then(|| (project_slug.to_string(), scope_key.to_string()));
        let mut refusals = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let latest = refusals
            .entry((agent_id.to_ascii_lowercase(), scope))
            .or_insert_with(|| Refusal {
                limit: limit.clone(),
                at,
            });
        if at > latest.at {
            *latest = Refusal { limit, at };
        }
    }

    /// Picks up the limits that ended turns under an earlier dispatcher.
    pub(super) fn restore(&self, runs: &[DispatchRun]) {
        for run in runs {
            let ended = run.finished_at.as_deref().map(parse_timestamp);
            if let (Some(limit), Some(Ok(at))) = (UsageLimit::of_run(run), ended) {
                self.refused(&run.agent_id, &run.project_slug, &run.scope_key, limit, at);
            }
        }
    }

    /// The limit that a turn has to wait out, if any. Pausing and resuming the dispatcher ends the
    /// wait early, for an owner who has bought more usage or signed in to another account.
    pub(super) fn holding(
        &self,
        agent_id: &str,
        project_slug: &str,
        scope_key: &str,
        control: &DispatchControl,
    ) -> Option<UsageLimit> {
        let resumed = control
            .updated_by
            .as_ref()
            .and_then(|_| parse_timestamp(&control.updated_at).ok());
        let now = now_utc();
        let agent = agent_id.to_ascii_lowercase();
        let scope = Some((project_slug.to_string(), scope_key.to_string()));
        let mut refusals = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        refusals.retain(|_, r| {
            r.limit
                .resets_at
                .checked_add(RESET_MARGIN)
                .is_ok_and(|end| now < end)
        });
        [(agent.clone(), None), (agent, scope)]
            .iter()
            .filter_map(|key| refusals.get(key))
            .filter(|r| resumed.is_none_or(|resumed| resumed <= r.at))
            .map(|r| r.limit.clone())
            .max_by_key(|limit| limit.resets_at)
    }
}

#[cfg(test)]
mod tests {
    use jiff::ToSpan;

    use super::*;

    fn limit(name: &str, resets_at: Timestamp) -> UsageLimit {
        UsageLimit {
            name: name.to_string(),
            resets_at,
        }
    }

    fn control(resumed: Option<Timestamp>) -> DispatchControl {
        DispatchControl {
            paused: false,
            updated_at: resumed.unwrap_or_else(now_utc).to_string(),
            updated_by: resumed.map(|_| "zane".to_string()),
            cursor_seq: None,
        }
    }

    #[test]
    fn an_account_limit_holds_every_turn_and_a_model_limit_only_its_own() {
        let now = now_utc();
        let later = now + 1.hour();
        let limits = UsageLimits::default();
        let held = |agent: &str, scope: &str| {
            limits
                .holding(agent, "penny", scope, &control(None))
                .map(|l| l.name)
        };

        let opus = limit("seven_day_opus", later);
        limits.refused("opus-mac", "penny", "item:1", opus, now);
        assert_eq!(
            held("Opus-Mac", "item:1").as_deref(),
            Some("seven_day_opus")
        );
        assert_eq!(held("opus-mac", "item:2"), None);

        limits.refused(
            "opus-mac",
            "penny",
            "item:1",
            limit("five_hour", later),
            now,
        );
        assert_eq!(held("opus-mac", "item:2").as_deref(), Some("five_hour"));
        assert_eq!(held("neon-mac", "item:2"), None);
    }

    #[test]
    fn a_hold_ends_with_the_reset_or_when_dispatching_is_resumed() {
        let now = now_utc();
        let held = |resets_at: Timestamp, resumed: Option<Timestamp>| {
            let limits = UsageLimits::default();
            limits.refused(
                "opus-mac",
                "penny",
                "item:1",
                limit("five_hour", resets_at),
                now,
            );
            limits
                .holding("opus-mac", "penny", "item:1", &control(resumed))
                .is_some()
        };
        assert!(held(now + 1.hour(), None));
        assert!(!held(now - 1.minute(), None));
        assert!(held(now + 1.hour(), Some(now - 1.minute())));
        assert!(!held(now + 1.hour(), Some(now + 1.second())));
    }
}
