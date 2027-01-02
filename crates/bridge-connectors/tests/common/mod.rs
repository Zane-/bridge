//! Shared test helpers: in-memory `BridgeStore` + submodules.

#![allow(dead_code)]

pub mod fake_runner;
pub mod fixtures;
pub mod mock_discord;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use bridge_core::{
    AcquireLock, AgentPresence, BridgeError, BridgeResult, BridgeStore, ClaimItem, CreateItem,
    CreateThread, CreateToken, CreatedToken, DEFAULT_AGENT_ONLINE_TTL_SECS, ForumThread, HubEvent,
    ItemFilter, ItemStatus, Message, MessageSource, PostMessage, Project, ReadMessagesFilter,
    RegisterAgent, ReleaseItem, ReleaseLock, ResourceLock, ReviewQueueFilter, ReviewRecord,
    ReviewVerdict, SubmitReview, ThreadFilter, TokenRecord, UpdateItem, UpdateThread,
    UpsertProject, WorkItem, extract_mentions, format_timestamp, now_rfc3339, now_utc,
    parse_timestamp, resolve_mentions_against_agents,
};
use tokio::sync::broadcast;

#[derive(Default)]
struct StoreData {
    projects: BTreeMap<String, Project>,
    agents: BTreeMap<String, AgentPresence>,
    items: BTreeMap<String, WorkItem>,
    reviews: BTreeMap<String, Vec<ReviewRecord>>,
    messages: Vec<Message>,
    threads: BTreeMap<String, ForumThread>,
    next_id: u64,
    next_seq: i64,
}

/// Minimal thread-safe in-memory [`BridgeStore`] for hermetic bridge tests.
pub struct InMemoryStore {
    data: Mutex<StoreData>,
    tx: broadcast::Sender<HubEvent>,
}

impl InMemoryStore {
    #[must_use]
    pub fn new() -> Arc<Self> {
        let (tx, _rx) = broadcast::channel(256);
        Arc::new(Self {
            data: Mutex::new(StoreData::default()),
            tx,
        })
    }

    fn lock(&self) -> MutexGuard<'_, StoreData> {
        self.data.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn broadcast(&self, event: HubEvent) {
        let _ = self.tx.send(event);
    }

    pub fn all_messages(&self) -> Vec<Message> {
        self.lock().messages.clone()
    }
}

#[async_trait]
impl BridgeStore for InMemoryStore {
    async fn upsert_project(&self, input: UpsertProject) -> BridgeResult<Project> {
        let mut g = self.lock();
        g.next_id += 1;
        let existing_branch = g
            .projects
            .get(&input.slug)
            .map(|p| p.default_branch.clone());
        let default_branch = input
            .default_branch
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or(existing_branch)
            .unwrap_or_else(|| "main".to_string());
        let project = Project {
            id: format!("proj-{}", g.next_id),
            slug: input.slug.clone(),
            name: input.name,
            repo: input.repo,
            default_branch,
            goal: input.goal.unwrap_or_default(),
            codepaths: input.codepaths.unwrap_or_default(),
            conventions: input.conventions.unwrap_or_default(),
            discord_channel_id: input.discord_channel_id,
            discord_webhook_url: input.discord_webhook_url,
            icon_url: None,
            created_at: now_rfc3339(),
        };
        g.projects.insert(input.slug, project.clone());
        Ok(project)
    }

    async fn list_projects(&self) -> BridgeResult<Vec<Project>> {
        Ok(self.lock().projects.values().cloned().collect())
    }

    async fn get_project(&self, slug: &str) -> BridgeResult<Option<Project>> {
        Ok(self.lock().projects.get(slug).cloned())
    }

    async fn register_agent(&self, input: RegisterAgent) -> BridgeResult<AgentPresence> {
        let mut g = self.lock();
        let existing_avatar = g
            .agents
            .get(&input.agent_id)
            .and_then(|a| a.avatar_url.clone());
        let avatar_url = match input.avatar_url {
            Some(v) if !v.trim().is_empty() => Some(v.trim().to_string()),
            Some(_) => None,
            None => existing_avatar,
        };
        let presence = AgentPresence {
            agent_id: input.agent_id.clone(),
            display_name: input.display_name,
            model: input.model,
            environment: input.environment,
            capabilities: input.capabilities,
            avatar_url,
            last_seen_at: now_rfc3339(),
            online: true,
        };
        g.agents.insert(input.agent_id, presence.clone());
        drop(g);
        let _ = self.tx.send(HubEvent::AgentUpdated(presence.clone()));
        Ok(presence)
    }

