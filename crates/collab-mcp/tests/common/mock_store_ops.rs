//! State-mutation and query helpers backing [`super::MockStore`].

use collab_core::{
    AcquireLock, AgentPresence, ClaimItem, CollabError, CollabResult, CreateItem, CreateThread,
    DEFAULT_LEASE_SECS, DEFAULT_LOCK_TTL_SECS, DEFAULT_MESSAGE_LIMIT, DEFAULT_THREAD_CATEGORY,
    ForumThread, HubEvent, ItemFilter, ItemStatus, Message, PostMessage, Project,
    ReadMessagesFilter, RegisterAgent, ReleaseItem, ReleaseLock, ResourceLock, ReviewQueueFilter,
    ReviewRecord, ReviewVerdict, SubmitReview, ThreadFilter, UpdateItem, UpdateThread,
    UpsertProject, WorkItem, extract_mentions, is_expired, now_rfc3339, now_utc,
    rfc3339_after_secs,
};
use uuid::Uuid;

use super::mock_store::MockStore;

impl MockStore {
    pub(super) fn op_upsert_project(&self, input: UpsertProject) -> CollabResult<Project> {
        let mut data = self.lock_data()?;
        let now = now_rfc3339();
        let entry = data
            .projects
            .entry(input.slug.clone())
            .or_insert_with(|| Project {
                id: format!("proj-{}", Uuid::new_v4()),
                slug: input.slug.clone(),
                name: input.name.clone(),
                repo: input.repo.clone(),
                default_branch: input.default_branch.clone(),
                goal: String::new(),
                codepaths: Vec::new(),
                conventions: String::new(),
                discord_channel_id: None,
                created_at: now,
            });
        entry.name = input.name;
        entry.repo = input.repo;
        entry.default_branch = input.default_branch;
        if let Some(v) = input.goal {
            entry.goal = v;
        }
        if let Some(v) = input.codepaths {
            entry.codepaths = v;
        }
        if let Some(v) = input.conventions {
            entry.conventions = v;
        }
        if let Some(v) = input.discord_channel_id {
            let trimmed = v.trim();
            entry.discord_channel_id = (!trimmed.is_empty()).then(|| trimmed.to_string());
        }
        Ok(entry.clone())
    }

    pub(super) fn op_register_agent(&self, input: RegisterAgent) -> CollabResult<AgentPresence> {
        let presence = AgentPresence {
            agent_id: input.agent_id.clone(),
            display_name: input.display_name,
            model: input.model,
            environment: input.environment,
            capabilities: input.capabilities,
            last_seen_at: now_rfc3339(),
            online: true,
        };
        self.lock_data()?
            .agents
            .insert(input.agent_id, presence.clone());
        let _ = self.tx.send(HubEvent::AgentUpdated(presence.clone()));
        Ok(presence)
    }

    pub(super) fn op_create_item(&self, input: CreateItem) -> CollabResult<WorkItem> {
        let now = now_rfc3339();
        let item = WorkItem {
            id: format!("item-{}", Uuid::new_v4()),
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
            lease_expires_at: None,
            lease_note: None,
            pr_number: input.pr_number,
            pr_url: input.pr_url,
            branch: input.branch,
            head_sha: input.head_sha,
            checks_status: input.checks_status,
            created_at: now.clone(),
            updated_at: now,
        };
        self.lock_data()?
            .items
            .insert(item.id.clone(), item.clone());
        let _ = self.tx.send(HubEvent::ItemUpdated(item.clone()));
        Ok(item)
    }

    pub(super) fn op_update_item(&self, id: &str, patch: UpdateItem) -> CollabResult<WorkItem> {
        let mut data = self.lock_data()?;
        let item = data
            .items
            .get_mut(id)
            .ok_or_else(|| CollabError::NotFound(format!("item '{id}'")))?;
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
        if let Some(v) = patch.head_sha {
            item.head_sha = Some(v);
        }
        item.updated_at = now_rfc3339();
        let cloned = item.clone();
        let _ = self.tx.send(HubEvent::ItemUpdated(cloned.clone()));
        Ok(cloned)
    }

