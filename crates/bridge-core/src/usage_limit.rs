//! A provider's refusal to run more turns until a usage limit resets, as a run's error records it.
//!
//! The dispatcher writes this error. The hub reads it back to tell a message that waits for the
//! reset from one that was missed.

use std::fmt;

use jiff::Timestamp;

use crate::time::{format_timestamp, parse_timestamp};
use crate::types::{DispatchControl, DispatchRun, DispatchRunState};

const PREFIX: &str = "usage limit reached (";
const RESETS: &str = "), resets at ";

/// Limits that every turn on the account counts towards. Any other may be one model's own.
const ACCOUNT_LIMITS: &[&str] = &["five_hour", "seven_day"];

/// A usage limit that refused a turn, and when it resets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageLimit {
    /// The provider's name for the limit, such as `five_hour`.
    pub name: String,
    /// When the provider says it resets.
    pub resets_at: Timestamp,
}

impl UsageLimit {
    /// The limit that ended `run`, if one did.
    #[must_use]
    pub fn of_run(run: &DispatchRun) -> Option<Self> {
        if !matches!(
            run.state,
            DispatchRunState::Retired | DispatchRunState::Failed
        ) {
            return None;
        }
        Self::parse(run.error.as_deref()?)
    }

    /// The limits that ended one agent's `runs`, less those it has since got past: a turn started
    /// later has succeeded, or dispatching was resumed, which ends the wait.
    pub fn standing<'a>(
        runs: &'a [DispatchRun],
        control: &'a DispatchControl,
    ) -> impl Iterator<Item = (&'a DispatchRun, Self)> {
        let resumed = control
            .updated_by
            .is_some()
            .then_some(control.updated_at.as_str());
        runs.iter().filter_map(move |run| {
            let limit = Self::of_run(run)?;
            let ended = run.finished_at.as_deref().unwrap_or(&run.started_at);
            let past = resumed.is_some_and(|at| at > ended)
                || runs.iter().any(|later| {
                    later.state == DispatchRunState::Succeeded
                        && later.started_at.as_str() > ended
                        && (limit.stops_every_turn() || later.route_id == run.route_id)
                });
            (!past).then_some((run, limit))
        })
    }

    /// Reads the text that [`fmt::Display`] writes.
    #[must_use]
    pub fn parse(error: &str) -> Option<Self> {
        let (name, resets_at) = error.strip_prefix(PREFIX)?.split_once(RESETS)?;
        Some(Self {
            name: name.to_string(),
            resets_at: parse_timestamp(resets_at).ok()?,
        })
    }

    /// Whether it stops all of the agent's turns, rather than perhaps only those on one model.
    #[must_use]
    pub fn stops_every_turn(&self) -> bool {
        ACCOUNT_LIMITS.contains(&self.name.as_str())
    }
}

impl fmt::Display for UsageLimit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let resets_at = format_timestamp(self.resets_at);
        write!(f, "{PREFIX}{}{RESETS}{resets_at}", self.name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_limit_is_read_back_from_a_runs_error() {
        let limit = UsageLimit {
            name: "five_hour".to_string(),
            resets_at: Timestamp::from_second(1_798_534_662).expect("timestamp"),
        };
        let text = limit.to_string();
        assert_eq!(
            text,
            "usage limit reached (five_hour), resets at 2026-12-29T08:57:42.000Z"
        );
        assert_eq!(UsageLimit::parse(&text), Some(limit));
        for other in ["cut off by a dispatcher restart", "usage limit reached"] {
            assert_eq!(UsageLimit::parse(other), None);
        }
    }
}
