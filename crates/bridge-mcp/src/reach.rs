//! Keeps lists, searches and live streams inside the caller's projects.
//!
//! The hub owner reaches every project. A member reaches the projects they hold a role in, and
//! every result they get back comes through here.

use std::cmp::{Ordering, Reverse};
use std::collections::BTreeSet;
use std::future::Future;

use bridge_core::{
    ApprovalFilter, ApprovalRequest, ApprovalState, BridgeError, BridgeResult, BridgeStore,
    ChatSearchHit, ChatSearchQuery, DEFAULT_MESSAGE_LIMIT, DEFAULT_SEARCH_LIMIT, DispatchRun,
    DispatchRunFilter, ForumThread, HubEvent, ItemFilter, MAX_MESSAGE_LIMIT, MAX_SEARCH_LIMIT,
    MemberRole, Message, MessageReadEvent, ReadMessagesFilter, ReviewQueueFilter,
    SUBAGENT_CHANNEL_PREFIX, ThreadFilter, VerificationFilter, VerificationRun, WorkItem,
};
use tracing::warn;

use crate::member::MemberScope;

/// The store's default and largest page of approval cards, verification runs and agent runs.
const APPROVAL_LIMITS: (usize, usize) = (50, 200);
const VERIFICATION_LIMITS: (usize, usize) = (50, 200);
const RUN_LIMITS: (usize, usize) = (50, 200);

fn is_subagent_channel(channel_or_scope: &str) -> bool {
    channel_or_scope.trim().starts_with(SUBAGENT_CHANNEL_PREFIX)
}

/// The projects one list, search or stream may draw from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectReach {
    /// Every project: the hub owner.
    All,
    /// Only these: a member.
    Only(BTreeSet<String>),
}

impl ProjectReach {
    /// Whether rows of `project` may be returned.
    #[must_use]
    pub fn includes(&self, project: &str) -> bool {
        match self {
            Self::All => true,
            Self::Only(projects) => projects.contains(project),
        }
    }

    /// This reach, narrowed to `projects`.
    #[must_use]
    pub fn held_to(self, projects: &BTreeSet<String>) -> Self {
        Self::Only(match self {
            Self::All => projects.clone(),
            Self::Only(own) => own.intersection(projects).cloned().collect(),
        })
    }

    /// `true` for the hub owner.
    #[must_use]
    pub const fn is_all(&self) -> bool {
        matches!(self, Self::All)
    }

    /// Drops the rows of projects out of reach.
    pub fn retain<T>(&self, rows: &mut Vec<T>, project: impl Fn(&T) -> &str) {
        if !self.is_all() {
            rows.retain(|row| self.includes(project(row)));
        }
    }

    /// Runs a store query that takes one optional project, once for each project it may cover.
    /// A member's query always names a project, so with none in reach it doesn't run at all.
    /// The caller puts the results back in order and applies its limit.
    ///
    /// # Errors
    /// Returns the first error `query` does.
    pub async fn gather<T, Fut>(
        &self,
        named: Option<String>,
        mut query: impl FnMut(Option<String>) -> Fut,
    ) -> BridgeResult<Vec<T>>
    where
        Fut: Future<Output = BridgeResult<Vec<T>>>,
    {
        let filters: Vec<Option<String>> = match (self, named) {
            (Self::All, named) => vec![named],
            (Self::Only(projects), Some(named)) => projects
                .get(&named)
                .cloned()
                .map(Some)
                .into_iter()
                .collect(),
            (Self::Only(projects), None) => projects.iter().cloned().map(Some).collect(),
        };
        let mut found = Vec::new();
        for project in filters {
            found.extend(query(project).await?);
        }
        Ok(found)
    }
}

/// [`BridgeStore::read_messages`] within `reach`.
///
/// # Errors
/// Returns a store error.
pub async fn read_messages(
    store: &dyn BridgeStore,
    reach: &ProjectReach,
    mut filter: ReadMessagesFilter,
) -> BridgeResult<Vec<Message>> {
    if reach.is_all() {
        return store.read_messages(filter).await;
    }
    if filter.channel.as_deref().is_some_and(is_subagent_channel) {
        return Ok(Vec::new());
    }
    filter.exclude_subagent_channels = true;
    let mut messages = reach
        .gather(filter.project_slug.clone(), |project_slug| {
            store.read_messages(ReadMessagesFilter {
                project_slug,
                ..filter.clone()
            })
        })
        .await?;
    reach.retain(&mut messages, |message| &message.project_slug);
    messages.retain(|message| !is_subagent_channel(&message.channel));
    messages.sort_by_key(|message| message.seq);
    let limit = filter
        .limit
        .unwrap_or(DEFAULT_MESSAGE_LIMIT)
        .min(MAX_MESSAGE_LIMIT);
    // As the store does: the oldest after `since`, otherwise the newest.
    if filter.since.is_some() {
        messages.truncate(limit);
    } else {
        messages.drain(..messages.len().saturating_sub(limit));
    }
    Ok(messages)
}