    pub(super) fn op_list_items(&self, f: &ItemFilter) -> CollabResult<Vec<WorkItem>> {
        let data = self.lock_data()?;
        let mut out: Vec<WorkItem> = data
            .items
            .values()
            .filter(|it| {
                f.project_slug
                    .as_deref()
                    .is_none_or(|p| it.project_slug == p)
                    && f.kind.is_none_or(|k| it.kind == k)
                    && f.status.is_none_or(|s| it.status == s)
                    && f.priority.is_none_or(|p| it.priority == p)
                    && f.assignee_id
                        .as_deref()
                        .is_none_or(|a| it.assignee_id.as_deref() == Some(a))
            })
            .cloned()
            .collect();
        if let Some(limit) = f.limit {
            out.truncate(limit);
        }
        Ok(out)
    }

    pub(super) fn op_claim_item(&self, input: ClaimItem) -> CollabResult<WorkItem> {
        let mut data = self.lock_data()?;
        let item = data
            .items
            .get_mut(&input.item_id)
            .ok_or_else(|| CollabError::NotFound(format!("item '{}'", input.item_id)))?;
        let now = now_utc();
        if let (Some(holder), Some(exp)) = (&item.assignee_id, &item.lease_expires_at)
            && holder != &input.agent_id
            && !is_expired(exp, now).unwrap_or(true)
            && !input.force
        {
            return Err(CollabError::AlreadyClaimed {
                holder: holder.clone(),
                expires_at: exp.clone(),
            });
        }
        item.assignee_id = Some(input.agent_id);
        item.lease_expires_at = Some(rfc3339_after_secs(
            input.lease_secs.unwrap_or(DEFAULT_LEASE_SECS),
        )?);
        item.lease_note = input.note;
        if matches!(item.status, ItemStatus::Backlog | ItemStatus::Ready) {
            item.status = ItemStatus::InProgress;
        }
        item.updated_at = now_rfc3339();
        let cloned = item.clone();
        let _ = self.tx.send(HubEvent::ItemUpdated(cloned.clone()));
        Ok(cloned)
    }

    pub(super) fn op_release_item(&self, input: &ReleaseItem) -> CollabResult<WorkItem> {
        let mut data = self.lock_data()?;
        let item = data
            .items
            .get_mut(&input.item_id)
            .ok_or_else(|| CollabError::NotFound(format!("item '{}'", input.item_id)))?;
        if let Some(holder) = &item.assignee_id
            && holder != &input.agent_id
            && !input.force
        {
            return Err(CollabError::Forbidden);
        }
        item.assignee_id = None;
        item.lease_expires_at = None;
        item.lease_note = None;
        if let Some(st) = input.next_status {
            item.status = st;
        }
        item.updated_at = now_rfc3339();
        let cloned = item.clone();
        let _ = self.tx.send(HubEvent::ItemUpdated(cloned.clone()));
        Ok(cloned)
    }

    pub(super) fn op_submit_review(&self, input: SubmitReview) -> CollabResult<ReviewRecord> {
        let mut data = self.lock_data()?;
        let item = data
            .items
            .get_mut(&input.item_id)
            .ok_or_else(|| CollabError::NotFound(format!("item '{}'", input.item_id)))?;
        match input.verdict {
            ReviewVerdict::Approved => item.status = ItemStatus::Approved,
            ReviewVerdict::ChangesRequested => item.status = ItemStatus::ChangesRequested,
            ReviewVerdict::Commented => {}
        }
        item.updated_at = now_rfc3339();
        let updated_item = item.clone();
        let review = ReviewRecord {
            id: format!("rev-{}", Uuid::new_v4()),
            item_id: input.item_id,
            reviewer_id: input.reviewer_id,
            reviewer_model: input.reviewer_model,
            head_sha: input.head_sha,
            verdict: input.verdict,
            summary: input.summary,
            findings: input.findings,
            github_comment_url: input.github_comment_url,
            created_at: now_rfc3339(),
        };
        data.reviews.push(review.clone());
        drop(data);
        let _ = self.tx.send(HubEvent::ReviewSubmitted(review.clone()));
        let _ = self.tx.send(HubEvent::ItemUpdated(updated_item));
        Ok(review)
    }

