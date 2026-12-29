//! Deterministic in-memory `BridgeStore` for hermetic `bridge-mcp` tests.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, MutexGuard};

use async_trait::async_trait;
use bridge_core::{
    AcquireLock, ActingSession, AgentPresence, BridgeError, BridgeResult, BridgeStore, ClaimItem,
    CreateItem, CreateThread, CreateToken, CreatedToken, ForumThread, HubEvent, ItemFilter,
    Message, MessageSource, PostMessage, Project, ReadMessagesFilter, RegisterAgent, ReleaseItem,
    ReleaseLock, ResourceLock, ReviewQueueFilter, ReviewRecord, SubmitReview, ThreadFilter,
    TokenRecord, UpdateItem, UpdateThread, UpsertProject, WorkItem, generate_token, now_rfc3339,
};
use tokio::sync::broadcast;
use uuid::Uuid;

#[derive(Default)]
pub(super) struct StoreData {
    pub projects: BTreeMap<String, Project>,
    pub agents: BTreeMap<String, AgentPresence>,
    pub items: BTreeMap<String, WorkItem>,
    pub reviews: Vec<ReviewRecord>,
    pub locks: BTreeMap<(String, String), ResourceLock>,
    pub messages: Vec<Message>,
    pub threads: BTreeMap<String, ForumThread>,
    pub tokens: BTreeMap<String, TokenRecord>,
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

    pub fn set_fail_touch_agent(&self, fail: bool) {
        if let Ok(mut data) = self.lock_data() {
            data.fail_touch_agent = fail;
        }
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

    async fn list_items(&self, f: ItemFilter) -> BridgeResult<Vec<WorkItem>> {
        self.op_list_items(&f)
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

    // The mock has no members, so nothing is ever delegated.
    async fn is_acting_for_others(&self, _session: ActingSession) -> BridgeResult<bool> {
        Ok(false)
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
        _project_slug: &str,
        _pr_number: u64,
        _head_branch: &str,
    ) -> BridgeResult<bool> {
        Ok(false)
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

    fn subscribe(&self) -> broadcast::Receiver<HubEvent> {
        self.tx.subscribe()
    }
}