/// [`BridgeStore::list_items`] within `reach`.
///
/// # Errors
/// Returns a store error.
pub async fn list_items(
    store: &dyn BridgeStore,
    reach: &ProjectReach,
    mut filter: ItemFilter,
) -> BridgeResult<Vec<WorkItem>> {
    // Limited after filtering, so other projects' rows don't take up the page.
    let limit = if reach.is_all() {
        None
    } else {
        filter.limit.take()
    };
    let mut items = store.list_items(filter).await?;
    reach.retain(&mut items, |item| &item.project_slug);
    items.truncate(limit.unwrap_or(usize::MAX));
    Ok(items)
}

/// [`BridgeStore::review_queue`] within `reach`.
///
/// # Errors
/// Returns a store error.
pub async fn review_queue(
    store: &dyn BridgeStore,
    reach: &ProjectReach,
    mut filter: ReviewQueueFilter,
) -> BridgeResult<Vec<WorkItem>> {
    let limit = if reach.is_all() {
        None
    } else {
        filter.limit.take()
    };
    let mut items = store.review_queue(filter).await?;
    reach.retain(&mut items, |item| &item.project_slug);
    items.truncate(limit.unwrap_or(usize::MAX));
    Ok(items)
}

/// [`BridgeStore::list_threads`] within `reach`.
///
/// # Errors
/// Returns a store error.
pub async fn list_threads(
    store: &dyn BridgeStore,
    reach: &ProjectReach,
    mut filter: ThreadFilter,
) -> BridgeResult<Vec<ForumThread>> {
    let limit = if reach.is_all() {
        None
    } else {
        filter.limit.take()
    };
    let mut threads = store.list_threads(filter).await?;
    reach.retain(&mut threads, |thread| &thread.project_slug);
    threads.truncate(limit.unwrap_or(usize::MAX));
    Ok(threads)
}

/// Pending cards first, then newest first, as the store orders them.
fn approval_order(a: &ApprovalRequest, b: &ApprovalRequest) -> Ordering {
    let key = |card: &ApprovalRequest| card.state != ApprovalState::Pending;
    key(a)
        .cmp(&key(b))
        .then_with(|| Reverse(&a.created_at).cmp(&Reverse(&b.created_at)))
        .then_with(|| Reverse(&a.id).cmp(&Reverse(&b.id)))
}

/// [`BridgeStore::list_approvals`] within `reach`.
///
/// # Errors
/// Returns a store error.
pub async fn list_approvals(
    store: &dyn BridgeStore,
    reach: &ProjectReach,
    filter: ApprovalFilter,
) -> BridgeResult<Vec<ApprovalRequest>> {
    if reach.is_all() {
        return store.list_approvals(filter).await;
    }
    let mut cards = reach
        .gather(filter.project_slug.clone(), |project_slug| {
            store.list_approvals(ApprovalFilter {
                project_slug,
                ..filter.clone()
            })
        })
        .await?;
    reach.retain(&mut cards, |card| &card.project_slug);
    cards.sort_by(approval_order);
    let (default, max) = APPROVAL_LIMITS;
    cards.truncate(filter.limit.unwrap_or(default).clamp(1, max));
    Ok(cards)
}

/// Pending, unexpired approval cards within `reach`. A member's count stops at 200 per project.
///
/// # Errors
/// Returns a store error.
pub async fn count_pending_approvals(
    store: &dyn BridgeStore,
    reach: &ProjectReach,
) -> BridgeResult<usize> {
    if reach.is_all() {
        return store.count_pending_approvals().await;
    }
    let pending = reach
        .gather(None, |project_slug| {
            store.list_approvals(ApprovalFilter {
                project_slug,
                channel: None,
                state: Some(ApprovalState::Pending),
                limit: Some(APPROVAL_LIMITS.1),
            })
        })
        .await?;
    Ok(pending.len())
}

