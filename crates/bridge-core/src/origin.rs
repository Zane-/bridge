//! Whom a message or dispatched run started from.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

/// The people behind a message or a dispatched run, carried across agent-to-agent relays.
///
/// The hub derives it; no request can supply it. Where it is stored as `Option<Origin>`, `None`
/// means nobody is on record, which is the least access: the work may only be treated as talk.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Origin {
    /// Members the work started from or passed through. Empty means the hub owner alone.
    pub member_ids: BTreeSet<String>,
}

impl Origin {
    /// Work that only the hub owner is behind.
    #[must_use]
    pub fn owner() -> Self {
        Self::default()
    }

    /// Work that a member is behind.
    #[must_use]
    pub fn member(member_id: impl Into<String>) -> Self {
        Self {
            member_ids: BTreeSet::from([member_id.into()]),
        }
    }

    /// Returns `true` when no member is involved.
    #[must_use]
    pub fn is_owner_only(&self) -> bool {
        self.member_ids.is_empty()
    }

    /// The least access of two origins: unrecorded wins, otherwise every member of both.
    #[must_use]
    pub fn least(a: Option<Self>, b: Option<Self>) -> Option<Self> {
        let (mut a, b) = (a?, b?);
        a.member_ids.extend(b.member_ids);
        Some(a)
    }
}
