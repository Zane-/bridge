//! Whom a message or dispatched run started from.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

/// The people behind a message or a dispatched run, carried across agent-to-agent relays.
///
/// The hub derives it; no request can supply it. Where it is stored as `Option<Origin>`, `None`
/// means nobody is on record, which is the least access: the work may only be treated as talk.
/// An `unrecorded` origin has the same access and still names the members known to be behind it,
/// so their turns are counted.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Origin {
    /// Members the work started from or passed through. Empty means the hub owner alone.
    pub member_ids: BTreeSet<String>,
    /// The hub owner is behind it as well as the members listed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub and_owner: bool,
    /// Someone who isn't on record may be behind it too.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unrecorded: bool,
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
            unrecorded: false,
        }
    }

    /// Returns `true` when no member is involved and everyone behind the work is on record.
    #[must_use]
    pub fn is_owner_only(&self) -> bool {
        self.member_ids.is_empty() && !self.unrecorded
    }

    /// Returns `true` when the hub owner is one of the people behind the work.
    #[must_use]
    pub fn involves_owner(&self) -> bool {
        self.and_owner || self.member_ids.is_empty()
    }

    /// The least access of two origins, naming everyone on record behind either. It is
    /// unrecorded when either is, and `None` when that leaves no member to name.
    #[must_use]
    pub fn least(a: Option<Self>, b: Option<Self>) -> Option<Self> {
        let unrecorded = [&a, &b]
            .iter()
            .any(|side| side.as_ref().is_none_or(|origin| origin.unrecorded));
        let owner = [&a, &b]
            .iter()
            .any(|side| side.as_ref().is_some_and(Self::involves_owner));
        let member_ids: BTreeSet<String> = a
            .into_iter()
            .chain(b)
            .flat_map(|origin| origin.member_ids)
            .collect();
        if unrecorded && member_ids.is_empty() {
            return None;
        }
        Some(Self {
            // With no members the empty set already says "owner".
            and_owner: owner && !member_ids.is_empty(),
            member_ids,
            unrecorded,
        })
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
