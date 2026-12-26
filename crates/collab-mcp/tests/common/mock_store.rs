//! Deterministic in-memory `CollabStore` for hermetic `collab-mcp` tests.

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard};

use async_trait::async_trait;
use collab_core::{
    AcquireLock, AgentPresence, ClaimItem, CollabError, CollabResult, CollabStore, CreateItem,
    CreateThread, CreateToken, CreatedToken, ForumThread, HubEvent, ItemFilter, Message,
    MessageSource, PostMessage, Project, ReadMessagesFilter, RegisterAgent, ReleaseItem,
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

    pub(super) fn lock_data(&self) -> CollabResult<MutexGuard<'_, StoreData>> {
        self.data
            .lock()
            .map_err(|err| CollabError::Storage(err.to_string()))
    }
}

#[async_trait]
impl CollabStore for MockStore {
    async fn upsert_project(&self, input: UpsertProject) -> CollabResult<Project> {
        self.op_upsert_project(input)
    }

    async fn list_projects(&self) -> CollabResult<Vec<Project>> {
        Ok(self.lock_data()?.projects.values().cloned().collect())
    }

    async fn get_project(&self, slug: &str) -> CollabResult<Option<Project>> {
        Ok(self.lock_data()?.projects.get(slug).cloned())
    }

    async fn register_agent(&self, input: RegisterAgent) -> CollabResult<AgentPresence> {
        self.op_register_agent(input)
    }

    async fn list_agents(&self) -> CollabResult<Vec<AgentPresence>> {
        Ok(self.lock_data()?.agents.values().cloned().collect())
    }

    async fn create_item(&self, input: CreateItem) -> CollabResult<WorkItem> {
        self.op_create_item(input)
    }

    async fn update_item(&self, item_id: &str, patch: UpdateItem) -> CollabResult<WorkItem> {
        self.op_update_item(item_id, patch)
    }

    async fn get_item(&self, item_id: &str) -> CollabResult<Option<WorkItem>> {
        Ok(self.lock_data()?.items.get(item_id).cloned())
    }

    async fn find_item_by_pr(&self, slug: &str, pr: u64) -> CollabResult<Option<WorkItem>> {
        Ok(self
            .lock_data()?
            .items
            .values()
            .find(|it| it.project_slug == slug && it.pr_number == Some(pr))
            .cloned())
    }

    async fn list_items(&self, f: ItemFilter) -> CollabResult<Vec<WorkItem>> {
        self.op_list_items(&f)
    }

    async fn claim_item(&self, input: ClaimItem) -> CollabResult<WorkItem> {
        self.op_claim_item(input)
    }

    async fn release_item(&self, input: ReleaseItem) -> CollabResult<WorkItem> {
        self.op_release_item(&input)
    }

    async fn submit_review(&self, input: SubmitReview) -> CollabResult<ReviewRecord> {
        self.op_submit_review(input)
    }

    async fn list_reviews(&self, item_id: &str) -> CollabResult<Vec<ReviewRecord>> {
        Ok(self
            .lock_data()?
            .reviews
            .iter()
            .filter(|r| r.item_id == item_id)
            .cloned()
            .collect())
    }

    async fn review_queue(&self, f: ReviewQueueFilter) -> CollabResult<Vec<WorkItem>> {
        self.op_review_queue(&f)
    }

    async fn acquire_lock(&self, input: AcquireLock) -> CollabResult<ResourceLock> {
        self.op_acquire_lock(input)
    }

    async fn release_lock(&self, input: ReleaseLock) -> CollabResult<bool> {
        self.op_release_lock(input)
    }

    async fn list_locks(&self, slug: Option<&str>) -> CollabResult<Vec<ResourceLock>> {
        self.op_list_locks(slug)
    }

    async fn post_message(&self, input: PostMessage) -> CollabResult<Message> {
        self.op_post_message(input)
    }

    async fn read_messages(&self, f: ReadMessagesFilter) -> CollabResult<Vec<Message>> {
        self.op_read_messages(&f)
    }

    async fn latest_seq(&self) -> CollabResult<i64> {
        Ok(self.lock_data()?.next_seq)
    }

    async fn message_exists_by_external_ref(
        &self,
        source: MessageSource,
        external_ref: &str,
    ) -> CollabResult<bool> {
        Ok(self
            .lock_data()?
            .messages
            .iter()
            .any(|m| m.source == source && m.external_ref.as_deref() == Some(external_ref)))
    }

    async fn create_thread(&self, req: CreateThread) -> CollabResult<ForumThread> {
        self.op_create_thread(req)
    }

    async fn get_thread(&self, thread_id: &str) -> CollabResult<ForumThread> {
        self.lock_data()?
            .threads
            .get(thread_id)
            .cloned()
            .ok_or_else(|| CollabError::NotFound(format!("thread '{thread_id}'")))
    }

    async fn list_threads(&self, f: ThreadFilter) -> CollabResult<Vec<ForumThread>> {
        self.op_list_threads(&f)
    }

    async fn update_thread(&self, id: &str, p: UpdateThread) -> CollabResult<ForumThread> {
        self.op_update_thread(id, p)
    }

    async fn create_token(&self, input: CreateToken) -> CollabResult<CreatedToken> {
        let (plaintext, prefix, _) = generate_token();
        let record = TokenRecord {
            id: format!("tok-{}", Uuid::new_v4()),
            name: input.name,
            agent_id: input.agent_id,
            role: input.role,
            token_prefix: prefix,
            created_at: now_rfc3339(),
            revoked_at: None,
        };
        self.lock_data()?
            .tokens
            .insert(record.id.clone(), record.clone());
        Ok(CreatedToken { record, plaintext })
    }

    async fn authenticate_token(&self, _plaintext: &str) -> CollabResult<Option<TokenRecord>> {
        Ok(None)
    }

    async fn list_tokens(&self) -> CollabResult<Vec<TokenRecord>> {
        Ok(self.lock_data()?.tokens.values().cloned().collect())
    }

    async fn revoke_token(&self, id: &str) -> CollabResult<TokenRecord> {
        let mut data = self.lock_data()?;
        let tok = data
            .tokens
            .get_mut(id)
            .ok_or_else(|| CollabError::NotFound(format!("token '{id}'")))?;
        tok.revoked_at = Some(now_rfc3339());
        Ok(tok.clone())
    }

    fn subscribe(&self) -> broadcast::Receiver<HubEvent> {
        self.tx.subscribe()
    }
}