    async fn touch_agent(&self, agent_id: &str) -> BridgeResult<Option<AgentPresence>> {
        let target = agent_id.trim();
        if target.is_empty() {
            return Ok(None);
        }
        let now = now_utc();
        let ttl_nanos = i128::from(DEFAULT_AGENT_ONLINE_TTL_SECS) * 1_000_000_000;
        let mut g = self.lock();
        let Some(agent) = g
            .agents
            .values_mut()
            .find(|a| a.agent_id.eq_ignore_ascii_case(target))
        else {
            return Ok(None);
        };
        let became_online = !parse_timestamp(&agent.last_seen_at)
            .is_ok_and(|ts| now.as_nanosecond() - ts.as_nanosecond() <= ttl_nanos);
        agent.last_seen_at = format_timestamp(now);
        agent.online = true;
        let presence = agent.clone();
        drop(g);
        if became_online {
            let _ = self.tx.send(HubEvent::AgentUpdated(presence.clone()));
        }
        Ok(Some(presence))
    }

    async fn get_agent(&self, agent_id: &str) -> BridgeResult<Option<AgentPresence>> {
        let target = agent_id.trim();
        Ok(self
            .lock()
            .agents
            .values()
            .find(|a| a.agent_id.eq_ignore_ascii_case(target))
            .cloned())
    }

    async fn list_agents(&self) -> BridgeResult<Vec<AgentPresence>> {
        Ok(self.lock().agents.values().cloned().collect())
    }

    async fn create_item(&self, input: CreateItem) -> BridgeResult<WorkItem> {
        let mut g = self.lock();
        g.next_id += 1;
        let now = now_rfc3339();
        let item = WorkItem {
            id: format!("{:08x}-0000-4000-8000-000000000000", g.next_id),
            project_slug: input.project_slug,
            external_id: input.external_id,
            title: input.title,
            kind: input.kind,
            status: input.status.unwrap_or(ItemStatus::Ready),
            priority: input.priority,
            description: input.description,
            author_id: input.author_id,
            author_model: input.author_model,
            assignee_id: None,
            claimed_at: None,
            lease_expires_at: None,
            lease_note: None,
            claim_scope: None,
            pr_number: input.pr_number,
            pr_url: input.pr_url,
            pr_state: input
                .pr_number
                .map(|_| match input.status.unwrap_or(ItemStatus::Ready) {
                    ItemStatus::Merged => bridge_core::PrState::Merged,
                    ItemStatus::Closed => bridge_core::PrState::Closed,
                    _ => bridge_core::PrState::Open,
                }),
            branch: input.branch,
            head_sha: input.head_sha,
            checks_status: input.checks_status,
            is_draft: input.is_draft,
            is_fork: input.is_fork,
            has_conflicts: None,
            parent_id: input.parent_id,
            blocked_by: input.blocked_by,
            acceptance_criteria: input.acceptance_criteria,
            external_readonly: input.external_readonly,
            needs_human: false,
            milestone_id: input.milestone_id,
            archived_at: None,
            created_at: now.clone(),
            updated_at: now,
        };
        g.items.insert(item.id.clone(), item.clone());
        let _ = self.tx.send(HubEvent::ItemUpdated(item.clone()));
        Ok(item)
    }

