//! Deterministic in-memory `BridgeStore` for hermetic `bridge-mcp` tests.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, MutexGuard};

use async_trait::async_trait;
use bridge_core::{
    AcquireLock, ActingSession, AgentPresence, ApprovalRequest, BridgeError, BridgeResult,
    BridgeStore, ClaimItem, CreateItem, CreateMilestone, CreateSubagentTask, CreateThread,
    CreateToken, CreatedToken, DispatchControl, DispatchRouteFilter, DispatchRun,
    DispatchRunFilter, ForumThread, HubEvent, ItemFilter, Message, MessageSource, Milestone,
    PostMessage, Project, ProjectDispatchSettings, ReadMessagesFilter, RegisterAgent, ReleaseItem,
    ReleaseLock, ResourceLock, ReviewQueueFilter, ReviewRecord, RunEvent, SessionRoute, SteerMode,
    SubagentFilter, SubagentTask, SubmitReview, ThreadFilter, TokenRecord, UpdateItem,
    UpdateMilestone, UpdateSubagentTask, UpdateThread, UpsertProject, WorkItem, generate_token,
    now_rfc3339,
};
use tokio::sync::broadcast;
use uuid::Uuid;

#[derive(Default)]
pub(super) struct StoreData {
    pub projects: BTreeMap<String, Project>,
    pub agents: BTreeMap<String, AgentPresence>,
    pub items: BTreeMap<String, WorkItem>,
    pub milestones: BTreeMap<String, Milestone>,
    pub reviews: Vec<ReviewRecord>,
    pub locks: BTreeMap<(String, String), ResourceLock>,
    pub messages: Vec<Message>,
    pub threads: BTreeMap<String, ForumThread>,
    pub tokens: BTreeMap<String, TokenRecord>,
    pub runs: BTreeMap<String, DispatchRun>,
    pub run_events: BTreeMap<String, Vec<RunEvent>>,
    pub session_routes: Vec<SessionRoute>,
    pub dispatch_control: Option<DispatchControl>,
    pub subagents: BTreeMap<String, SubagentTask>,
    pub project_dispatch_settings: Vec<ProjectDispatchSettings>,
    pub observed_ci_projects: BTreeSet<String>,
    pub goal_holding_prs: BTreeMap<(String, u64), String>,
    pub delegated_prs: BTreeSet<(String, u64)>,
    pub acting_for_others: bool,
    pub recorded_pr_task_refs: Vec<(String, u64, Vec<String>)>,
    pub approvals: BTreeMap<String, ApprovalRequest>,
    pub next_seq: i64,
    pub touch_calls: Vec<String>,
    pub fail_touch_agent: bool,
}

pub struct MockStore {
    data: Mutex<StoreData>,
    pub(super) tx: broadcast::Sender<HubEvent>,
}

impl Default for MockStore {
    fn default() -> Self {
        Self::new()
    }
}

impl MockStore {
    #[must_use]
    pub fn new() -> Self {
        let (tx, _rx) = broadcast::channel(256);
        Self {
            data: Mutex::new(StoreData::default()),
            tx,
        }
    }