/// [`BridgeStore::search_chat`] within `reach`.
///
/// # Errors
/// Returns a store error.
pub async fn search_chat(
    store: &dyn BridgeStore,
    reach: &ProjectReach,
    query: ChatSearchQuery,
) -> BridgeResult<Vec<ChatSearchHit>> {
    if reach.is_all() {
        return store.search_chat(query).await;
    }
    let mut hits = reach
        .gather(query.project_slug.clone(), |project_slug| {
            store.search_chat(ChatSearchQuery {
                project_slug,
                ..query.clone()
            })
        })
        .await?;
    reach.retain(&mut hits, |hit| &hit.project_slug);
    hits.retain(|hit| {
        hit.channel
            .as_deref()
            .is_none_or(|ch| !is_subagent_channel(ch))
    });
    // Best match first, as the store ranks them.
    hits.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| b.created_at.cmp(&a.created_at))
            .then_with(|| b.seq.cmp(&a.seq))
            .then_with(|| a.thread_id.cmp(&b.thread_id))
    });
    hits.truncate(match query.limit {
        0 => DEFAULT_SEARCH_LIMIT,
        limit => limit.min(MAX_SEARCH_LIMIT),
    });
    Ok(hits)
}

/// [`BridgeStore::list_message_reads_since`] within `reach`.
///
/// # Errors
/// Returns a store error.
pub async fn list_message_reads(
    store: &dyn BridgeStore,
    reach: &ProjectReach,
    project_slug: Option<String>,
    since_read_at: Option<&str>,
    limit: usize,
) -> BridgeResult<Vec<MessageReadEvent>> {
    if reach.is_all() {
        return store
            .list_message_reads_since(project_slug.as_deref(), since_read_at, limit)
            .await;
    }
    // A receipt names no project, so only the query restricts these.
    let mut reads = reach
        .gather(project_slug, |project| async move {
            store
                .list_message_reads_since(project.as_deref(), since_read_at, limit)
                .await
        })
        .await?;
    reads.sort_by(|a, b| (&a.read_at, a.seq).cmp(&(&b.read_at, b.seq)));
    reads.truncate(limit.clamp(1, MAX_MESSAGE_LIMIT));
    Ok(reads)
}

/// [`BridgeStore::list_verification_runs`] within `reach`.
///
/// # Errors
/// Returns a store error.
pub async fn list_verification_runs(
    store: &dyn BridgeStore,
    reach: &ProjectReach,
    filter: VerificationFilter,
) -> BridgeResult<Vec<VerificationRun>> {
    if reach.is_all() {
        return store.list_verification_runs(filter).await;
    }
    let mut runs = reach
        .gather(filter.project_slug.clone(), |project_slug| {
            store.list_verification_runs(VerificationFilter {
                project_slug,
                ..filter.clone()
            })
        })
        .await?;
    reach.retain(&mut runs, |run| &run.project_slug);
    runs.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    let (default, max) = VERIFICATION_LIMITS;
    runs.truncate(filter.limit.unwrap_or(default).clamp(1, max));
    Ok(runs)
}

/// [`BridgeStore::query_dispatch_runs`] within `reach`.
///
/// # Errors
/// Returns a store error.
pub async fn query_dispatch_runs(
    store: &dyn BridgeStore,
    reach: &ProjectReach,
    filter: DispatchRunFilter,
) -> BridgeResult<Vec<DispatchRun>> {
    if reach.is_all() {
        return store.query_dispatch_runs(filter).await;
    }
    if filter.scope_key.as_deref().is_some_and(is_subagent_channel) {
        return Ok(Vec::new());
    }
    let mut runs = reach
        .gather(filter.project_slug.clone(), |project_slug| {
            store.query_dispatch_runs(DispatchRunFilter {
                project_slug,
                ..filter.clone()
            })
        })
        .await?;
    reach.retain(&mut runs, |run| &run.project_slug);
    runs.retain(|run| !is_subagent_channel(&run.scope_key));
    runs.sort_by(|a, b| (&b.started_at, &b.id).cmp(&(&a.started_at, &a.id)));
    let (default, max) = RUN_LIMITS;
    runs.truncate(filter.limit.unwrap_or(default).clamp(1, max));
    Ok(runs)
}

/// Whether to send `event` on a member's live stream, going by their roles right now. `None`
/// means they were revoked and the stream should end.
pub async fn member_receives(
    store: &dyn BridgeStore,
    member_id: &str,
    event: &HubEvent,
) -> Option<bool> {
    let seen = match MemberScope::load(store, member_id).await {
        Ok(scope) => scope.sees(store, event).await,
        Err(err) => Err(err),
    };
    match seen {
        Ok(send) => Some(send),
        Err(BridgeError::Forbidden) => None,
        Err(err) => {
            warn!(error = %err, "dropped an event that could not be checked");
            Some(false)
        }
    }
}