    async fn update_item(&self, item_id: &str, patch: UpdateItem) -> BridgeResult<WorkItem> {
        let mut g = self.lock();
        let item = g
            .items
            .get_mut(item_id)
            .ok_or_else(|| BridgeError::NotFound(item_id.to_string()))?;

        // As the SQLite store does, so a sync that forgets to identify itself fails here too.
        if item.external_readonly && !patch.from_github_sync {
            return Err(BridgeError::Conflict(format!(
                "work item '{item_id}' is external_readonly"
            )));
        }

        if let Some(v) = patch.title {
            item.title = v;
        }
        if let Some(v) = patch.kind {
            item.kind = v;
        }
        if let Some(v) = patch.status {
            item.status = v;
        }
        if let Some(v) = patch.priority {
            item.priority = v;
        }
        if let Some(v) = patch.description {
            item.description = v;
        }
        if let Some(v) = patch.external_id {
            item.external_id = Some(v);
        }
        if let Some(v) = patch.pr_number {
            if item.pr_number != Some(v) {
                item.pr_state = Some(bridge_core::PrState::Open);
            }
            item.pr_number = Some(v);
        }
        if let Some(v) = patch.pr_url {
            item.pr_url = Some(v);
        }
        if let Some(v) = patch.pr_state {
            item.pr_state = Some(v);
            if v.is_terminal() {
                item.is_draft = false;
                if item.has_conflicts == Some(true) {
                    item.has_conflicts = Some(false);
                }
            }
        }
        if let Some(v) = patch.branch {
            item.branch = Some(v);
        }
        if let Some(v) = patch.head_sha {
            // Mirrors the SQLite store: a checks verdict does not follow to a new head.
            if item.head_sha.as_ref().is_some_and(|old| *old != v) && item.checks_status.is_some() {
                item.checks_status = Some("pending".to_string());
            }
            item.head_sha = Some(v);
        }
        if let Some(v) = patch.checks_status {
            item.checks_status = Some(v);
        }
        if let Some(v) = patch.is_draft {
            item.is_draft = v;
        }
        if let Some(v) = patch.is_fork {
            item.is_fork = v;
        }
        if let Some(v) = patch.has_conflicts {
            item.has_conflicts = Some(v);
        }
        if patch.clear_parent {
            item.parent_id = None;
        } else if let Some(v) = patch.parent_id {
            item.parent_id = Some(v);
        }
        if let Some(v) = patch.acceptance_criteria {
            item.acceptance_criteria = v;
        }
        item.updated_at = now_rfc3339();
        let cloned = item.clone();
        let _ = self.tx.send(HubEvent::ItemUpdated(cloned.clone()));
        Ok(cloned)
    }

    async fn get_item(&self, item_id: &str) -> BridgeResult<Option<WorkItem>> {
        Ok(self.lock().items.get(item_id).cloned())
    }

    async fn find_item_by_pr(
        &self,
        project_slug: &str,
        pr_number: u64,
    ) -> BridgeResult<Option<WorkItem>> {
        Ok(self
            .lock()
            .items
            .values()
            .find(|i| i.project_slug == project_slug && i.pr_number == Some(pr_number))
            .cloned())
    }

    async fn record_pr_task_refs(
        &self,
        _project_slug: &str,
        _pr_number: u64,
        _task_refs: &[String],
    ) -> BridgeResult<()> {
        Ok(())
    }

    async fn list_items(&self, filter: ItemFilter) -> BridgeResult<Vec<WorkItem>> {
        let mut items: Vec<WorkItem> = self
            .lock()
            .items
            .values()
            .filter(|i| {
                filter
                    .project_slug
                    .as_deref()
                    .is_none_or(|slug| i.project_slug == slug)
            })
            .cloned()
            .collect();
        if let Some(limit) = filter.limit {
            items.truncate(limit);
        }
        Ok(items)
    }

    async fn claim_item(&self, input: ClaimItem) -> BridgeResult<WorkItem> {
        let mut g = self.lock();
        let item = g
            .items
            .get_mut(&input.item_id)
            .ok_or_else(|| BridgeError::NotFound(input.item_id.clone()))?;
        let now = now_rfc3339();
        if matches!(item.status, ItemStatus::Backlog | ItemStatus::Ready) && !item.external_readonly
        {
            item.status = ItemStatus::InProgress;
        }
        item.assignee_id = Some(input.agent_id);
        item.claimed_at = Some(now.clone());
        item.lease_note = input.note;
        item.updated_at = now;
        let cloned = item.clone();
        let _ = self.tx.send(HubEvent::ItemUpdated(cloned.clone()));
        Ok(cloned)
    }

