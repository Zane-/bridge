//! State-mutation and query helpers backing [`super::MockStore`].

use bridge_core::{
    AcquireLock, AgentPresence, BridgeError, BridgeResult, ClaimItem, CreateItem, CreateMilestone,
    CreateThread, DEFAULT_AGENT_ONLINE_TTL_SECS, DEFAULT_LEASE_SECS, DEFAULT_LOCK_TTL_SECS,
    DEFAULT_MESSAGE_LIMIT, DEFAULT_THREAD_CATEGORY, ForumThread, HubEvent, ItemFilter, ItemKind,
    ItemStatus, MAX_MESSAGE_LIMIT, Message, Milestone, MilestoneCounts, MilestoneStatus,
    PostMessage, Project, ReadMessagesFilter, RegisterAgent, ReleaseItem, ReleaseLock,
    ResourceLock, ReviewQueueFilter, ReviewRecord, ReviewVerdict, SUBAGENT_CHANNEL_PREFIX,
    SubmitReview, ThreadFilter, UpdateItem, UpdateMilestone, UpdateThread, UpsertProject, WorkItem,
    extract_mentions, format_timestamp, is_expired, now_rfc3339, now_utc, parse_timestamp,
    resolve_mentions_against_agents, rfc3339_after_secs, validate_discord_webhook_url,
    validate_http_url,
};
use uuid::Uuid;

use super::mock_store::MockStore;

fn is_online_at(last_seen_at: &str, now_nanos: i128) -> bool {
    let ttl_nanos = i128::from(DEFAULT_AGENT_ONLINE_TTL_SECS) * 1_000_000_000;
    parse_timestamp(last_seen_at).is_ok_and(|ts| now_nanos - ts.as_nanosecond() <= ttl_nanos)
}