    pub(super) fn lock_data(&self) -> BridgeResult<MutexGuard<'_, StoreData>> {
        self.data
            .lock()
            .map_err(|err| BridgeError::Storage(err.to_string()))
    }

    pub fn set_agent_last_seen_at(&self, agent_id: &str, last_seen_at: &str) {
        if let Ok(mut data) = self.lock_data()
            && let Some(agent) = data
                .agents
                .values_mut()
                .find(|a| a.agent_id.eq_ignore_ascii_case(agent_id))
        {
            agent.last_seen_at = last_seen_at.to_string();
        }
    }

    pub fn touch_calls(&self) -> Vec<String> {
        self.lock_data()
            .map_or_default(|data| data.touch_calls.clone())
    }

    pub fn clear_touch_calls(&self) {
        if let Ok(mut data) = self.lock_data() {
            data.touch_calls.clear();
        }
    }

    #[allow(dead_code)]
    pub fn insert_approval(&self, card: ApprovalRequest) {
        if let Ok(mut data) = self.lock_data() {
            data.approvals.insert(card.id.clone(), card);
        }
    }

    pub fn set_fail_touch_agent(&self, fail: bool) {
        if let Ok(mut data) = self.lock_data() {
            data.fail_touch_agent = fail;
        }
    }

    pub fn set_project_auto_merge(&self, project_slug: &str, enabled: bool) {
        if let Ok(mut data) = self.lock_data() {
            if let Some(existing) = data
                .project_dispatch_settings
                .iter_mut()
                .find(|s| s.project_slug.eq_ignore_ascii_case(project_slug))
            {
                existing.auto_merge = Some(enabled);
            } else {
                data.project_dispatch_settings
                    .push(ProjectDispatchSettings {
                        project_slug: project_slug.to_string(),
                        auto_merge: Some(enabled),
                        ..ProjectDispatchSettings::default()
                    });
            }
        }
    }

    pub fn set_project_has_observed_ci_checks(&self, project_slug: &str, observed: bool) {
        if let Ok(mut data) = self.lock_data() {
            let key = project_slug.trim().to_ascii_lowercase();
            if observed {
                data.observed_ci_projects.insert(key);
            } else {
                data.observed_ci_projects.remove(&key);
            }
        }
    }

    pub fn set_goal_holding_pr(&self, project_slug: &str, pr_number: u64, goal_id: Option<&str>) {
        if let Ok(mut data) = self.lock_data() {
            let key = (project_slug.trim().to_ascii_lowercase(), pr_number);
            match goal_id {
                Some(id) => {
                    data.goal_holding_prs.insert(key, id.to_string());
                }
                None => {
                    data.goal_holding_prs.remove(&key);
                }
            }
        }
    }

    pub fn set_delegated_pr(&self, project_slug: &str, pr_number: u64, delegated: bool) {
        if let Ok(mut data) = self.lock_data() {
            let key = (project_slug.trim().to_ascii_lowercase(), pr_number);
            if delegated {
                data.delegated_prs.insert(key);
            } else {
                data.delegated_prs.remove(&key);
            }
        }
    }

    pub fn set_acting_for_others(&self, acting: bool) {
        if let Ok(mut data) = self.lock_data() {
            data.acting_for_others = acting;
        }
    }

    pub fn recorded_pr_task_refs(&self) -> Vec<(String, u64, Vec<String>)> {
        self.lock_data()
            .map_or_default(|data| data.recorded_pr_task_refs.clone())
    }
}

#[async_trait]
impl BridgeStore for MockStore {
    async fn upsert_project(&self, input: UpsertProject) -> BridgeResult<Project> {
        self.op_upsert_project(input)
    }

    async fn list_projects(&self) -> BridgeResult<Vec<Project>> {
        Ok(self.lock_data()?.projects.values().cloned().collect())
    }

    async fn get_project(&self, slug: &str) -> BridgeResult<Option<Project>> {
        Ok(self.lock_data()?.projects.get(slug).cloned())
    }

    async fn register_agent(&self, input: RegisterAgent) -> BridgeResult<AgentPresence> {
        self.op_register_agent(input)
    }

    async fn touch_agent(&self, agent_id: &str) -> BridgeResult<Option<AgentPresence>> {
        self.op_touch_agent(agent_id)
    }

    async fn get_agent(&self, agent_id: &str) -> BridgeResult<Option<AgentPresence>> {
        self.op_get_agent(agent_id)
    }

    async fn list_agents(&self) -> BridgeResult<Vec<AgentPresence>> {
        self.op_list_agents()
    }

    async fn create_item(&self, input: CreateItem) -> BridgeResult<WorkItem> {
        self.op_create_item(input)
    }

    async fn update_item(&self, item_id: &str, patch: UpdateItem) -> BridgeResult<WorkItem> {
        self.op_update_item(item_id, patch)
    }

    async fn get_item(&self, item_id: &str) -> BridgeResult<Option<WorkItem>> {
        Ok(self.lock_data()?.items.get(item_id).cloned())
    }