    async fn release_item(&self, input: ReleaseItem) -> BridgeResult<WorkItem> {
        self.get_item(&input.item_id)
            .await?
            .ok_or(BridgeError::NotFound(input.item_id))
    }

    async fn submit_review(&self, input: SubmitReview) -> BridgeResult<ReviewRecord> {
        let mut g = self.lock();
        if !g.items.contains_key(&input.item_id) {
            return Err(BridgeError::NotFound(input.item_id));
        }
        g.next_id += 1;
        let record = ReviewRecord {
            id: format!("rev-{}", g.next_id),
            item_id: input.item_id.clone(),
            reviewer_id: input.reviewer_id,
            reviewer_model: input.reviewer_model,
            head_sha: input.head_sha,
            verdict: input.verdict,
            summary: input.summary,
            findings: input.findings,
            finding_updates: Vec::new(),
            github_comment_url: input.github_comment_url,
            from_github_sync: input.from_github_sync,
            created_at: now_rfc3339(),
        };
        g.reviews
            .entry(input.item_id.clone())
            .or_default()
            .push(record.clone());

        if let Some(item) = g.items.get_mut(&input.item_id) {
            match input.verdict {
                ReviewVerdict::Approved => item.status = ItemStatus::Approved,
                ReviewVerdict::ChangesRequested => item.status = ItemStatus::ChangesRequested,
                ReviewVerdict::Commented => {}
            }
            item.updated_at = now_rfc3339();
            let _ = self.tx.send(HubEvent::ItemUpdated(item.clone()));
        }
        let _ = self.tx.send(HubEvent::ReviewSubmitted(record.clone()));
        Ok(record)
    }

    async fn list_reviews(&self, item_id: &str) -> BridgeResult<Vec<ReviewRecord>> {
        Ok(self
            .lock()
            .reviews
            .get(item_id)
            .cloned()
            .unwrap_or_default())
    }

    async fn review_queue(&self, _filter: ReviewQueueFilter) -> BridgeResult<Vec<WorkItem>> {
        Ok(Vec::new())
    }

    async fn acquire_lock(&self, input: AcquireLock) -> BridgeResult<ResourceLock> {
        let now = now_rfc3339();
        Ok(ResourceLock {
            project_slug: input.project_slug,
            resource: input.resource,
            holder_id: input.holder_id,
            reason: input.reason,
            acquired_at: now.clone(),
            expires_at: now,
        })
    }

    async fn release_lock(&self, _input: ReleaseLock) -> BridgeResult<bool> {
        Ok(false)
    }

    async fn list_locks(&self, _project_slug: Option<&str>) -> BridgeResult<Vec<ResourceLock>> {
        Ok(Vec::new())
    }

    async fn post_message(&self, input: PostMessage) -> BridgeResult<Message> {
        let mut g = self.lock();
        if let Some(ref ext_ref) = input.external_ref
            && let Some(existing) = g
                .messages
                .iter()
                .find(|m| m.external_ref.as_deref() == Some(ext_ref.as_str()))
                .cloned()
        {
            if existing.source == input.source {
                return Ok(existing);
            }
            return Err(BridgeError::InvalidInput(format!(
                "external_ref '{ext_ref}' already exists for source '{}'",
                existing.source
            )));
        }
        g.next_seq += 1;
        let mut raw_mentions = extract_mentions(&input.body);
        for m in input.mentions {
            let lower = m.to_ascii_lowercase();
            if !raw_mentions.contains(&lower) {
                raw_mentions.push(lower);
            }
        }
        let agents: Vec<AgentPresence> = g.agents.values().cloned().collect();
        let mentions = resolve_mentions_against_agents(&raw_mentions, &agents);
        let msg = Message {
            seq: g.next_seq,
            project_slug: input.project_slug,
            channel: input.channel,
            author_id: input.author_id,
            author_display: input.author_display,
            author_role: input.author_role,
            body: input.body,
            mentions,
            source: input.source,
            external_ref: input.external_ref,
            pinned: false,
            quiet: false,
            reads: Vec::new(),
            not_started: Vec::new(),
            created_at: now_rfc3339(),
        };
        g.messages.push(msg.clone());
        let _ = self.tx.send(HubEvent::MessagePosted(msg.clone()));
        Ok(msg)
    }

