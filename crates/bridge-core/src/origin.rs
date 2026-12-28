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
    /// The hub owner is behind it as well as the members listed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub and_owner: bool,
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
            and_owner: false,
        }
    }

    /// Returns `true` when no member is involved.
    #[must_use]
    pub fn is_owner_only(&self) -> bool {
        self.member_ids.is_empty()
    }

    /// Returns `true` when the hub owner is one of the people behind the work.
    #[must_use]
    pub fn involves_owner(&self) -> bool {
        self.and_owner || self.member_ids.is_empty()
    }

    /// The least access of two origins: unrecorded wins, otherwise everyone behind either.
    #[must_use]
    pub fn least(a: Option<Self>, b: Option<Self>) -> Option<Self> {
        let (mut a, b) = (a?, b?);
        let owner = a.involves_owner() || b.involves_owner();
        a.member_ids.extend(b.member_ids);
        // With no members the empty set already says "owner".
        a.and_owner = owner && !a.member_ids.is_empty();
        Some(a)
    }

    /// Adds the member whose agent carried the work on.
    #[must_use]
    pub fn through_member(mut self, member_id: impl Into<String>) -> Self {
        let owner = self.involves_owner();
        self.member_ids.insert(member_id.into());
        self.and_owner = owner;
        self
    }
}