    async fn find_item_by_pr(&self, slug: &str, pr: u64) -> BridgeResult<Option<WorkItem>> {
        Ok(self
            .lock_data()?
            .items
            .values()
            .find(|it| it.project_slug == slug && it.pr_number == Some(pr))
            .cloned())
    }

    async fn project_has_observed_ci_checks(&self, project_slug: &str) -> BridgeResult<bool> {
        let key = project_slug.trim().to_ascii_lowercase();
        Ok(self.lock_data()?.observed_ci_projects.contains(&key))
    }

    async fn list_items(&self, f: ItemFilter) -> BridgeResult<Vec<WorkItem>> {
        self.op_list_items(&f)
    }

    async fn create_milestone(&self, input: CreateMilestone) -> BridgeResult<Milestone> {
        self.op_create_milestone(input)
    }

    async fn update_milestone(&self, id: &str, patch: UpdateMilestone) -> BridgeResult<Milestone> {
        self.op_update_milestone(id, patch)
    }

    async fn get_milestone(&self, id: &str) -> BridgeResult<Option<Milestone>> {
        Ok(self.lock_data()?.milestones.get(id).cloned())
    }

    async fn list_milestones(&self, project_slug: &str) -> BridgeResult<Vec<Milestone>> {
        let mut out: Vec<Milestone> = self
            .lock_data()?
            .milestones
            .values()
            .filter(|m| m.project_slug == project_slug)
            .cloned()
            .collect();
        out.sort_by_key(|m| m.sort_order);
        Ok(out)
    }

    async fn claim_item(&self, input: ClaimItem) -> BridgeResult<WorkItem> {
        self.op_claim_item(input)
    }

    async fn release_item(&self, input: ReleaseItem) -> BridgeResult<WorkItem> {
        self.op_release_item(&input)
    }

    async fn submit_review(&self, input: SubmitReview) -> BridgeResult<ReviewRecord> {
        self.op_submit_review(input)
    }

    async fn list_reviews(&self, item_id: &str) -> BridgeResult<Vec<ReviewRecord>> {
        Ok(self
            .lock_data()?
            .reviews
            .iter()
            .filter(|r| r.item_id == item_id)
            .cloned()
            .collect())
    }

    async fn is_acting_for_others(&self, _session: ActingSession) -> BridgeResult<bool> {
        Ok(self.lock_data()?.acting_for_others)
    }

    async fn session_projects(
        &self,
        _session: ActingSession,
    ) -> BridgeResult<Option<BTreeSet<String>>> {
        Ok(None)
    }

    async fn note_delegated_branch(
        &self,
        _project_slug: &str,
        _branch: &str,
        _session: ActingSession,
    ) -> BridgeResult<()> {
        Ok(())
    }

    async fn note_delegated_review(
        &self,
        _item_id: &str,
        _head_sha: &str,
        _reviewer_id: &str,
        _session: ActingSession,
    ) -> BridgeResult<()> {
        Ok(())
    }

    async fn disqualified_approvers(
        &self,
        _item_id: &str,
        _head_sha: &str,
    ) -> BridgeResult<Vec<String>> {
        Ok(Vec::new())
    }

    async fn is_delegated_pr(
        &self,
        project_slug: &str,
        pr_number: u64,
        _head_branch: &str,
    ) -> BridgeResult<bool> {
        let key = (project_slug.trim().to_ascii_lowercase(), pr_number);
        Ok(self.lock_data()?.delegated_prs.contains(&key))
    }

    async fn list_project_dispatch_settings(&self) -> BridgeResult<Vec<ProjectDispatchSettings>> {
        Ok(self.lock_data()?.project_dispatch_settings.clone())
    }

    async fn record_pr_task_refs(
        &self,
        project_slug: &str,
        pr_number: u64,
        item_refs: &[String],
    ) -> BridgeResult<()> {
        self.lock_data()?.recorded_pr_task_refs.push((
            project_slug.to_string(),
            pr_number,
            item_refs.to_vec(),
        ));
        Ok(())
    }

    async fn goal_holding_pr(
        &self,
        project_slug: &str,
        pr_number: u64,
    ) -> BridgeResult<Option<String>> {
        let key = (project_slug.trim().to_ascii_lowercase(), pr_number);
        Ok(self.lock_data()?.goal_holding_prs.get(&key).cloned())
    }