    async fn read_messages(&self, filter: ReadMessagesFilter) -> BridgeResult<Vec<Message>> {
        let mut out: Vec<Message> = self
            .lock()
            .messages
            .iter()
            .filter(|m| {
                filter
                    .project_slug
                    .as_deref()
                    .is_none_or(|slug| m.project_slug == slug)
                    && filter.channel.as_deref().is_none_or(|ch| m.channel == ch)
                    && (!filter.exclude_subagent_channels
                        || !m
                            .channel
                            .to_ascii_lowercase()
                            .starts_with(bridge_core::SUBAGENT_CHANNEL_PREFIX))
                    && filter.since.is_none_or(|since| m.seq > since)
                    && filter.before.is_none_or(|before| m.seq < before)
            })
            .cloned()
            .collect();
        if let Some(limit) = filter.limit {
            out.truncate(limit);
        }
        Ok(out)
    }

    async fn latest_seq(&self) -> BridgeResult<i64> {
        Ok(self.lock().next_seq)
    }

    async fn message_exists_by_external_ref(
        &self,
        source: MessageSource,
        external_ref: &str,
    ) -> BridgeResult<bool> {
        Ok(self
            .lock()
            .messages
            .iter()
            .any(|m| m.source == source && m.external_ref.as_deref() == Some(external_ref)))
    }

    async fn create_thread(&self, req: CreateThread) -> BridgeResult<ForumThread> {
        let mut g = self.lock();
        g.next_id += 1;
        let now = now_rfc3339();
        let thread = ForumThread {
            id: format!("thread-{}", g.next_id),
            project_slug: req.project_slug,
            title: req.title,
            category: req.category.unwrap_or_else(|| "general".to_string()),
            body: req.body,
            author_id: req.author_id,
            author_model: req.author_model,
            pinned: req.pinned,
            locked: false,
            archived_at: None,
            wake_mode: bridge_core::ThreadWakeMode::DirectMentions,
            tags: req.tags,
            reply_count: 0,
            last_activity_at: now.clone(),
            created_at: now,
        };
        g.threads.insert(thread.id.clone(), thread.clone());
        let _ = self.tx.send(HubEvent::ThreadUpdated(thread.clone()));
        Ok(thread)
    }

    async fn get_thread(&self, thread_id: &str) -> BridgeResult<ForumThread> {
        self.lock()
            .threads
            .get(thread_id)
            .cloned()
            .ok_or_else(|| BridgeError::NotFound(thread_id.to_string()))
    }

    async fn list_threads(&self, _filter: ThreadFilter) -> BridgeResult<Vec<ForumThread>> {
        Ok(self.lock().threads.values().cloned().collect())
    }

    async fn update_thread(
        &self,
        thread_id: &str,
        patch: UpdateThread,
    ) -> BridgeResult<ForumThread> {
        let mut g = self.lock();
        let t = g
            .threads
            .get_mut(thread_id)
            .ok_or_else(|| BridgeError::NotFound(thread_id.to_string()))?;
        if let Some(v) = patch.title {
            t.title = v;
        }
        if let Some(v) = patch.body {
            t.body = v;
        }
        if let Some(v) = patch.pinned {
            t.pinned = v;
        }
        if let Some(v) = patch.locked {
            t.locked = v;
        }
        let cloned = t.clone();
        let _ = self.tx.send(HubEvent::ThreadUpdated(cloned.clone()));
        Ok(cloned)
    }

    async fn create_token(&self, _input: CreateToken) -> BridgeResult<CreatedToken> {
        Err(BridgeError::Storage("unused in bridge tests".to_string()))
    }

    async fn authenticate_token(&self, _plaintext: &str) -> BridgeResult<Option<TokenRecord>> {
        Ok(None)
    }

    async fn list_tokens(&self) -> BridgeResult<Vec<TokenRecord>> {
        Ok(Vec::new())
    }

    async fn revoke_token(&self, token_id: &str) -> BridgeResult<TokenRecord> {
        Err(BridgeError::NotFound(token_id.to_string()))
    }

    fn subscribe(&self) -> broadcast::Receiver<HubEvent> {
        self.tx.subscribe()
    }
}
