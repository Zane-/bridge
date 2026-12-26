//! [`SqliteStore`] implementation of [`collab_core::CollabStore`].

use std::fmt;
use std::path::Path;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use collab_core::{
    AcquireLock, AgentPresence, ClaimItem, CollabError, CollabResult, CollabStore, CreateItem,
    CreateThread, CreateToken, CreatedToken, ForumThread, HubEvent, ItemFilter, Message,
    MessageSource, PostMessage, Project, ReadMessagesFilter, RegisterAgent, ReleaseItem,
    ReleaseLock, ResourceLock, ReviewQueueFilter, ReviewRecord, SubmitReview, ThreadFilter,
    TokenRecord, UpdateItem, UpdateThread, UpsertProject, WorkItem,
};
use rusqlite::Connection;
use tokio::sync::broadcast;
use tracing::debug;

use crate::helpers::{map_sqlite_err, storage_err};
use crate::{items, locks, messages, projects, reviews, schema, threads, tokens};

/// Broadcast channel capacity for live [`HubEvent`] notifications.
pub const EVENT_CHANNEL_CAPACITY: usize = 1_024;

/// `SQLite`-backed [`CollabStore`] with WAL concurrency and in-process [`HubEvent`] broadcasting.
#[derive(Clone)]
pub struct SqliteStore {
    conn: Arc<Mutex<Connection>>,
    events: broadcast::Sender<HubEvent>,
}

impl fmt::Debug for SqliteStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SqliteStore")
            .field("event_receivers", &self.events.receiver_count())
            .finish_non_exhaustive()
    }
}

impl SqliteStore {
    /// Opens or creates a `SQLite` database at `path` and applies idempotent schema migrations.
    ///
    /// # Errors
    /// Returns [`CollabError::Storage`] if parent directories cannot be created, `SQLite` fails
    /// to open the database, or schema initialization fails.
    pub fn open(path: impl AsRef<Path>) -> CollabResult<Self> {
        let path = path.as_ref();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .map_err(|err| storage_err("create database parent directory", err))?;
        }
        let conn = Connection::open(path)
            .map_err(|err| map_sqlite_err(&format!("open sqlite db '{}'", path.display()), &err))?;
        debug!(path = %path.display(), "opened sqlite collab store");
        Self::from_connection(conn)
    }

    /// Opens an isolated in-memory `SQLite` database for fast hermetic tests.
    ///
    /// # Errors
    /// Returns [`CollabError::Storage`] if `SQLite` initialization fails.
    pub fn open_in_memory() -> CollabResult<Self> {
        let conn = Connection::open_in_memory()
            .map_err(|err| map_sqlite_err("open in-memory sqlite db", &err))?;
        debug!("opened in-memory sqlite collab store");
        Self::from_connection(conn)
    }

    fn from_connection(conn: Connection) -> CollabResult<Self> {
        schema::init_schema(&conn)?;
        let (events, _rx) = broadcast::channel(EVENT_CHANNEL_CAPACITY);
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            events,
        })
    }

    async fn with_conn<T, F>(&self, op: F) -> CollabResult<T>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> CollabResult<T> + Send + 'static,
    {
        let conn = Arc::clone(&self.conn);
        tokio::task::spawn_blocking(move || {
            let mut guard = conn.lock().map_err(|_| {
                CollabError::Storage("sqlite connection mutex poisoned".to_string())
            })?;
            op(&mut guard)
        })
        .await
        .map_err(|err| storage_err("blocking sqlite task join", err))?
    }

    fn emit(&self, event: HubEvent) {
        debug!(event = event.event_name(), "broadcasting hub event");
        let _ = self.events.send(event);
    }
}

#[async_trait]
impl CollabStore for SqliteStore {
    async fn upsert_project(&self, input: UpsertProject) -> CollabResult<Project> {
        self.with_conn(move |conn| projects::upsert_project(conn, input))
            .await
    }