    pub(super) fn op_review_queue(&self, f: &ReviewQueueFilter) -> CollabResult<Vec<WorkItem>> {
        let data = self.lock_data()?;
        let mut out: Vec<WorkItem> = data
            .items
            .values()
            .filter(|it| {
                matches!(
                    it.status,
                    ItemStatus::InReview | ItemStatus::ChangesRequested
                ) && f
                    .project_slug
                    .as_deref()
                    .is_none_or(|p| it.project_slug == p)
                    && f.reviewer_id
                        .as_deref()
                        .is_none_or(|rid| it.author_id != rid)
                    && !(f.prefer_cross_model
                        && f.reviewer_model.as_deref().is_some_and(|rm| {
                            it.author_model
                                .as_deref()
                                .is_some_and(|am| am.eq_ignore_ascii_case(rm))
                        }))
            })
            .cloned()
            .collect();
        if let Some(limit) = f.limit {
            out.truncate(limit);
        }
        Ok(out)
    }

    pub(super) fn op_acquire_lock(&self, input: AcquireLock) -> CollabResult<ResourceLock> {
        let mut data = self.lock_data()?;
        let key = (input.project_slug.clone(), input.resource.clone());
        let now = now_utc();
        if let Some(ex) = data.locks.get(&key)
            && ex.holder_id != input.holder_id
            && !is_expired(&ex.expires_at, now).unwrap_or(true)
            && !input.force
        {
            return Err(CollabError::LockHeld {
                holder: ex.holder_id.clone(),
                expires_at: ex.expires_at.clone(),
                reason: ex.reason.clone(),
            });
        }
        let lock = ResourceLock {
            project_slug: input.project_slug.clone(),
            resource: input.resource.clone(),
            holder_id: input.holder_id,
            reason: input.reason,
            acquired_at: now_rfc3339(),
            expires_at: rfc3339_after_secs(input.ttl_secs.unwrap_or(DEFAULT_LOCK_TTL_SECS))?,
        };
        data.locks.insert(key, lock.clone());
        let _ = self.tx.send(HubEvent::LockChanged {
            project_slug: input.project_slug,
            resource: input.resource,
            lock: Some(lock.clone()),
        });
        Ok(lock)
    }

    pub(super) fn op_release_lock(&self, input: ReleaseLock) -> CollabResult<bool> {
        let mut data = self.lock_data()?;
        let key = (input.project_slug.clone(), input.resource.clone());
        if let Some(ex) = data.locks.get(&key)
            && ex.holder_id != input.holder_id
            && !input.force
        {
            return Err(CollabError::Forbidden);
        }
        let removed = data.locks.remove(&key).is_some();
        if removed {
            let _ = self.tx.send(HubEvent::LockChanged {
                project_slug: input.project_slug,
                resource: input.resource,
                lock: None,
            });
        }
        Ok(removed)
    }

    pub(super) fn op_list_locks(&self, slug: Option<&str>) -> CollabResult<Vec<ResourceLock>> {
        let now = now_utc();
        Ok(self
            .lock_data()?
            .locks
            .values()
            .filter(|l| {
                slug.is_none_or(|p| l.project_slug == p)
                    && !is_expired(&l.expires_at, now).unwrap_or(true)
            })
            .cloned()
            .collect())
    }