impl MockStore {
    pub(super) fn op_upsert_project(&self, input: UpsertProject) -> BridgeResult<Project> {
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
                default_branch: input
                    .default_branch
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("main")
                    .to_string(),
                goal: String::new(),
                codepaths: Vec::new(),
                conventions: String::new(),
                discord_channel_id: None,
                discord_webhook_url: None,
                icon_url: None,
                created_at: now,
            });
        entry.name = input.name;
        if input.repo.is_some() {
            entry.repo = input.repo;
        }
        if let Some(branch) = input.default_branch.as_deref().map(str::trim)
            && !branch.is_empty()
        {
            entry.default_branch = branch.to_string();
        }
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
        if let Some(v) = input.discord_webhook_url {
            let trimmed = v.trim();
            entry.discord_webhook_url = if trimmed.is_empty() {
                None
            } else {
                Some(validate_discord_webhook_url(
                    "discord_webhook_url",
                    trimmed,
                )?)
            };
        }
        Ok(entry.clone())
    }

    pub(super) fn op_register_agent(&self, input: RegisterAgent) -> BridgeResult<AgentPresence> {
        let mut data = self.lock_data()?;
        let existing_avatar = data
            .agents
            .get(&input.agent_id)
            .and_then(|a| a.avatar_url.clone());
        let avatar_url = match input.avatar_url {
            Some(v) => {
                let trimmed = v.trim();
                if trimmed.is_empty() {
                    None
                } else {
                    Some(validate_http_url("avatar_url", trimmed)?)
                }
            }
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
        data.agents.insert(input.agent_id, presence.clone());
        drop(data);
        let _ = self.tx.send(HubEvent::AgentUpdated(presence.clone()));
        Ok(presence)
    }

    pub(super) fn op_touch_agent(&self, agent_id: &str) -> BridgeResult<Option<AgentPresence>> {
        let mut data = self.lock_data()?;
        data.touch_calls.push(agent_id.to_string());
        if data.fail_touch_agent {
            return Err(BridgeError::Storage(
                "injected touch_agent failure".to_string(),
            ));
        }
        let target = agent_id.trim();
        if target.is_empty() {
            return Ok(None);
        }
        let now = now_utc();
        let now_nanos = now.as_nanosecond();
        let Some(agent) = data
            .agents
            .values_mut()
            .find(|a| a.agent_id.eq_ignore_ascii_case(target))
        else {
            return Ok(None);
        };
        let became_online = !is_online_at(&agent.last_seen_at, now_nanos);
        agent.last_seen_at = format_timestamp(now);
        agent.online = true;
        let presence = agent.clone();
        drop(data);
        if became_online {
            let _ = self.tx.send(HubEvent::AgentUpdated(presence.clone()));
        }
        Ok(Some(presence))
    }

    pub(super) fn op_get_agent(&self, agent_id: &str) -> BridgeResult<Option<AgentPresence>> {
        let target = agent_id.trim();
        if target.is_empty() {
            return Ok(None);
        }
        let now_nanos = now_utc().as_nanosecond();
        Ok(self
            .lock_data()?
            .agents
            .values()
            .find(|a| a.agent_id.eq_ignore_ascii_case(target))
            .cloned()
            .map(|mut a| {
                a.online = is_online_at(&a.last_seen_at, now_nanos);
                a
            }))
    }

    pub(super) fn op_list_agents(&self) -> BridgeResult<Vec<AgentPresence>> {
        let now_nanos = now_utc().as_nanosecond();
        Ok(self
            .lock_data()?
            .agents
            .values()
            .cloned()
            .map(|mut a| {
                a.online = is_online_at(&a.last_seen_at, now_nanos);
                a
            })
            .collect())
    }

    pub(super) fn op_create_item(&self, input: CreateItem) -> BridgeResult<WorkItem> {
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
            needs_human: input.needs_human,
            milestone_id: input.milestone_id,
            archived_at: None,
            created_at: now.clone(),
            updated_at: now,
        };
        self.lock_data()?
            .items
            .insert(item.id.clone(), item.clone());
        let _ = self.tx.send(HubEvent::ItemUpdated(item.clone()));
        Ok(item)
    }

    pub(super) fn op_update_item(&self, id: &str, patch: UpdateItem) -> BridgeResult<WorkItem> {
        let mut data = self.lock_data()?;
        let item = data
            .items
            .get_mut(id)
            .ok_or_else(|| BridgeError::NotFound(format!("item '{id}'")))?;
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
        if let Some(v) = patch.author_id {
            item.author_id = v;
        }
        match patch.author_model {
            bridge_core::AuthorModelPatch::Unchanged => {}
            bridge_core::AuthorModelPatch::Clear => item.author_model = None,
            bridge_core::AuthorModelPatch::Set(v) => item.author_model = Some(v),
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
        }
        if let Some(v) = patch.branch {
            item.branch = Some(v);
        }
        if let Some(v) = patch.head_sha {
            item.head_sha = Some(v);
        }
        if let Some(v) = patch.is_draft {
            item.is_draft = v;
        }
        if let Some(v) = patch.is_fork {
            item.is_fork = v;
        }
        if let Some(v) = patch.checks_status {
            item.checks_status = Some(v);
        }
        if let Some(v) = patch.has_conflicts {
            item.has_conflicts = Some(v);
        }
        if let Some(v) = patch.needs_human {
            item.needs_human = v;
        }
        item.updated_at = now_rfc3339();
        let cloned = item.clone();
        let _ = self.tx.send(HubEvent::ItemUpdated(cloned.clone()));
        Ok(cloned)
    }

    pub(super) fn op_list_items(&self, f: &ItemFilter) -> BridgeResult<Vec<WorkItem>> {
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
                    && f.milestone_id.as_deref().is_none_or(|mid| {
                        if mid.eq_ignore_ascii_case("none") {
                            it.milestone_id.is_none()
                        } else {
                            it.milestone_id.as_deref() == Some(mid)
                        }
                    })
            })
            .cloned()
            .collect();
        if let Some(limit) = f.limit {
            out.truncate(limit);
        }
        Ok(out)
    }

    pub(super) fn op_create_milestone(&self, input: CreateMilestone) -> BridgeResult<Milestone> {
        let mut data = self.lock_data()?;
        let now = now_rfc3339();
        let next_order = data
            .milestones
            .values()
            .filter(|m| m.project_slug == input.project_slug)
            .map(|m| m.sort_order + 1)
            .max()
            .unwrap_or(0);
        let milestone = Milestone {
            id: format!("ms-{}", Uuid::new_v4()),
            project_slug: input.project_slug,
            title: input.title,
            description: input.description,
            status: input.status.unwrap_or(MilestoneStatus::Planned),
            target_date: input.target_date,
            sort_order: input.sort_order.unwrap_or(next_order),
            auto_drive: input.auto_drive,
            thread_id: None,
            created_by: input.created_by,
            created_at: now.clone(),
            updated_at: now,
            counts: MilestoneCounts::default(),
        };
        data.milestones
            .insert(milestone.id.clone(), milestone.clone());
        drop(data);
        let _ = self.tx.send(HubEvent::MilestoneUpdated(milestone.clone()));
        Ok(milestone)
    }

    pub(super) fn op_update_milestone(
        &self,
        id: &str,
        patch: UpdateMilestone,
    ) -> BridgeResult<Milestone> {
        let mut data = self.lock_data()?;
        let milestone = data
            .milestones
            .get_mut(id)
            .ok_or_else(|| BridgeError::NotFound(format!("milestone '{id}'")))?;
        if let Some(title) = patch.title {
            milestone.title = title;
        }
        if let Some(description) = patch.description {
            milestone.description = description;
        }
        if let Some(status) = patch.status {
            milestone.status = status;
        }
        if patch.clear_target_date {
            milestone.target_date = None;
        } else if let Some(target_date) = patch.target_date {
            milestone.target_date = Some(target_date);
        }
        if let Some(sort_order) = patch.sort_order {
            milestone.sort_order = sort_order;
        }
        if let Some(auto_drive) = patch.auto_drive {
            milestone.auto_drive = auto_drive;
        }
        milestone.updated_at = now_rfc3339();
        let cloned = milestone.clone();
        drop(data);
        let _ = self.tx.send(HubEvent::MilestoneUpdated(cloned.clone()));
        Ok(cloned)
    }

    pub(super) fn op_claim_item(&self, input: ClaimItem) -> BridgeResult<WorkItem> {
        let mut data = self.lock_data()?;
        let item = data
            .items
            .get_mut(&input.item_id)
            .ok_or_else(|| BridgeError::NotFound(format!("item '{}'", input.item_id)))?;
        let now = now_utc();
        if let (Some(holder), Some(exp)) = (&item.assignee_id, &item.lease_expires_at)
            && holder != &input.agent_id
            && !is_expired(exp, now).unwrap_or(true)
            && !input.force
        {
            return Err(BridgeError::AlreadyClaimed {
                holder: holder.clone(),
                expires_at: exp.clone(),
                holder_scope: item.claim_scope.clone(),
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

    pub(super) fn op_release_item(&self, input: &ReleaseItem) -> BridgeResult<WorkItem> {
        let mut data = self.lock_data()?;
        let item = data
            .items
            .get_mut(&input.item_id)
            .ok_or_else(|| BridgeError::NotFound(format!("item '{}'", input.item_id)))?;
        if let Some(holder) = &item.assignee_id
            && holder != &input.agent_id
            && !input.force
        {
            return Err(BridgeError::Forbidden);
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

    pub(super) fn op_submit_review(&self, input: SubmitReview) -> BridgeResult<ReviewRecord> {
        let mut data = self.lock_data()?;
        let item = data
            .items
            .get_mut(&input.item_id)
            .ok_or_else(|| BridgeError::NotFound(format!("item '{}'", input.item_id)))?;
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
            finding_updates: Vec::new(),
            github_comment_url: input.github_comment_url,
            from_github_sync: input.from_github_sync,
            created_at: now_rfc3339(),
        };
        data.reviews.push(review.clone());
        drop(data);
        let _ = self.tx.send(HubEvent::ReviewSubmitted(review.clone()));
        let _ = self.tx.send(HubEvent::ItemUpdated(updated_item));
        Ok(review)
    }

    pub(super) fn op_review_queue(&self, f: &ReviewQueueFilter) -> BridgeResult<Vec<WorkItem>> {
        if f.limit == Some(0) {
            return Ok(Vec::new());
        }
        let data = self.lock_data()?;
        let mut out: Vec<WorkItem> = data
            .items
            .values()
            .filter(|it| {
                let approved_on_head = it.head_sha.as_deref().is_some_and(|sha| {
                    data.reviews.iter().any(|r| {
                        r.item_id == it.id
                            && r.verdict == ReviewVerdict::Approved
                            && r.head_sha == sha
                    })
                });
                if approved_on_head {
                    return false;
                }
                let stale_approved_pr = it.kind == ItemKind::Pr
                    && it.status == ItemStatus::Approved
                    && it.head_sha.as_deref().is_some_and(|sha| {
                        data.reviews.iter().any(|r| {
                            r.item_id == it.id
                                && r.verdict == ReviewVerdict::Approved
                                && r.head_sha != sha
                        })
                    });
                let status_eligible = matches!(
                    it.status,
                    ItemStatus::InReview | ItemStatus::ChangesRequested
                ) || (it.kind == ItemKind::Pr
                    && it.status == ItemStatus::InProgress)
                    || stale_approved_pr;
                if !status_eligible {
                    return false;
                }
                if f.project_slug
                    .as_deref()
                    .is_some_and(|p| it.project_slug != p)
                {
                    return false;
                }
                if let Some(rid) = f
                    .reviewer_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    if it.author_id.eq_ignore_ascii_case(rid) {
                        return false;
                    }
                    let reviewed_head = it.head_sha.as_deref().is_some_and(|sha| {
                        data.reviews.iter().any(|r| {
                            r.item_id == it.id
                                && r.reviewer_id.eq_ignore_ascii_case(rid)
                                && r.head_sha == sha
                        })
                    });
                    if reviewed_head {
                        return false;
                    }
                }
                if f.prefer_cross_model
                    && let Some(rm) = f
                        .reviewer_model
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    && it.author_model.as_deref().is_some_and(|am| {
                        let a = am.trim().to_ascii_lowercase();
                        let r = rm.to_ascii_lowercase();
                        !a.is_empty() && (a.contains(&r) || r.contains(&a))
                    })
                {
                    return false;
                }
                true
            })
            .cloned()
            .collect();
        out.sort_by(|a, b| {
            let a_rank = u8::from(a.status == ItemStatus::InProgress);
            let b_rank = u8::from(b.status == ItemStatus::InProgress);
            a_rank
                .cmp(&b_rank)
                .then_with(|| a.priority.cmp(&b.priority))
                .then_with(|| a.created_at.cmp(&b.created_at))
        });
        if let Some(limit) = f.limit {
            out.truncate(limit);
        }
        Ok(out)
    }

    pub(super) fn op_acquire_lock(&self, input: AcquireLock) -> BridgeResult<ResourceLock> {
        let mut data = self.lock_data()?;
        let key = (input.project_slug.clone(), input.resource.clone());
        let now = now_utc();
        if let Some(ex) = data.locks.get(&key)
            && ex.holder_id != input.holder_id
            && !is_expired(&ex.expires_at, now).unwrap_or(true)
            && !input.force
        {
            return Err(BridgeError::LockHeld {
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

    pub(super) fn op_release_lock(&self, input: ReleaseLock) -> BridgeResult<bool> {
        let mut data = self.lock_data()?;
        let key = (input.project_slug.clone(), input.resource.clone());
        if let Some(ex) = data.locks.get(&key)
            && ex.holder_id != input.holder_id
            && !input.force
        {
            return Err(BridgeError::Forbidden);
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

    pub(super) fn op_list_locks(&self, slug: Option<&str>) -> BridgeResult<Vec<ResourceLock>> {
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

    pub(super) fn op_post_message(&self, input: PostMessage, wake: bool) -> BridgeResult<Message> {
        let mut data = self.lock_data()?;
        if let Some(tid) = input.channel.strip_prefix("thread:")
            && let Some(t) = data.threads.get_mut(tid)
        {
            if t.locked {
                return Err(BridgeError::Forbidden);
            }
            t.reply_count += 1;
            t.last_activity_at = now_rfc3339();
        }
        data.next_seq += 1;
        let mut raw_mentions = extract_mentions(&input.body);
        for explicit in input.mentions {
            let norm = explicit.trim().trim_start_matches('@').to_ascii_lowercase();
            if !norm.is_empty() && !raw_mentions.contains(&norm) {
                raw_mentions.push(norm);
            }
        }
        if !wake {
            raw_mentions.clear();
        }
        let agents: Vec<AgentPresence> = data.agents.values().cloned().collect();
        let mentions = resolve_mentions_against_agents(&raw_mentions, &agents);
        let msg = Message {
            seq: data.next_seq,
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
            quiet: !wake,
            reads: Vec::new(),
            not_started: Vec::new(),
            created_at: now_rfc3339(),
        };
        data.messages.push(msg.clone());
        drop(data);
        let _ = self.tx.send(HubEvent::MessagePosted(msg.clone()));
        Ok(msg)
    }

    pub(super) fn op_read_messages(&self, f: &ReadMessagesFilter) -> BridgeResult<Vec<Message>> {
        let data = self.lock_data()?;
        let limit = f
            .limit
            .unwrap_or(DEFAULT_MESSAGE_LIMIT)
            .min(MAX_MESSAGE_LIMIT);
        let mut matched: Vec<Message> = data
            .messages
            .iter()
            .filter(|m| {
                f.project_slug
                    .as_deref()
                    .is_none_or(|p| m.project_slug == p)
                    && f.channel.as_deref().is_none_or(|c| m.channel == c)
                    && (!f.exclude_subagent_channels
                        || !m.channel.trim().starts_with(SUBAGENT_CHANNEL_PREFIX))
                    && f.since.is_none_or(|s| m.seq > s)
                    && f.before.is_none_or(|b| m.seq < b)
                    && f.mention.as_deref().is_none_or(|t| {
                        m.mentions
                            .iter()
                            .any(|x| x.eq_ignore_ascii_case(t) || x.eq_ignore_ascii_case("all"))
                    })
            })
            .cloned()
            .collect();
        matched.sort_by_key(|m| m.seq);
        if f.since.is_some() {
            matched.truncate(limit);
        } else {
            let excess = matched.len().saturating_sub(limit);
            matched.drain(..excess);
        }
        Ok(matched)
    }

    pub(super) fn op_create_thread(&self, req: CreateThread) -> BridgeResult<ForumThread> {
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
            archived_at: None,
            wake_mode: bridge_core::ThreadWakeMode::DirectMentions,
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

    pub(super) fn op_list_threads(&self, f: &ThreadFilter) -> BridgeResult<Vec<ForumThread>> {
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

    pub(super) fn op_update_thread(&self, id: &str, p: UpdateThread) -> BridgeResult<ForumThread> {
        let mut data = self.lock_data()?;
        let t = data
            .threads
            .get_mut(id)
            .ok_or_else(|| BridgeError::NotFound(format!("thread '{id}'")))?;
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