    async fn list_projects(&self) -> CollabResult<Vec<Project>> {
        self.with_conn(|conn| projects::list_projects(conn)).await
    }

    async fn get_project(&self, slug: &str) -> CollabResult<Option<Project>> {
        let slug = slug.to_string();
        self.with_conn(move |conn| projects::get_project(conn, &slug))
            .await
    }

    async fn register_agent(&self, input: RegisterAgent) -> CollabResult<AgentPresence> {
        let agent = self
            .with_conn(move |conn| projects::register_agent(conn, input))
            .await?;
        self.emit(HubEvent::AgentUpdated(agent.clone()));
        Ok(agent)
    }

    async fn list_agents(&self) -> CollabResult<Vec<AgentPresence>> {
        self.with_conn(|conn| projects::list_agents(conn)).await
    }

    async fn create_item(&self, input: CreateItem) -> CollabResult<WorkItem> {
        let item = self
            .with_conn(move |conn| items::create_item(conn, input))
            .await?;
        self.emit(HubEvent::ItemUpdated(item.clone()));
        Ok(item)
    }

    async fn update_item(&self, item_id: &str, patch: UpdateItem) -> CollabResult<WorkItem> {
        let item_id = item_id.to_string();
        let item = self
            .with_conn(move |conn| items::update_item(conn, &item_id, patch))
            .await?;
        self.emit(HubEvent::ItemUpdated(item.clone()));
        Ok(item)
    }

    async fn get_item(&self, item_id: &str) -> CollabResult<Option<WorkItem>> {
        let item_id = item_id.to_string();
        self.with_conn(move |conn| items::get_item(conn, &item_id))
            .await
    }

    async fn find_item_by_pr(
        &self,
        project_slug: &str,
        pr_number: u64,
    ) -> CollabResult<Option<WorkItem>> {
        let project_slug = project_slug.to_string();
        self.with_conn(move |conn| items::find_item_by_pr(conn, &project_slug, pr_number))
            .await
    }

    async fn list_items(&self, filter: ItemFilter) -> CollabResult<Vec<WorkItem>> {
        self.with_conn(move |conn| items::list_items(conn, &filter))
            .await
    }

    async fn claim_item(&self, input: ClaimItem) -> CollabResult<WorkItem> {
        let item = self
            .with_conn(move |conn| items::claim_item(conn, input))
            .await?;
        self.emit(HubEvent::ItemUpdated(item.clone()));
        Ok(item)
    }

    async fn release_item(&self, input: ReleaseItem) -> CollabResult<WorkItem> {
        let item = self
            .with_conn(move |conn| items::release_item(conn, &input))
            .await?;
        self.emit(HubEvent::ItemUpdated(item.clone()));
        Ok(item)
    }

    async fn submit_review(&self, input: SubmitReview) -> CollabResult<ReviewRecord> {
        let (review, updated_item) = self
            .with_conn(move |conn| reviews::submit_review(conn, input))
            .await?;
        self.emit(HubEvent::ReviewSubmitted(review.clone()));
        self.emit(HubEvent::ItemUpdated(updated_item));
        Ok(review)
    }

    async fn list_reviews(&self, item_id: &str) -> CollabResult<Vec<ReviewRecord>> {
        let item_id = item_id.to_string();
        self.with_conn(move |conn| reviews::list_reviews(conn, &item_id))
            .await
    }

    async fn review_queue(&self, filter: ReviewQueueFilter) -> CollabResult<Vec<WorkItem>> {
        self.with_conn(move |conn| reviews::review_queue(conn, &filter))
            .await
    }

    async fn acquire_lock(&self, input: AcquireLock) -> CollabResult<ResourceLock> {
        let lock = self
            .with_conn(move |conn| locks::acquire_lock(conn, input))
            .await?;
        self.emit(HubEvent::LockChanged {
            project_slug: lock.project_slug.clone(),
            resource: lock.resource.clone(),
            lock: Some(lock.clone()),
        });
        Ok(lock)
    }