    pub(super) fn op_post_message(&self, input: PostMessage) -> CollabResult<Message> {
        let mut data = self.lock_data()?;
        if let Some(tid) = input.channel.strip_prefix("thread:")
            && let Some(t) = data.threads.get_mut(tid)
        {
            if t.locked {
                return Err(CollabError::Forbidden);
            }
            t.reply_count += 1;
            t.last_activity_at = now_rfc3339();
        }
        data.next_seq += 1;
        let mut mentions = extract_mentions(&input.body);
        for explicit in input.mentions {
            let norm = explicit.trim().trim_start_matches('@').to_ascii_lowercase();
            if !norm.is_empty() && !mentions.contains(&norm) {
                mentions.push(norm);
            }
        }
        mentions.sort();
        let msg = Message {
            seq: data.next_seq,
            project_slug: input.project_slug,
            channel: input.channel,
            author_id: input.author_id,
            author_display: input.author_display,
            body: input.body,
            mentions,
            source: input.source,
            external_ref: input.external_ref,
            created_at: now_rfc3339(),
        };
        data.messages.push(msg.clone());
        drop(data);
        let _ = self.tx.send(HubEvent::MessagePosted(msg.clone()));
        Ok(msg)
    }

    pub(super) fn op_read_messages(&self, f: &ReadMessagesFilter) -> CollabResult<Vec<Message>> {
        let data = self.lock_data()?;
        let limit = f.limit.unwrap_or(DEFAULT_MESSAGE_LIMIT);
        Ok(data
            .messages
            .iter()
            .filter(|m| {
                f.project_slug
                    .as_deref()
                    .is_none_or(|p| m.project_slug == p)
                    && f.channel.as_deref().is_none_or(|c| m.channel == c)
                    && f.since.is_none_or(|s| m.seq > s)
                    && f.mention.as_deref().is_none_or(|t| {
                        m.mentions
                            .iter()
                            .any(|x| x.eq_ignore_ascii_case(t) || x.eq_ignore_ascii_case("all"))
                    })
            })
            .take(limit)
            .cloned()
            .collect())
    }

    pub(super) fn op_create_thread(&self, req: CreateThread) -> CollabResult<ForumThread> {
        let now = now_rfc3339();
        let thread = ForumThread {
            id: format!("thr-{}", Uuid::new_v4()),
            project_slug: req.project_slug,
            title: req.title,
            category: req
                .category
                .unwrap_or_else(|| DEFAULT_THREAD_CATEGORY.to_string()),
            body: req.body,
            author_id: req.author_id,
            author_model: req.author_model,
            pinned: req.pinned,
            locked: false,
            tags: req.tags,
            reply_count: 0,
            last_activity_at: now.clone(),
            created_at: now,
        };
        self.lock_data()?
            .threads
            .insert(thread.id.clone(), thread.clone());
        let _ = self.tx.send(HubEvent::ThreadUpdated(thread.clone()));
        Ok(thread)
    }

    pub(super) fn op_list_threads(&self, f: &ThreadFilter) -> CollabResult<Vec<ForumThread>> {
        let data = self.lock_data()?;
        let mut out: Vec<ForumThread> = data
            .threads
            .values()
            .filter(|t| {
                f.project_slug
                    .as_deref()
                    .is_none_or(|p| t.project_slug == p)
                    && f.category
                        .as_deref()
                        .is_none_or(|c| t.category.eq_ignore_ascii_case(c))
                    && f.tag
                        .as_deref()
                        .is_none_or(|tag| t.tags.iter().any(|x| x == tag))
            })
            .cloned()
            .collect();
        if let Some(limit) = f.limit {
            out.truncate(limit);
        }
        Ok(out)
    }

    pub(super) fn op_update_thread(&self, id: &str, p: UpdateThread) -> CollabResult<ForumThread> {
        let mut data = self.lock_data()?;
        let t = data
            .threads
            .get_mut(id)
            .ok_or_else(|| CollabError::NotFound(format!("thread '{id}'")))?;
        if let Some(v) = p.title {
            t.title = v;
        }
        if let Some(v) = p.body {
            t.body = v;
        }
        if let Some(v) = p.category {
            t.category = v;
        }
        if let Some(v) = p.tags {
            t.tags = v;
        }
        if let Some(v) = p.pinned {
            t.pinned = v;
        }
        if let Some(v) = p.locked {
            t.locked = v;
        }
        t.last_activity_at = now_rfc3339();
        let cloned = t.clone();
        let _ = self.tx.send(HubEvent::ThreadUpdated(cloned.clone()));
        Ok(cloned)
    }
}