    async fn review_queue(&self, f: ReviewQueueFilter) -> BridgeResult<Vec<WorkItem>> {
        self.op_review_queue(&f)
    }

    async fn acquire_lock(&self, input: AcquireLock) -> BridgeResult<ResourceLock> {
        self.op_acquire_lock(input)
    }

    async fn release_lock(&self, input: ReleaseLock) -> BridgeResult<bool> {
        self.op_release_lock(input)
    }

    async fn list_locks(&self, slug: Option<&str>) -> BridgeResult<Vec<ResourceLock>> {
        self.op_list_locks(slug)
    }

    async fn post_message(&self, input: PostMessage) -> BridgeResult<Message> {
        self.op_post_message(input, true)
    }

    async fn post_quiet_message(
        &self,
        input: PostMessage,
        _run_id: Option<&str>,
    ) -> BridgeResult<Message> {
        self.op_post_message(input, false)
    }

    async fn read_messages(&self, f: ReadMessagesFilter) -> BridgeResult<Vec<Message>> {
        self.op_read_messages(&f)
    }

    async fn latest_seq(&self) -> BridgeResult<i64> {
        Ok(self.lock_data()?.next_seq)
    }

    async fn message_exists_by_external_ref(
        &self,
        source: MessageSource,
        external_ref: &str,
    ) -> BridgeResult<bool> {
        Ok(self
            .lock_data()?
            .messages
            .iter()
            .any(|m| m.source == source && m.external_ref.as_deref() == Some(external_ref)))
    }

    async fn create_thread(&self, req: CreateThread) -> BridgeResult<ForumThread> {
        self.op_create_thread(req)
    }

    async fn get_thread(&self, thread_id: &str) -> BridgeResult<ForumThread> {
        self.lock_data()?
            .threads
            .get(thread_id)
            .cloned()
            .ok_or_else(|| BridgeError::NotFound(format!("thread '{thread_id}'")))
    }

    async fn list_threads(&self, f: ThreadFilter) -> BridgeResult<Vec<ForumThread>> {
        self.op_list_threads(&f)
    }

    async fn update_thread(&self, id: &str, p: UpdateThread) -> BridgeResult<ForumThread> {
        self.op_update_thread(id, p)
    }

    async fn create_token(&self, input: CreateToken) -> BridgeResult<CreatedToken> {
        let (plaintext, prefix, _) = generate_token();
        let record = TokenRecord {
            id: format!("tok-{}", Uuid::new_v4()),
            name: input.name,
            agent_id: input.agent_id,
            role: input.role,
            token_prefix: prefix,
            created_at: now_rfc3339(),
            revoked_at: None,
            model: input.model.clone(),
            member_id: None,
        };
        self.lock_data()?
            .tokens
            .insert(record.id.clone(), record.clone());
        Ok(CreatedToken { record, plaintext })
    }

    async fn authenticate_token(&self, _plaintext: &str) -> BridgeResult<Option<TokenRecord>> {
        Ok(None)
    }

    async fn list_tokens(&self) -> BridgeResult<Vec<TokenRecord>> {
        Ok(self.lock_data()?.tokens.values().cloned().collect())
    }

    async fn revoke_token(&self, id: &str) -> BridgeResult<TokenRecord> {
        let mut data = self.lock_data()?;
        let tok = data
            .tokens
            .get_mut(id)
            .ok_or_else(|| BridgeError::NotFound(format!("token '{id}'")))?;
        tok.revoked_at = Some(now_rfc3339());
        Ok(tok.clone())
    }

    async fn get_dispatch_control(&self) -> BridgeResult<DispatchControl> {
        self.op_get_dispatch_control()
    }

    async fn set_dispatch_paused(
        &self,
        paused: bool,
        updated_by: &str,
    ) -> BridgeResult<DispatchControl> {
        self.op_set_dispatch_paused(paused, updated_by)
    }

    async fn list_session_routes(
        &self,
        filter: DispatchRouteFilter,
    ) -> BridgeResult<Vec<SessionRoute>> {
        self.op_list_session_routes(&filter)
    }