    async fn release_lock(&self, input: ReleaseLock) -> CollabResult<bool> {
        let project_slug = input.project_slug.trim().to_string();
        let resource = input.resource.trim().to_string();
        let removed = self
            .with_conn(move |conn| locks::release_lock(conn, &input))
            .await?;
        if removed {
            self.emit(HubEvent::LockChanged {
                project_slug,
                resource,
                lock: None,
            });
        }
        Ok(removed)
    }

    async fn list_locks(&self, project_slug: Option<&str>) -> CollabResult<Vec<ResourceLock>> {
        let project_slug = project_slug.map(ToString::to_string);
        self.with_conn(move |conn| locks::list_locks(conn, project_slug.as_deref()))
            .await
    }

    async fn post_message(&self, input: PostMessage) -> CollabResult<Message> {
        let outcome = self
            .with_conn(move |conn| messages::post_message(conn, input))
            .await?;
        if outcome.is_new {
            self.emit(HubEvent::MessagePosted(outcome.message.clone()));
            if let Some(updated_thread) = outcome.updated_thread {
                self.emit(HubEvent::ThreadUpdated(updated_thread));
            }
        }
        Ok(outcome.message)
    }

    async fn read_messages(&self, filter: ReadMessagesFilter) -> CollabResult<Vec<Message>> {
        self.with_conn(move |conn| messages::read_messages(conn, &filter))
            .await
    }

    async fn latest_seq(&self) -> CollabResult<i64> {
        self.with_conn(|conn| messages::latest_seq(conn)).await
    }

    async fn message_exists_by_external_ref(
        &self,
        source: MessageSource,
        external_ref: &str,
    ) -> CollabResult<bool> {
        let external_ref = external_ref.to_string();
        self.with_conn(move |conn| {
            messages::message_exists_by_external_ref(conn, source, &external_ref)
        })
        .await
    }

    async fn create_thread(&self, req: CreateThread) -> CollabResult<ForumThread> {
        let thread = self
            .with_conn(move |conn| threads::create_thread(conn, req))
            .await?;
        self.emit(HubEvent::ThreadUpdated(thread.clone()));
        Ok(thread)
    }

    async fn get_thread(&self, thread_id: &str) -> CollabResult<ForumThread> {
        let thread_id = thread_id.to_string();
        self.with_conn(move |conn| threads::get_thread(conn, &thread_id))
            .await
    }

    async fn list_threads(&self, filter: ThreadFilter) -> CollabResult<Vec<ForumThread>> {
        self.with_conn(move |conn| threads::list_threads(conn, &filter))
            .await
    }

    async fn update_thread(
        &self,
        thread_id: &str,
        patch: UpdateThread,
    ) -> CollabResult<ForumThread> {
        let thread_id = thread_id.to_string();
        let thread = self
            .with_conn(move |conn| threads::update_thread(conn, &thread_id, patch))
            .await?;
        self.emit(HubEvent::ThreadUpdated(thread.clone()));
        Ok(thread)
    }

    async fn create_token(&self, input: CreateToken) -> CollabResult<CreatedToken> {
        self.with_conn(move |conn| tokens::create_token(conn, &input))
            .await
    }

    async fn authenticate_token(&self, plaintext: &str) -> CollabResult<Option<TokenRecord>> {
        let plaintext = plaintext.to_string();
        self.with_conn(move |conn| tokens::authenticate_token(conn, &plaintext))
            .await
    }

    async fn list_tokens(&self) -> CollabResult<Vec<TokenRecord>> {
        self.with_conn(|conn| tokens::list_tokens(conn)).await
    }

    async fn revoke_token(&self, token_id: &str) -> CollabResult<TokenRecord> {
        let token_id = token_id.to_string();
        self.with_conn(move |conn| tokens::revoke_token(conn, &token_id))
            .await
    }

    fn subscribe(&self) -> broadcast::Receiver<HubEvent> {
        self.events.subscribe()
    }
}