/// Whether `handle` belongs to `self_member_id`, an active hub-owner admin token, or an active
/// collaborator who shares at least one project inside `reach`.
///
/// # Errors
/// Returns a store error.
pub async fn reach_sees_handle(
    store: &dyn BridgeStore,
    reach: &ProjectReach,
    self_member_id: Option<&str>,
    handle: &str,
) -> BridgeResult<bool> {
    if reach.is_all() {
        return Ok(true);
    }
    let target = handle.trim().to_ascii_lowercase();
    if target.is_empty() {
        return Ok(false);
    }
    let tokens = store.list_tokens().await?;
    let mut visible_member_ids: BTreeSet<String> = BTreeSet::new();
    if let Some(member_id) = self_member_id {
        visible_member_ids.insert(member_id.to_string());
    }
    let memberships = store.list_project_memberships(None, None).await?;
    for m in memberships {
        if reach.includes(&m.project_slug) {
            visible_member_ids.insert(m.member_id);
        }
    }
    let members = store.list_members().await?;
    for tok in tokens.iter().filter(|t| t.revoked_at.is_none()) {
        if tok.agent_id.trim().to_ascii_lowercase() != target {
            continue;
        }
        if tok.member_id.is_none() && tok.role == bridge_core::AgentRole::Admin {
            return Ok(true);
        }
        if let Some(ref mid) = tok.member_id
            && visible_member_ids.contains(mid)
            && members
                .iter()
                .any(|m| m.id == *mid && m.revoked_at.is_none())
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// [`member_receives`] for something from `project_slug` that any of its viewers may see.
pub async fn member_views(
    store: &dyn BridgeStore,
    member_id: &str,
    project_slug: &str,
) -> Option<bool> {
    match MemberScope::load(store, member_id).await {
        Ok(scope) => Some(scope.reach(MemberRole::Viewer).includes(project_slug)),
        Err(BridgeError::Forbidden) => None,
        Err(err) => {
            warn!(error = %err, "dropped an event that could not be checked");
            Some(false)
        }
    }
}

impl MemberScope {
    /// Whether a live stream may send this member `event`.
    ///
    /// # Errors
    /// Returns a store error.
    pub async fn sees(&self, store: &dyn BridgeStore, event: &HubEvent) -> BridgeResult<bool> {
        let needed = match event {
            // The roster names no project, and members need it to mention agents.
            HubEvent::AgentUpdated(_) => return Ok(true),
            // User profile updates (display name / avatar) reach members only for handles visible
            // within their projects (the hub owner, themselves, or a co-member in a shared project).
            HubEvent::UserProfileUpdated(profile) => {
                return self.sees_handle(store, &profile.handle).await;
            }
            // The dispatcher and host build pool belong to the hub owner.
            HubEvent::SessionUpdated(_)
            | HubEvent::DispatchControlUpdated(_)
            | HubEvent::BuildLeasesUpdated(_)
            | HubEvent::SubagentUpdated(_)
            | HubEvent::FlowStepTraceAppended { .. }
            | HubEvent::FlowFixProposalUpdated(_) => return Ok(false),
            // Internal subagent channels, typing, and child runs are strictly owner-only.
            HubEvent::MessagePosted(msg) | HubEvent::MessageUpdated(msg)
                if is_subagent_channel(&msg.channel) =>
            {
                return Ok(false);
            }
            HubEvent::TypingUpdated { channel, .. } if is_subagent_channel(channel) => {
                return Ok(false);
            }
            HubEvent::RunUpdated(run) if is_subagent_channel(&run.scope_key) => return Ok(false),
            HubEvent::RunEvent { scope_key, .. } if is_subagent_channel(scope_key) => {
                return Ok(false);
            }
            // Transcripts can quote files from the owner's machine.
            HubEvent::RunUpdated(_) | HubEvent::RunEvent { .. } => MemberRole::Contributor,
            _ => MemberRole::Viewer,
        };
        let project = match event {
            HubEvent::ReviewSubmitted(review) => store
                .get_item(&review.item_id)
                .await?
                .map(|item| item.project_slug),
            other => other.project_slug().map(str::to_string),
        };
        Ok(project.is_some_and(|project| self.reach(needed).includes(&project)))
    }

    /// Whether `handle` belongs to this member, an active hub-owner admin token, or an active
    /// collaborator who shares at least one project with this member.
    ///
    /// # Errors
    /// Returns a store error.
    pub async fn sees_handle(&self, store: &dyn BridgeStore, handle: &str) -> BridgeResult<bool> {
        reach_sees_handle(
            store,
            &self.reach(MemberRole::Viewer),
            Some(&self.member_id),
            handle,
        )
        .await
    }
}