    async fn get_session_route(&self, route_id: &str) -> BridgeResult<Option<SessionRoute>> {
        let id = route_id.trim();
        Ok(self
            .lock_data()?
            .session_routes
            .iter()
            .find(|r| r.id == id)
            .cloned())
    }

    async fn get_dispatch_run(&self, run_id: &str) -> BridgeResult<Option<DispatchRun>> {
        Ok(self.lock_data()?.runs.get(run_id.trim()).cloned())
    }

    async fn query_dispatch_runs(
        &self,
        filter: DispatchRunFilter,
    ) -> BridgeResult<Vec<DispatchRun>> {
        self.op_query_dispatch_runs(&filter)
    }

    async fn list_run_events(
        &self,
        run_id: &str,
        after_seq: i64,
        limit: usize,
    ) -> BridgeResult<(Vec<RunEvent>, bool)> {
        self.op_list_run_events(run_id, after_seq, limit)
    }

    async fn list_run_events_tail(
        &self,
        run_id: &str,
        limit: usize,
    ) -> BridgeResult<(Vec<RunEvent>, bool)> {
        self.op_list_run_events_tail(run_id, limit)
    }

    async fn request_run_cancel(
        &self,
        run_id: &str,
        requested_by: &str,
    ) -> BridgeResult<DispatchRun> {
        self.op_request_run_cancel(run_id, requested_by)
    }

    async fn record_run_steer(
        &self,
        run_id: &str,
        author_id: &str,
        text: &str,
        mode: SteerMode,
    ) -> BridgeResult<(DispatchRun, Vec<RunEvent>)> {
        self.op_record_run_steer(run_id, author_id, text, mode)
    }

    async fn create_subagent(&self, input: CreateSubagentTask) -> BridgeResult<SubagentTask> {
        self.op_create_subagent(input)
    }

    async fn get_subagent(&self, id: &str) -> BridgeResult<Option<SubagentTask>> {
        Ok(self.lock_data()?.subagents.get(id.trim()).cloned())
    }

    async fn get_subagent_by_channel(&self, channel: &str) -> BridgeResult<Option<SubagentTask>> {
        let ch = channel.trim();
        Ok(self
            .lock_data()?
            .subagents
            .values()
            .find(|s| s.channel == ch)
            .cloned())
    }

    async fn list_subagents(&self, filter: SubagentFilter) -> BridgeResult<Vec<SubagentTask>> {
        self.op_list_subagents(&filter)
    }

    async fn update_subagent(
        &self,
        id: &str,
        patch: UpdateSubagentTask,
    ) -> BridgeResult<SubagentTask> {
        self.op_update_subagent(id, patch)
    }

    async fn cancel_subagent(
        &self,
        id: &str,
        cancelled_by: &str,
        reason: Option<&str>,
    ) -> BridgeResult<SubagentTask> {
        self.op_cancel_subagent(id, cancelled_by, reason)
    }

    async fn count_active_subagents_for_parent(
        &self,
        parent_run_id: Option<&str>,
        parent_agent_id: &str,
    ) -> BridgeResult<usize> {
        self.op_count_active_subagents_for_parent(parent_run_id, parent_agent_id)
    }

    async fn get_approval(&self, id: &str) -> BridgeResult<Option<ApprovalRequest>> {
        Ok(self.lock_data()?.approvals.get(id).cloned())
    }

    async fn consume_approval(&self, id: &str, actor_id: &str) -> BridgeResult<ApprovalRequest> {
        let mut data = self.lock_data()?;
        let card = data
            .approvals
            .get_mut(id)
            .ok_or_else(|| BridgeError::NotFound(format!("approval '{id}'")))?;
        if card.used_at.is_some() {
            return Err(BridgeError::Conflict(format!(
                "approval '{id}' was already used"
            )));
        }
        let now = now_rfc3339();
        card.used_at = Some(now.clone());
        card.used_by = Some(actor_id.to_string());
        card.updated_at = now;
        Ok(card.clone())
    }

    fn subscribe(&self) -> broadcast::Receiver<HubEvent> {
        self.tx.subscribe()
    }
}
