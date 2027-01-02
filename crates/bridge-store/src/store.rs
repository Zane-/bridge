//! [`SqliteStore`] implementation of [`bridge_core::BridgeStore`].

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use bridge_core::{
    AcquireLock, ActingSession, ActiveWaiter, AgentActivity, AgentDispatchSettings, AgentPresence,
    AgentRunStats, AgentVoice, ApplyTaskExport, ApprovalFilter, ApprovalKind, ApprovalRequest,
    AttachmentMeta, AttachmentStorageUsage, BridgeError, BridgeResult, BridgeStore, Call, CallLine,
    CallProposal, ChatSearchHit, ChatSearchQuery, ClaimDispatch, ClaimDispatchOutcome, ClaimItem,
    CloseHandout, CompleteDispatchRun, CreateApproval, CreateAttachment, CreateInvite, CreateItem,
    CreateMilestone, CreateSubagentTask, CreateThread, CreateToken, CreatedInvite, CreatedToken,
    DEFAULT_MAX_ATTACHMENT_STORAGE_BYTES, DEFAULT_TYPING_TTL_SECS, DEFAULT_WAITER_GRACE_SECS,
    DailyReport, DecideApproval, DelegationGrant, DispatchControl, DispatchRouteFilter,
    DispatchRun, DispatchRunFilter, ForumThread, HandOutTask, HeardLine, HubEvent, ItemFilter,
    MAX_TYPING_STATUS_LEN, MAX_TYPING_TTL_SECS, MaskCredentials, Member, MemberRole,
    MemberWorkGrant, Message, MessageReadEvent, MessageSource, Milestone, NewCallSummary,
    NewProposal, NotificationPreferences, Origin, ParticipantKind, PostMessage, Project,
    ProjectChannel, ProjectDispatchSettings, ProjectDispatchSettingsPatch, ProjectInvite,
    ProjectMembership, ProposalChange, PushDevice, ReadMessagesFilter, RedeemInvite,
    RedeemedInvite, RegisterAgent, RegisterPushDevice, ReleaseItem, ReleaseLock, ReleaseSeen,
    ReportNotStarted, ReportSettings, ResourceLock, ReviewQueueFilter, ReviewRecord, RunEvent,
    RunEventInput, SaveDailyReport, SessionRoute, SessionState, SetTyping, Speech, SpeechCommand,
    SpeechEngine, SpeechReport, SpeechStatus, SteerMode, StoredAttachment, StoredUserAvatar,
    SubagentFilter, SubagentTask, SubmitReview, TaskSyncReport, TaskSyncState, ThreadFilter,
    ThreadFollow, TokenRecord, TypingIndicator, UpdateDispatchRunWorkspace, UpdateFinding,
    UpdateItem, UpdateMilestone, UpdateNotificationPreferences, UpdateReportSettings,
    UpdateSubagentTask, UpdateThread, UpsertProject, UpsertUserProfile, UserProfile, VendorStatus,
    VoiceCatalog, VoiceSettings, VoiceSettingsPatch, WorkItem, WorkQueueAgentOptIn,
    WorkQueueHandout, WorkQueueShift, is_expired, is_typed_by_person, mask_agent_text, masked,
    now_rfc3339, now_utc, rfc3339_after_secs_from,
};
use rusqlite::Connection;
use tokio::sync::broadcast;
use tracing::{debug, warn};
use uuid::Uuid;

use crate::helpers::{map_sqlite_err, storage_err};
use crate::messages::{Mentions, Serving};
use crate::voice_health::VoiceHealth;
use crate::{
    agent_voices, approvals, attachments, autopilots, call_wrapup, calls, claim_guards,
    context_hooks, delegation, dispatch, files, findings, floor, flows, goal_checkins,
    goal_meetings, goals, invites, items, locks, members, memories, messages, milestones,
    not_started, notifications, origin, profiles, projects, proposals, releases, reports, reviews,
    routing, runs, schema, search, skills, subagents, task_sync, threads, tokens, transcript,
    verifications, voice_settings, work_queue,
};

/// Broadcast channel capacity for live [`HubEvent`] notifications.
pub const EVENT_CHANNEL_CAPACITY: usize = 1_024;

/// Maximum number of concurrent ephemeral typing indicators tracked in memory.
const MAX_ACTIVE_TYPING_INDICATORS: usize = 512;

/// Maximum number of concurrent interactive waiter registrations tracked in memory.
const MAX_ACTIVE_WAITERS: usize = 512;

type TypingKey = (String, String, String);

/// [`mask_agent_text`] for input that GitHub sync also writes. A person can start a sync, but the
/// text it brings in isn't theirs.
fn mask_unless_typed<T: MaskCredentials>(input: T, from_github: bool) -> T {
    if from_github {
        masked(input)
    } else {
        mask_agent_text(input)
    }
}

fn sanitize_typing_status(raw: Option<&str>) -> Option<String> {
    let cleaned: String = raw?
        .chars()
        .filter(|ch| !ch.is_control())
        .collect::<String>();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return None;
    }
    let truncated: String = trimmed.chars().take(MAX_TYPING_STATUS_LEN).collect();
    Some(truncated)
}

fn prune_expired_typing(map: &mut BTreeMap<TypingKey, TypingIndicator>) {
    let now = now_utc();
    map.retain(|_, ind| !is_expired(&ind.expires_at, now).unwrap_or(true));
}

fn prune_expired_waiters(map: &mut BTreeMap<String, ActiveWaiter>) {
    let now = now_utc();
    map.retain(|_, waiter| waiter.active || !is_expired(&waiter.grace_until, now).unwrap_or(true));
}

/// `SQLite`-backed [`BridgeStore`] with WAL concurrency and in-process [`HubEvent`] broadcasting.
#[derive(Clone)]
pub struct SqliteStore {
    conn: Arc<Mutex<Connection>>,
    events: broadcast::Sender<HubEvent>,
    captions: broadcast::Sender<CallLine>,
    speech: broadcast::Sender<SpeechCommand>,
    voice_health: Arc<Mutex<VoiceHealth>>,
    typing: Arc<Mutex<BTreeMap<TypingKey, TypingIndicator>>>,
    waiters: Arc<Mutex<BTreeMap<String, ActiveWaiter>>>,
    attachment_dir: Option<PathBuf>,
    max_attachment_storage_bytes: Arc<AtomicU64>,
}

/// One open worker events stream, counted until it is dropped.
struct WorkerStream(SqliteStore, Option<SpeechEngine>);

impl Drop for WorkerStream {
    fn drop(&mut self) {
        let changed = self.0.voice_health().worker_closed(self.1);
        if changed {
            self.0.publish_call_health();
        }
    }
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
    /// Returns [`BridgeError::Storage`] if parent directories cannot be created, `SQLite` fails
    /// to open the database, or schema initialization fails.
    pub fn open(path: impl AsRef<Path>) -> BridgeResult<Self> {
        let path = path.as_ref();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .map_err(|err| storage_err("create database parent directory", err))?;
        }
        let conn = Connection::open(path)
            .map_err(|err| map_sqlite_err(&format!("open sqlite db '{}'", path.display()), &err))?;
        let attachment_dir = match path.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => Some(parent.join("attachments")),
            _ => Some(PathBuf::from("attachments")),
        };
        debug!(path = %path.display(), "opened sqlite bridge store");
        Self::from_connection(conn, attachment_dir)
    }

    /// Opens an isolated in-memory `SQLite` database for fast hermetic tests.
    ///
    /// # Errors
    /// Returns [`BridgeError::Storage`] if `SQLite` initialization fails.
    pub fn open_in_memory() -> BridgeResult<Self> {
        let conn = Connection::open_in_memory()
            .map_err(|err| map_sqlite_err("open in-memory sqlite db", &err))?;
        debug!("opened in-memory sqlite bridge store");
        Self::from_connection(conn, None)
    }

    /// Configures the Hub-wide total attachment storage quota in bytes (default 50 GiB).
    pub fn set_max_attachment_storage_bytes(&self, limit_bytes: u64) {
        self.max_attachment_storage_bytes
            .store(limit_bytes, Ordering::Relaxed);
    }

    /// Returns the configured Hub-wide total attachment storage quota in bytes.
    #[must_use]
    pub fn max_attachment_storage_bytes(&self) -> u64 {
        self.max_attachment_storage_bytes.load(Ordering::Relaxed)
    }

    /// Records the repository that projects naming none are synced with, so that hub messages in
    /// them are treated as sharing it.
    ///
    /// # Errors
    /// Returns [`BridgeError::Storage`] if the write fails.
    pub async fn set_default_repo(&self, repo: Option<String>) -> BridgeResult<()> {
        self.with_conn(move |conn| schema::set_default_repo(conn, repo.as_deref()))
            .await
    }

    /// Persists a message, then runs the live side effects of a new one.
    async fn post_and_emit(
        &self,
        input: PostMessage,
        serving: Serving,
        mentions: Mentions,
    ) -> BridgeResult<Message> {
        // People post from the app. The dispatcher uses the same route and says so in `source`.
        let input = if input.source == MessageSource::Web {
            mask_agent_text(input)
        } else {
            masked(input)
        };
        let in_call = serving == Serving::Call;
        let outcome = self
            .with_conn(move |conn| messages::post_message(conn, input, &serving, mentions))
            .await?;
        if outcome.is_new {
            if let Some(tid) = outcome.message.channel.strip_prefix("thread:") {
                let tid = tid.to_string();
                let author = outcome.message.author_id.clone();
                let _ = self
                    .with_conn(move |conn| {
                        approvals::auto_follow_thread_if_unset(conn, &tid, &author)
                    })
                    .await;
            }
            self.clear_typing_for(
                &outcome.message.project_slug,
                &outcome.message.channel,
                &outcome.message.author_id,
            );
            self.emit(HubEvent::MessagePosted(outcome.message.clone()));
            if let Some(updated_thread) = outcome.updated_thread {
                self.emit(HubEvent::ThreadUpdated(updated_thread));
            }
            // What an agent posts from a call is not the reply of a run it is on.
            if outcome.message.source != MessageSource::System && !in_call {
                match self.link_run_reply(&outcome.message).await {
                    Ok(Some(run)) => self.emit(HubEvent::RunUpdated(run)),
                    Ok(None) => {}
                    Err(err) => debug!(error = %err, "failed to link run reply"),
                }
            }
        }
        Ok(outcome.message)
    }

    fn from_connection(conn: Connection, attachment_dir: Option<PathBuf>) -> BridgeResult<Self> {
        schema::init_schema(&conn)?;
        let (events, _rx) = broadcast::channel(EVENT_CHANNEL_CAPACITY);
        let (captions, _captions_rx) = broadcast::channel(EVENT_CHANNEL_CAPACITY);
        let (speech, _speech_rx) = broadcast::channel(EVENT_CHANNEL_CAPACITY);
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            events,
            captions,
            speech,
            voice_health: Arc::new(Mutex::new(VoiceHealth::default())),
            typing: Arc::new(Mutex::new(BTreeMap::new())),
            waiters: Arc::new(Mutex::new(BTreeMap::new())),
            attachment_dir,
            max_attachment_storage_bytes: Arc::new(AtomicU64::new(
                DEFAULT_MAX_ATTACHMENT_STORAGE_BYTES,
            )),
        })
    }

    fn clear_typing_for(&self, project_slug: &str, channel: &str, agent_id: &str) {
        let key = (
            project_slug.to_string(),
            channel.to_string(),
            agent_id.to_ascii_lowercase(),
        );
        let removed = if let Ok(mut guard) = self.typing.lock() {
            prune_expired_typing(&mut guard);
            guard.remove(&key)
        } else {
            None
        };
        if let Some(prev) = removed {
            self.emit(HubEvent::TypingUpdated {
                project_slug: prev.project_slug,
                channel: prev.channel,
                agent_id: prev.agent_id,
                typing: false,
                status: None,
                expires_at: None,
            });
        }
    }

    pub(crate) async fn with_conn<T, F>(&self, op: F) -> BridgeResult<T>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> BridgeResult<T> + Send + 'static,
    {
        let conn = Arc::clone(&self.conn);
        tokio::task::spawn_blocking(move || {
            let mut guard = conn.lock().map_err(|_| {
                BridgeError::Storage("sqlite connection mutex poisoned".to_string())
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

    fn voice_health(&self) -> MutexGuard<'_, VoiceHealth> {
        // Nothing is left half-written by a panic, so a poisoned lock is still good.
        self.voice_health
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// A call with what is working in it filled in.
    fn with_health(&self, mut call: Call) -> Call {
        self.voice_health().annotate(&mut call);
        call
    }

    /// Fills in a call's health and, after a change, sends the call. Run it while the database
    /// connection is held, so that an older state of a call is never sent after a newer one.
    fn show_call(&self, call: Call, changed: bool) -> Call {
        let call = self.with_health(call);
        if changed {
            self.emit(HubEvent::CallUpdated(call.clone()));
        }
        call
    }

    /// Sends every running call again, after what they all show has changed.
    fn publish_call_health(&self) {
        // No runtime means the hub is going away, and nobody is left to tell.
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let store = self.clone();
        runtime.spawn(async move {
            let this = store.clone();
            let sent = store
                .with_conn(move |conn| {
                    for call in calls::list_calls(conn, None, true, u32::MAX)? {
                        this.show_call(call, true);
                    }
                    Ok(())
                })
                .await;
            if let Err(error) = sent {
                warn!(%error, "could not send the health of running calls");
            }
        });
    }

    /// Broadcasts stored run events as SSE `run_event`s scoped to the run's project/scope.
    fn emit_run_events(&self, run: &DispatchRun, events: Vec<RunEvent>) {
        for event in events {
            self.emit(HubEvent::RunEvent {
                project_slug: run.project_slug.clone(),
                scope_key: run.scope_key.clone(),
                agent_id: run.agent_id.clone(),
                event,
            });
        }
    }

    /// Re-broadcasts the rollups of the given milestones (deduplicated, missing ids skipped) so
    /// Roadmap progress bars stay live when scheduled items change.
    async fn emit_milestone_rollups(&self, ids: impl IntoIterator<Item = Option<String>>) {
        let mut seen: Vec<String> = Vec::new();
        for id in ids.into_iter().flatten() {
            if seen.contains(&id) {
                continue;
            }
            seen.push(id.clone());
            let lookup = self
                .with_conn(move |conn| milestones::get_milestone(conn, &id))
                .await;
            if let Ok(Some(milestone)) = lookup {
                self.emit(HubEvent::MilestoneUpdated(milestone));
            }
        }
    }

    /// Broadcasts `[Unblocked]` wakeup messages committed alongside an item resolution.
    fn emit_wakeups(&self, wakeups: Vec<messages::PostedMessageOutcome>) {
        for outcome in wakeups {
            self.emit(HubEvent::MessagePosted(outcome.message));
        }
    }

    /// Resolves a Flow trigger or action block across layers
    /// (`builtin < __hub__ < project_db < draft`).
    ///
    /// # Errors
    /// Returns [`BridgeError::InvalidInput`] or [`BridgeError::Storage`] on validation or `SQLite`
    /// failure.
    pub async fn resolve_flow_block(
        &self,
        project_slug: &str,
        block_id: &str,
        draft_id: Option<&str>,
    ) -> BridgeResult<Option<bridge_core::FlowBlockDefinition>> {
        let slug = project_slug.to_string();
        let id = block_id.to_string();
        let draft = draft_id.map(ToString::to_string);
        self.with_conn(move |conn| {
            flows::resolve_flow_block_layered(conn, &slug, &id, draft.as_deref())
        })
        .await
    }

    /// Lists all Flow trigger and/or action blocks visible to `(project_slug, draft_id)` across
    /// all layers (`builtin < __hub__ < project_db < draft`).
    ///
    /// # Errors
    /// Returns [`BridgeError::InvalidInput`] or [`BridgeError::Storage`] on validation or `SQLite`
    /// failure.
    pub async fn list_layered_flow_blocks(
        &self,
        project_slug: &str,
        draft_id: Option<&str>,
        kind: Option<bridge_core::BlockKind>,
    ) -> BridgeResult<Vec<bridge_core::FlowBlockDefinition>> {
        let slug = project_slug.to_string();
        let draft = draft_id.map(ToString::to_string);
        self.with_conn(move |conn| {
            flows::list_layered_flow_blocks(conn, &slug, draft.as_deref(), kind)
        })
        .await
    }
}

#[async_trait]
impl BridgeStore for SqliteStore {
    async fn start_call(
        &self,
        project_slug: &str,
        title: &str,
        started_by: &str,
    ) -> BridgeResult<(Call, bool)> {
        let (slug, title, by) = (
            project_slug.to_string(),
            title.to_string(),
            started_by.to_string(),
        );
        let this = self.clone();
        self.with_conn(move |conn| {
            let (call, new) = calls::start_call(conn, &slug, &title, &by)?;
            Ok((this.show_call(call, new), new))
        })
        .await
    }

    async fn get_call(&self, id: &str) -> BridgeResult<Option<Call>> {
        let id = id.to_string();
        let call = self
            .with_conn(move |conn| calls::get_call(conn, &id))
            .await?;
        Ok(call.map(|call| self.with_health(call)))
    }

    async fn list_calls(
        &self,
        project_slug: Option<&str>,
        active_only: bool,
        limit: u32,
    ) -> BridgeResult<Vec<Call>> {
        let slug = project_slug.map(str::to_string);
        let calls = self
            .with_conn(move |conn| calls::list_calls(conn, slug.as_deref(), active_only, limit))
            .await?;
        Ok(calls
            .into_iter()
            .map(|call| self.with_health(call))
            .collect())
    }

    async fn join_call(&self, id: &str, handle: &str, kind: ParticipantKind) -> BridgeResult<Call> {
        let (id, handle) = (id.to_string(), handle.to_string());
        let this = self.clone();
        self.with_conn(move |conn| {
            let call = calls::join_call(conn, &id, &handle, kind)?;
            Ok(this.show_call(call, true))
        })
        .await
    }

    async fn set_call_agents_can_act(&self, id: &str, enabled: bool) -> BridgeResult<Call> {
        let id = id.to_string();
        let this = self.clone();
        self.with_conn(move |conn| {
            let call = calls::set_agents_can_act(conn, &id, enabled)?;
            Ok(this.show_call(call, true))
        })
        .await
    }

    async fn leave_call(
        &self,
        id: &str,
        handle: &str,
        kind: ParticipantKind,
    ) -> BridgeResult<Call> {
        let (id, handle) = (id.to_string(), handle.to_string());
        let (this, speech) = (self.clone(), self.speech.clone());
        self.with_conn(move |conn| {
            let (call, changed) = calls::leave_call(conn, &id, &handle, kind)?;
            // Sent while the connection is held, so a stop never overtakes its `speak`.
            if changed
                && kind == ParticipantKind::Agent
                && let Err(error) = transcript::stop_speeches(conn, &speech, &call.id, &handle)
            {
                warn!(%error, "could not stop an agent's speech");
            }
            Ok(this.show_call(call, changed))
        })
        .await
    }

    async fn end_call(&self, id: &str, ended_by: &str) -> BridgeResult<Call> {
        let (id, by) = (id.to_string(), ended_by.to_string());
        let this = self.clone();
        self.with_conn(move |conn| {
            let (call, changed) = calls::end_call(conn, &id, &by)?;
            Ok(this.show_call(call, changed))
        })
        .await
    }

    async fn heard_call_line(
        &self,
        call_id: &str,
        heard: HeardLine,
    ) -> BridgeResult<Option<CallLine>> {
        let (id, captions) = (call_id.to_string(), self.captions.clone());
        let this = self.clone();
        self.with_conn(move |conn| {
            let (line, call) = transcript::heard_line(conn, &captions, &this.speech, &id, &heard)?;
            if let Some(call) = call {
                this.show_call(call, true);
            }
            Ok(line)
        })
        .await
    }

    async fn request_speech(
        &self,
        call_id: &str,
        agent_id: &str,
        text: &str,
        request_id: Option<&str>,
    ) -> BridgeResult<Speech> {
        let (id, agent, text) = (call_id.to_string(), agent_id.to_string(), text.to_string());
        let request_id = request_id.map(ToString::to_string);
        let this = self.clone();
        self.with_conn(move |conn| {
            let speech = floor::say(
                conn,
                &this.speech,
                &id,
                &agent,
                &text,
                request_id.as_deref(),
            )?;
            this.show_call(calls::require_call(conn, &id)?, true);
            Ok(speech)
        })
        .await
    }

    async fn call_on_agent(&self, call_id: &str, agent_id: &str) -> BridgeResult<Call> {
        let (id, agent, this) = (call_id.to_string(), agent_id.to_string(), self.clone());
        self.with_conn(move |conn| {
            let (call, changed) = floor::call_on(conn, &this.speech, &id, &agent)?;
            Ok(this.show_call(call, changed))
        })
        .await
    }

    async fn dismiss_call_hand(&self, call_id: &str, agent_id: &str) -> BridgeResult<Call> {
        let (id, agent, this) = (call_id.to_string(), agent_id.to_string(), self.clone());
        self.with_conn(move |conn| {
            let (call, changed) = floor::dismiss(conn, &this.speech, &id, &agent)?;
            Ok(this.show_call(call, changed))
        })
        .await
    }

    async fn interrupt_call(&self, call_id: &str) -> BridgeResult<Call> {
        let (id, this) = (call_id.to_string(), self.clone());
        self.with_conn(move |conn| {
            let (call, changed) = floor::interrupt(conn, &this.speech, &id)?;
            Ok(this.show_call(call, changed))
        })
        .await
    }

    async fn submit_call_hand(
        &self,
        call_id: &str,
        agent_id: &str,
        reply: bridge_core::HandReply,
    ) -> BridgeResult<Call> {
        let (id, agent, this) = (call_id.to_string(), agent_id.to_string(), self.clone());
        self.with_conn(move |conn| {
            let (call, changed) = floor::submit(conn, &this.speech, &id, &agent, &reply)?;
            Ok(this.show_call(call, changed))
        })
        .await
    }

    async fn set_call_agent_names(
        &self,
        call_id: &str,
        agent_id: &str,
        names: Vec<String>,
    ) -> BridgeResult<()> {
        let (id, agent) = (call_id.to_string(), agent_id.to_string());
        self.with_conn(move |conn| floor::set_spoken_names(conn, &id, &agent, &names))
            .await
    }

    async fn tick_voice_floors(&self) -> BridgeResult<()> {
        let this = self.clone();
        self.with_conn(move |conn| {
            let router = this.voice_health().router().is_some();
            for call in calls::list_calls(conn, None, true, u32::MAX)? {
                let (changed, speech) = floor::age(conn, &call)?;
                floor::send(&this.speech, speech);
                if changed {
                    this.show_call(calls::require_call(conn, &call.id)?, true);
                }
                if router {
                    routing::ask(conn, &this.speech, &call.id)?;
                }
            }
            Ok(())
        })
        .await
    }

    async fn answer_call_route(
        &self,
        call_id: &str,
        route_id: &str,
        decision: bridge_core::RouteDecision,
    ) -> BridgeResult<Call> {
        let (id, route, this) = (call_id.to_string(), route_id.to_string(), self.clone());
        self.with_conn(move |conn| {
            let (call, changed) = routing::answer(conn, &id, &route, &decision)?;
            Ok(this.show_call(call, changed))
        })
        .await
    }

    fn set_voice_router(&self, label: Option<String>) {
        if self.voice_health().set_router(label) {
            self.publish_call_health();
        }
    }

    async fn report_speech(
        &self,
        call_id: &str,
        speech_id: &str,
        report: SpeechReport,
    ) -> BridgeResult<Option<CallLine>> {
        let (id, speech) = (call_id.to_string(), speech_id.to_string());
        let captions = self.captions.clone();
        let this = self.clone();
        self.with_conn(move |conn| {
            let (line, call) =
                transcript::report_speech(conn, &captions, &this.speech, &id, &speech, report)?;
            if let Some(call) = call {
                this.show_call(call, true);
            }
            Ok(line)
        })
        .await
    }

    async fn list_call_lines(
        &self,
        call_id: &str,
        after: i64,
        limit: u32,
    ) -> BridgeResult<Vec<CallLine>> {
        let id = call_id.to_string();
        self.with_conn(move |conn| transcript::list_call_lines(conn, &id, after, limit))
            .await
    }

    fn subscribe_captions(&self) -> broadcast::Receiver<CallLine> {
        self.captions.subscribe()
    }

    fn subscribe_speech(&self) -> broadcast::Receiver<SpeechCommand> {
        self.speech.subscribe()
    }

    async fn agent_voices(
        &self,
        catalog: VoiceCatalog,
        agents: Vec<String>,
    ) -> BridgeResult<Vec<AgentVoice>> {
        self.with_conn(move |conn| agent_voices::resolve(conn, &catalog, &agents))
            .await
    }

    async fn choose_agent_voice(&self, agent_id: &str, voice_id: Option<&str>) -> BridgeResult<()> {
        let (agent, voice) = (agent_id.to_string(), voice_id.map(str::to_string));
        self.with_conn(move |conn| agent_voices::choose(conn, &agent, voice.as_deref()))
            .await
    }

    fn connect_voice_worker(
        &self,
        engine: Option<SpeechEngine>,
    ) -> Box<dyn std::any::Any + Send + Sync> {
        if self.voice_health().worker_opened(engine) {
            self.publish_call_health();
        }
        Box::new(WorkerStream(self.clone(), engine))
    }

    async fn voice_settings(&self) -> BridgeResult<VoiceSettings> {
        self.with_conn(|conn| voice_settings::get(conn)).await
    }

    async fn update_voice_settings(
        &self,
        patch: VoiceSettingsPatch,
    ) -> BridgeResult<VoiceSettings> {
        let this = self.clone();
        self.with_conn(move |conn| {
            let settings = voice_settings::update(conn, &patch)?;
            // Running calls read the new setting at once, so their screens are told.
            if patch.agent_actions.is_some() {
                for call in calls::list_calls(conn, None, true, u32::MAX)? {
                    this.show_call(call, true);
                }
            }
            Ok(settings)
        })
        .await
    }

    fn voice_speech_status(&self) -> Option<SpeechStatus> {
        self.voice_health().speech_status()
    }

    async fn report_voice_status(&self, call_id: &str, status: VendorStatus) -> BridgeResult<()> {
        let (id, this) = (call_id.to_string(), self.clone());
        self.with_conn(move |conn| {
            let mut call = calls::require_active_call(conn, &id)?;
            // One lock for both, so the worker cannot go between taking the report and showing it.
            let changed = {
                let mut health = this.voice_health();
                let changed = health.report(&call.id, status);
                health.annotate(&mut call);
                changed
            };
            if changed {
                this.emit(HubEvent::CallUpdated(call));
            }
            Ok(())
        })
        .await
    }

    async fn record_worker_call_usage(
        &self,
        call_id: &str,
        usage: bridge_core::WorkerCallUsage,
    ) -> BridgeResult<Call> {
        let (id, this) = (call_id.to_string(), self.clone());
        self.with_conn(move |conn| {
            let (call, changed) = calls::record_worker_usage(conn, &id, &usage)?;
            Ok(this.show_call(call, changed))
        })
        .await
    }

    async fn record_agent_call_usage(
        &self,
        call_id: &str,
        agent_id: &str,
        usage: bridge_core::AgentCallUsage,
    ) -> BridgeResult<Call> {
        let (id, agent, this) = (call_id.to_string(), agent_id.to_string(), self.clone());
        self.with_conn(move |conn| {
            let (call, changed) = calls::record_agent_usage(conn, &id, &agent, &usage)?;
            Ok(this.show_call(call, changed))
        })
        .await
    }

    async fn set_call_agent_state(
        &self,
        call_id: &str,
        agent_id: &str,
        state: bridge_core::CallAgentState,
        detail: Option<&str>,
    ) -> BridgeResult<Call> {
        let (id, agent, this) = (call_id.to_string(), agent_id.to_string(), self.clone());
        let detail = detail.map(ToString::to_string);
        self.with_conn(move |conn| {
            let (call, changed) =
                calls::set_agent_state(conn, &id, &agent, state, detail.as_deref())?;
            Ok(this.show_call(call, changed))
        })
        .await
    }

    async fn add_call_proposal(
        &self,
        call_id: &str,
        proposal: NewProposal,
    ) -> BridgeResult<CallProposal> {
        let id = call_id.to_string();
        let proposal = self
            .with_conn(move |conn| proposals::add_proposal(conn, &id, &proposal))
            .await?;
        self.emit(HubEvent::ProposalUpdated(proposal.clone()));
        Ok(proposal)
    }

    async fn list_call_proposals(&self, call_id: &str) -> BridgeResult<Vec<CallProposal>> {
        let id = call_id.to_string();
        self.with_conn(move |conn| proposals::list_proposals(conn, &id))
            .await
    }

    async fn change_call_proposal(
        &self,
        call_id: &str,
        proposal_id: &str,
        version: i64,
        actor: &str,
        change: ProposalChange,
    ) -> BridgeResult<CallProposal> {
        let (call, id) = (call_id.to_string(), proposal_id.to_string());
        let actor = actor.to_string();
        let this = self.clone();
        let changed = self
            .with_conn(move |conn| {
                let outcome =
                    proposals::change_proposal(conn, &call, &id, version, &actor, change)?;
                if outcome.called {
                    this.show_call(calls::require_call(conn, &call)?, true);
                }
                Ok(outcome)
            })
            .await?;
        if changed.changed {
            self.emit(HubEvent::ProposalUpdated(changed.proposal.clone()));
        }
        if let Some(item) = changed.filed {
            self.emit(HubEvent::ItemUpdated(item));
        }
        Ok(changed.proposal)
    }

    async fn share_call_screenshot(
        &self,
        call_id: &str,
        handle: &str,
        attachment_id: &str,
        caption: &str,
    ) -> BridgeResult<CallLine> {
        let (id, handle) = (call_id.to_string(), handle.to_string());
        let (attachment, caption) = (attachment_id.to_string(), caption.to_string());
        let (captions, this) = (self.captions.clone(), self.clone());
        self.with_conn(move |conn| {
            let (line, call) = call_wrapup::share_screenshot(
                conn,
                &captions,
                &this.speech,
                &id,
                &handle,
                &attachment,
                &caption,
            )?;
            if let Some(call) = call {
                this.show_call(call, true);
            }
            Ok(line)
        })
        .await
    }

    async fn claim_call_summary(&self, call_id: &str, agent_id: &str) -> BridgeResult<Call> {
        let (id, agent) = (call_id.to_string(), agent_id.to_string());
        self.with_conn(move |conn| call_wrapup::claim_summary(conn, &id, &agent))
            .await
    }

    async fn save_call_summary(
        &self,
        call_id: &str,
        agent_id: &str,
        summary: NewCallSummary,
    ) -> BridgeResult<Call> {
        let (id, agent, this) = (call_id.to_string(), agent_id.to_string(), self.clone());
        self.with_conn(move |conn| {
            let (call, added) = call_wrapup::save_summary(conn, &id, &agent, &summary)?;
            for proposal in added {
                this.emit(HubEvent::ProposalUpdated(proposal));
            }
            Ok(this.show_call(call, true))
        })
        .await
    }

    async fn upsert_project(&self, input: UpsertProject) -> BridgeResult<Project> {
        let input = mask_agent_text(input);
        self.with_conn(move |conn| projects::upsert_project(conn, input))
            .await
    }

    async fn list_projects(&self) -> BridgeResult<Vec<Project>> {
        self.with_conn(|conn| projects::list_projects(conn)).await
    }

    async fn get_project(&self, slug: &str) -> BridgeResult<Option<Project>> {
        let slug = slug.to_string();
        self.with_conn(move |conn| projects::get_project(conn, &slug))
            .await
    }

    async fn get_project_icon(
        &self,
        slug: &str,
    ) -> BridgeResult<Option<bridge_core::StoredProjectIcon>> {
        let slug = slug.to_string();
        self.with_conn(move |conn| projects::get_project_icon(conn, &slug))
            .await
    }

    async fn set_project_icon(&self, slug: &str, icon: Option<Vec<u8>>) -> BridgeResult<Project> {
        let slug = slug.to_string();
        let project = self
            .with_conn(move |conn| projects::set_project_icon(conn, &slug, icon))
            .await?;
        let mut redacted = project.clone();
        redacted.discord_webhook_url = redacted
            .discord_webhook_url
            .as_deref()
            .map(bridge_core::redact_webhook_url);
        self.emit(HubEvent::ProjectUpdated(redacted));
        Ok(project)
    }

    async fn register_agent(&self, input: RegisterAgent) -> BridgeResult<AgentPresence> {
        let input = mask_agent_text(input);
        let agent = self
            .with_conn(move |conn| projects::register_agent(conn, input))
            .await?;
        self.emit(HubEvent::AgentUpdated(agent.clone()));
        Ok(agent)
    }

    async fn get_agent_avatar(
        &self,
        agent_id: &str,
    ) -> BridgeResult<Option<bridge_core::StoredAgentAvatar>> {
        let agent_id = agent_id.to_string();
        self.with_conn(move |conn| projects::get_agent_avatar(conn, &agent_id))
            .await
    }

    async fn set_agent_avatar(
        &self,
        agent_id: &str,
        avatar: Option<Vec<u8>>,
    ) -> BridgeResult<AgentPresence> {
        let agent_id = agent_id.to_string();
        let agent = self
            .with_conn(move |conn| projects::set_agent_avatar(conn, &agent_id, avatar))
            .await?;
        self.emit(HubEvent::AgentUpdated(agent.clone()));
        Ok(agent)
    }

    async fn touch_agent(&self, agent_id: &str) -> BridgeResult<Option<AgentPresence>> {
        let agent_id = agent_id.to_string();
        let outcome = self
            .with_conn(move |conn| projects::touch_agent(conn, &agent_id))
            .await?;
        let Some(outcome) = outcome else {
            return Ok(None);
        };
        if outcome.became_online {
            self.emit(HubEvent::AgentUpdated(outcome.presence.clone()));
        }
        Ok(Some(outcome.presence))
    }

    async fn get_agent(&self, agent_id: &str) -> BridgeResult<Option<AgentPresence>> {
        let agent_id = agent_id.to_string();
        self.with_conn(move |conn| projects::get_agent(conn, &agent_id))
            .await
    }

    async fn list_agents(&self) -> BridgeResult<Vec<AgentPresence>> {
        self.with_conn(|conn| projects::list_agents(conn)).await
    }

    async fn list_owner_agents(&self) -> BridgeResult<Vec<AgentPresence>> {
        self.with_conn(|conn| projects::list_owner_agents(conn))
            .await
    }

    async fn create_item(&self, input: CreateItem) -> BridgeResult<WorkItem> {
        let from_github = input.from_github_sync;
        let emit_checks = !input.from_github_sync || input.allow_checks_event;
        let input = mask_unless_typed(input, from_github);
        let item = self
            .with_conn(move |conn| items::create_item(conn, input))
            .await?;
        self.emit(HubEvent::ItemUpdated(item.clone()));
        if emit_checks
            && let (Some(pr_number), Some(head_sha), Some(new_status)) = (
                item.pr_number,
                item.head_sha
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty()),
                item.checks_status
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty()),
            )
        {
            self.emit(HubEvent::PrChecksChanged {
                project_slug: item.project_slug.clone(),
                item_id: item.id.clone(),
                pr_number,
                head_sha: head_sha.to_string(),
                previous_status: None,
                new_status: new_status.to_string(),
            });
        }
        self.emit_milestone_rollups([item.milestone_id.clone(), None])
            .await;
        Ok(item)
    }

    async fn update_item(&self, item_id: &str, patch: UpdateItem) -> BridgeResult<WorkItem> {
        let from_github = patch.from_github_sync;
        let patch = mask_unless_typed(patch, from_github);
        let item_id = item_id.to_string();
        let (outcome, previous_milestone) = self
            .with_conn(move |conn| {
                let previous = items::get_item(conn, &item_id)?.and_then(|i| i.milestone_id);
                let outcome = items::update_item(conn, &item_id, patch)?;
                Ok((outcome, previous))
            })
            .await?;
        let mut milestones_to_emit = vec![outcome.item.milestone_id.clone(), previous_milestone];
        self.emit(HubEvent::ItemUpdated(outcome.item.clone()));
        for approval in outcome.cancelled_approvals {
            self.emit(HubEvent::ApprovalUpdated(approval));
        }
        if let Some(transition) = outcome.checks_changed {
            self.emit(HubEvent::PrChecksChanged {
                project_slug: transition.project_slug,
                item_id: transition.item_id,
                pr_number: transition.pr_number,
                head_sha: transition.head_sha,
                previous_status: transition.previous_status,
                new_status: transition.new_status,
            });
        }
        for parent in outcome.auto_completed {
            milestones_to_emit.push(parent.milestone_id.clone());
            self.emit(HubEvent::ItemUpdated(parent));
        }
        self.emit_wakeups(outcome.wakeups);
        self.emit_milestone_rollups(milestones_to_emit).await;
        Ok(outcome.item)
    }

    async fn promote_backlog_item_to_ready(&self, item_id: &str) -> BridgeResult<Option<WorkItem>> {
        let item_id = item_id.to_string();
        let promoted = self
            .with_conn(move |conn| items::promote_backlog_item_to_ready(conn, &item_id))
            .await?;
        if let Some(ref item) = promoted {
            self.emit(HubEvent::ItemUpdated(item.clone()));
            if item.milestone_id.is_some() {
                self.emit_milestone_rollups([item.milestone_id.clone()])
                    .await;
            }
        }
        Ok(promoted)
    }

    async fn delete_item(&self, item_id: &str) -> BridgeResult<()> {
        let item_id = item_id.to_string();
        let deleted = self
            .with_conn(move |conn| items::delete_item(conn, &item_id))
            .await?;
        self.emit(HubEvent::ItemDeleted {
            project_slug: deleted.project_slug,
            item_id: deleted.id,
        });
        if deleted.milestone_id.is_some() {
            self.emit_milestone_rollups([deleted.milestone_id]).await;
        }
        Ok(())
    }

    async fn list_milestones(&self, project_slug: &str) -> BridgeResult<Vec<Milestone>> {
        let project_slug = project_slug.to_string();
        self.with_conn(move |conn| milestones::list_milestones(conn, &project_slug))
            .await
    }

    async fn list_all_milestones(&self) -> BridgeResult<Vec<Milestone>> {
        self.with_conn(|conn| milestones::list_all_milestones(conn))
            .await
    }

    async fn get_milestone(&self, milestone_id: &str) -> BridgeResult<Option<Milestone>> {
        let milestone_id = milestone_id.to_string();
        self.with_conn(move |conn| milestones::get_milestone(conn, &milestone_id))
            .await
    }

    async fn create_milestone(&self, input: CreateMilestone) -> BridgeResult<Milestone> {
        let input = mask_agent_text(input);
        let (milestone, thread) = self
            .with_conn(move |conn| milestones::create_milestone(conn, &input))
            .await?;
        self.emit(HubEvent::ThreadUpdated(thread));
        self.emit(HubEvent::MilestoneUpdated(milestone.clone()));
        Ok(milestone)
    }

    async fn update_milestone(
        &self,
        milestone_id: &str,
        patch: UpdateMilestone,
    ) -> BridgeResult<Milestone> {
        let patch = mask_agent_text(patch);
        let milestone_id = milestone_id.to_string();
        let milestone = self
            .with_conn(move |conn| milestones::update_milestone(conn, &milestone_id, patch))
            .await?;
        self.emit(HubEvent::MilestoneUpdated(milestone.clone()));
        Ok(milestone)
    }

    async fn delete_milestone(&self, milestone_id: &str) -> BridgeResult<usize> {
        let id = milestone_id.trim().to_string();
        let id_for_delete = id.clone();
        let (project_slug, unscheduled) = self
            .with_conn(move |conn| milestones::delete_milestone(conn, &id_for_delete))
            .await?;
        self.emit(HubEvent::MilestoneDeleted {
            project_slug,
            milestone_id: id,
        });
        Ok(unscheduled)
    }

    async fn apply_task_export(&self, input: ApplyTaskExport) -> BridgeResult<TaskSyncReport> {
        let outcome = self
            .with_conn(move |conn| task_sync::apply(conn, &input))
            .await?;
        for item in outcome.items {
            self.emit(HubEvent::ItemUpdated(item));
        }
        self.emit_wakeups(outcome.wakeups);
        self.emit_milestone_rollups(outcome.milestone_ids.into_iter().map(Some))
            .await;
        Ok(outcome.report)
    }

    async fn get_task_sync_state(&self, project_slug: &str) -> BridgeResult<Option<TaskSyncState>> {
        let project_slug = project_slug.to_string();
        self.with_conn(move |conn| task_sync::get_state(conn, &project_slug))
            .await
    }

    async fn reset_task_sync_commit(&self, project_slug: &str) -> BridgeResult<()> {
        let project_slug = project_slug.to_string();
        self.with_conn(move |conn| task_sync::reset_commit(conn, &project_slug))
            .await
    }

    async fn record_task_sync_error(&self, project_slug: &str, error: &str) -> BridgeResult<()> {
        let project_slug = project_slug.to_string();
        let error = error.to_string();
        self.with_conn(move |conn| task_sync::record_error(conn, &project_slug, &error))
            .await
    }

    async fn create_verification_run(
        &self,
        input: bridge_core::CreateVerificationRun,
    ) -> BridgeResult<bridge_core::VerificationRun> {
        let run = self
            .with_conn(move |conn| verifications::create_verification_run(conn, &input))
            .await?;
        self.emit(HubEvent::VerificationUpdated(run.clone()));
        Ok(run)
    }

    async fn update_verification_run(
        &self,
        run_id: &str,
        update: bridge_core::UpdateVerificationRun,
    ) -> BridgeResult<bridge_core::VerificationRun> {
        let run_id = run_id.to_string();
        let run = self
            .with_conn(move |conn| verifications::update_verification_run(conn, &run_id, &update))
            .await?;
        self.emit(HubEvent::VerificationUpdated(run.clone()));
        Ok(run)
    }

    async fn get_verification_run(
        &self,
        run_id: &str,
    ) -> BridgeResult<Option<bridge_core::VerificationRun>> {
        let run_id = run_id.to_string();
        self.with_conn(move |conn| verifications::get_verification_run(conn, &run_id))
            .await
    }

    async fn list_verification_runs(
        &self,
        filter: bridge_core::VerificationFilter,
    ) -> BridgeResult<Vec<bridge_core::VerificationRun>> {
        self.with_conn(move |conn| verifications::list_verification_runs(conn, &filter))
            .await
    }

    async fn fail_stale_verification_runs(&self, reason: &str) -> BridgeResult<usize> {
        let reason = reason.to_string();
        self.with_conn(move |conn| verifications::fail_stale_verification_runs(conn, &reason))
            .await
    }

    async fn list_autopilot_rules(
        &self,
        project_slug: Option<&str>,
    ) -> BridgeResult<Vec<bridge_core::AutopilotRule>> {
        let slug = project_slug.map(ToString::to_string);
        self.with_conn(move |conn| autopilots::list_autopilot_rules(conn, slug.as_deref()))
            .await
    }

    async fn get_autopilot_rule(
        &self,
        rule_id: &str,
    ) -> BridgeResult<Option<bridge_core::AutopilotRule>> {
        let id = rule_id.to_string();
        self.with_conn(move |conn| autopilots::get_autopilot_rule(conn, &id))
            .await
    }

    async fn create_autopilot_rule(
        &self,
        input: bridge_core::CreateAutopilotRule,
    ) -> BridgeResult<bridge_core::AutopilotRule> {
        let input = mask_agent_text(input);
        let rule = self
            .with_conn(move |conn| autopilots::create_autopilot_rule(conn, &input))
            .await?;
        self.emit(HubEvent::AutopilotUpdated(rule.clone()));
        Ok(rule)
    }

    async fn update_autopilot_rule(
        &self,
        rule_id: &str,
        patch: bridge_core::UpdateAutopilotRule,
    ) -> BridgeResult<bridge_core::AutopilotRule> {
        let patch = mask_agent_text(patch);
        let id = rule_id.to_string();
        let rule = self
            .with_conn(move |conn| autopilots::update_autopilot_rule(conn, &id, &patch))
            .await?;
        self.emit(HubEvent::AutopilotUpdated(rule.clone()));
        Ok(rule)
    }

    async fn delete_autopilot_rule(&self, rule_id: &str) -> BridgeResult<String> {
        let id = rule_id.trim().to_string();
        let id_for_delete = id.clone();
        let project_slug = self
            .with_conn(move |conn| autopilots::delete_autopilot_rule(conn, &id_for_delete))
            .await?;
        self.emit(HubEvent::AutopilotDeleted {
            project_slug: project_slug.clone(),
            rule_id: id,
        });
        Ok(project_slug)
    }

    async fn record_autopilot_run(
        &self,
        input: bridge_core::RecordAutopilotRun,
    ) -> BridgeResult<(bridge_core::AutopilotRun, bridge_core::AutopilotRule)> {
        let input = masked(input);
        let (run, rule) = self
            .with_conn(move |conn| autopilots::record_autopilot_run(conn, &input))
            .await?;
        self.emit(HubEvent::AutopilotUpdated(rule.clone()));
        Ok((run, rule))
    }

    async fn list_autopilot_runs(
        &self,
        rule_id: &str,
        limit: usize,
    ) -> BridgeResult<Vec<bridge_core::AutopilotRun>> {
        let id = rule_id.to_string();
        self.with_conn(move |conn| autopilots::list_autopilot_runs(conn, &id, limit))
            .await
    }

    async fn has_fired_autopilot_trigger_ref(
        &self,
        rule_id: &str,
        trigger_ref: &str,
    ) -> BridgeResult<bool> {
        let id = rule_id.to_string();
        let tref = trigger_ref.to_string();
        self.with_conn(move |conn| autopilots::has_fired_autopilot_trigger_ref(conn, &id, &tref))
            .await
    }

    async fn has_recorded_autopilot_outcome(
        &self,
        rule_id: &str,
        trigger_ref: &str,
        outcome: bridge_core::AutopilotRunOutcome,
    ) -> BridgeResult<bool> {
        let id = rule_id.to_string();
        let tref = trigger_ref.to_string();
        self.with_conn(move |conn| {
            autopilots::has_recorded_autopilot_outcome(conn, &id, &tref, outcome)
        })
        .await
    }

    async fn last_autopilot_fired_at_for_scope(
        &self,
        rule_id: &str,
        scope_key: &str,
    ) -> BridgeResult<Option<String>> {
        let id = rule_id.to_string();
        let scope = scope_key.to_string();
        self.with_conn(move |conn| autopilots::last_autopilot_fired_at_for_scope(conn, &id, &scope))
            .await
    }

    async fn get_item(&self, item_id: &str) -> BridgeResult<Option<WorkItem>> {
        let item_id = item_id.to_string();
        self.with_conn(move |conn| items::get_item(conn, &item_id))
            .await
    }

    async fn find_item_by_pr(
        &self,
        project_slug: &str,
        pr_number: u64,
    ) -> BridgeResult<Option<WorkItem>> {
        let project_slug = project_slug.to_string();
        self.with_conn(move |conn| items::find_item_by_pr(conn, &project_slug, pr_number))
            .await
    }

    async fn project_has_observed_ci_checks(&self, project_slug: &str) -> BridgeResult<bool> {
        let project_slug = project_slug.to_string();
        self.with_conn(move |conn| items::project_has_observed_ci_checks(conn, &project_slug))
            .await
    }

    async fn list_items(&self, filter: ItemFilter) -> BridgeResult<Vec<WorkItem>> {
        self.with_conn(move |conn| items::list_items(conn, &filter))
            .await
    }

    async fn claim_item(&self, input: ClaimItem) -> BridgeResult<WorkItem> {
        let input = mask_agent_text(input);
        let item = self
            .with_conn(move |conn| items::claim_item(conn, input))
            .await?;
        self.emit(HubEvent::ItemUpdated(item.clone()));
        self.emit_milestone_rollups([item.milestone_id.clone(), None])
            .await;
        Ok(item)
    }

    async fn item_claim_session(&self, item_id: &str) -> BridgeResult<Option<String>> {
        let item_id = item_id.to_string();
        self.with_conn(move |conn| items::item_claim_session(conn, &item_id))
            .await
    }

    async fn release_item(&self, input: ReleaseItem) -> BridgeResult<WorkItem> {
        let outcome = self
            .with_conn(move |conn| items::release_item(conn, &input))
            .await?;
        let mut milestones_to_emit = vec![outcome.item.milestone_id.clone()];
        self.emit(HubEvent::ItemUpdated(outcome.item.clone()));
        for approval in outcome.cancelled_approvals {
            self.emit(HubEvent::ApprovalUpdated(approval));
        }
        for parent in outcome.auto_completed {
            milestones_to_emit.push(parent.milestone_id.clone());
            self.emit(HubEvent::ItemUpdated(parent));
        }
        self.emit_wakeups(outcome.wakeups);
        self.emit_milestone_rollups(milestones_to_emit).await;
        Ok(outcome.item)
    }

    async fn submit_review(&self, input: SubmitReview) -> BridgeResult<ReviewRecord> {
        let from_github = input.from_github_sync;
        let input = mask_unless_typed(input, from_github);
        let (review, updated_item) = self
            .with_conn(move |conn| reviews::submit_review(conn, input))
            .await?;
        self.emit(HubEvent::ReviewSubmitted(review.clone()));
        self.emit(HubEvent::ItemUpdated(updated_item));
        Ok(review)
    }

    async fn list_reviews(&self, item_id: &str) -> BridgeResult<Vec<ReviewRecord>> {
        let item_id = item_id.to_string();
        self.with_conn(move |conn| reviews::list_reviews(conn, &item_id))
            .await
    }

    async fn list_all_reviews(&self) -> BridgeResult<Vec<ReviewRecord>> {
        self.with_conn(|conn| reviews::list_all_reviews(conn)).await
    }

    async fn update_finding(&self, input: UpdateFinding) -> BridgeResult<ReviewRecord> {
        let input = mask_agent_text(input);
        let (review, changed_item) = self
            .with_conn(move |conn| findings::update_finding(conn, &input))
            .await?;
        if let Some(item) = changed_item {
            self.emit(HubEvent::ItemUpdated(item));
        }
        Ok(review)
    }

    async fn review_queue(&self, filter: ReviewQueueFilter) -> BridgeResult<Vec<WorkItem>> {
        self.with_conn(move |conn| reviews::review_queue(conn, &filter))
            .await
    }

    async fn acquire_lock(&self, input: AcquireLock) -> BridgeResult<ResourceLock> {
        let input = mask_agent_text(input);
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

    async fn release_lock(&self, input: ReleaseLock) -> BridgeResult<bool> {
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

    async fn list_locks(&self, project_slug: Option<&str>) -> BridgeResult<Vec<ResourceLock>> {
        let project_slug = project_slug.map(ToString::to_string);
        self.with_conn(move |conn| locks::list_locks(conn, project_slug.as_deref()))
            .await
    }

    async fn post_message(&self, input: PostMessage) -> BridgeResult<Message> {
        self.post_and_emit(input, Serving::Run(None), Mentions::Named)
            .await
    }

    async fn post_session_message(
        &self,
        input: PostMessage,
        run_id: &str,
    ) -> BridgeResult<Message> {
        self.post_and_emit(
            input,
            Serving::Run(Some(run_id.to_string())),
            Mentions::Named,
        )
        .await
    }

    async fn post_quiet_message(
        &self,
        input: PostMessage,
        run_id: Option<&str>,
    ) -> BridgeResult<Message> {
        let serving = Serving::Run(run_id.map(ToString::to_string));
        self.post_and_emit(input, serving, Mentions::Nobody).await
    }

    async fn post_call_message(&self, input: PostMessage, wake: bool) -> BridgeResult<Message> {
        let mentions = if wake {
            Mentions::Named
        } else {
            Mentions::Nobody
        };
        self.post_and_emit(input, Serving::Call, mentions).await
    }

    async fn message_origin(&self, seq: i64) -> BridgeResult<Option<Origin>> {
        self.with_conn(move |conn| origin::of_message(conn, seq))
            .await
    }

    async fn read_messages(&self, filter: ReadMessagesFilter) -> BridgeResult<Vec<Message>> {
        self.with_conn(move |conn| messages::read_messages(conn, &filter))
            .await
    }

    async fn latest_seq(&self) -> BridgeResult<i64> {
        self.with_conn(|conn| messages::latest_seq(conn)).await
    }

    async fn message_exists_by_external_ref(
        &self,
        source: MessageSource,
        external_ref: &str,
    ) -> BridgeResult<bool> {
        let external_ref = external_ref.to_string();
        self.with_conn(move |conn| {
            messages::message_exists_by_external_ref(conn, source, &external_ref)
        })
        .await
    }

    async fn message_by_external_ref(&self, external_ref: &str) -> BridgeResult<Option<Message>> {
        let external_ref = external_ref.to_string();
        self.with_conn(move |conn| messages::fetch_message_by_external_ref(conn, &external_ref))
            .await
    }

    async fn set_message_pinned(&self, seq: i64, pinned: bool) -> BridgeResult<Message> {
        let msg = self
            .with_conn(move |conn| messages::set_message_pinned(conn, seq, pinned))
            .await?;
        self.emit(HubEvent::MessageUpdated(msg.clone()));
        Ok(msg)
    }

    async fn add_message_mentions(
        &self,
        seq: i64,
        targets: Vec<String>,
    ) -> BridgeResult<(Message, Vec<String>)> {
        let (msg, resolved) = self
            .with_conn(move |conn| messages::add_message_mentions(conn, seq, &targets))
            .await?;
        self.emit(HubEvent::MessageUpdated(msg.clone()));
        Ok((msg, resolved))
    }

    async fn ack_messages(&self, reader_id: &str, seqs: &[i64]) -> BridgeResult<Vec<Message>> {
        let reader = reader_id.to_string();
        let seqs_owned = seqs.to_vec();
        let (updated, shown_elsewhere) = self
            .with_conn(move |conn| {
                let updated = messages::ack_messages(conn, &reader, &seqs_owned)?;
                let acked: Vec<i64> = updated.iter().map(|m| m.seq).collect();
                let elsewhere = not_started::shown_elsewhere(conn, reader.trim(), &acked)
                    .unwrap_or_else(|err| {
                        warn!(error = %err, "failed to find messages sent on to an agent");
                        Vec::new()
                    });
                Ok((updated, elsewhere))
            })
            .await?;
        for msg in updated.iter().chain(&shown_elsewhere) {
            self.emit(HubEvent::MessageUpdated(msg.clone()));
        }
        Ok(updated)
    }

    async fn list_message_reads_since(
        &self,
        project_slug: Option<&str>,
        since_read_at: Option<&str>,
        limit: usize,
    ) -> BridgeResult<Vec<MessageReadEvent>> {
        let project = project_slug.map(ToString::to_string);
        let since = since_read_at.map(ToString::to_string);
        self.with_conn(move |conn| {
            messages::list_message_reads_since(conn, project.as_deref(), since.as_deref(), limit)
        })
        .await
    }

    async fn set_typing(&self, input: SetTyping) -> BridgeResult<Option<TypingIndicator>> {
        let input = mask_agent_text(input);
        let project_slug = input.project_slug.trim().to_string();
        if project_slug.is_empty() {
            return Err(BridgeError::InvalidInput(
                "'project_slug' must not be empty".to_string(),
            ));
        }
        let channel = input.channel.trim().to_string();
        if channel.is_empty() {
            return Err(BridgeError::InvalidInput(
                "'channel' must not be empty".to_string(),
            ));
        }
        let agent_id = input.agent_id.trim().to_string();
        if agent_id.is_empty() {
            return Err(BridgeError::InvalidInput(
                "'agent_id' must not be empty".to_string(),
            ));
        }

        let key = (
            project_slug.clone(),
            channel.clone(),
            agent_id.to_ascii_lowercase(),
        );

        let mut guard = self
            .typing
            .lock()
            .map_err(|_| BridgeError::Storage("typing state mutex poisoned".to_string()))?;
        prune_expired_typing(&mut guard);

        if !input.typing {
            let removed = guard.remove(&key);
            drop(guard);
            if let Some(prev) = removed {
                self.emit(HubEvent::TypingUpdated {
                    project_slug: prev.project_slug,
                    channel: prev.channel,
                    agent_id: prev.agent_id,
                    typing: false,
                    status: None,
                    expires_at: None,
                });
            }
            return Ok(None);
        }

        let ttl = input
            .ttl_secs
            .unwrap_or(DEFAULT_TYPING_TTL_SECS)
            .clamp(1, MAX_TYPING_TTL_SECS);
        let expires_at = rfc3339_after_secs_from(now_utc(), ttl)?;
        let status = sanitize_typing_status(input.status.as_deref());

        let indicator = TypingIndicator {
            project_slug: project_slug.clone(),
            channel: channel.clone(),
            agent_id: agent_id.clone(),
            status: status.clone(),
            expires_at: expires_at.clone(),
        };

        if !guard.contains_key(&key)
            && guard.len() >= MAX_ACTIVE_TYPING_INDICATORS
            && let Some(oldest_key) = guard
                .iter()
                .min_by(|(_, a), (_, b)| a.expires_at.cmp(&b.expires_at))
                .map(|(k, _)| k.clone())
        {
            guard.remove(&oldest_key);
        }
        guard.insert(key, indicator.clone());
        drop(guard);

        self.emit(HubEvent::TypingUpdated {
            project_slug,
            channel,
            agent_id,
            typing: true,
            status,
            expires_at: Some(expires_at),
        });
        Ok(Some(indicator))
    }

    async fn list_typing(
        &self,
        project_slug: Option<&str>,
        channel: Option<&str>,
    ) -> BridgeResult<Vec<TypingIndicator>> {
        let project = project_slug.map(str::trim).filter(|s| !s.is_empty());
        let ch = channel.map(str::trim).filter(|s| !s.is_empty());
        let mut guard = self
            .typing
            .lock()
            .map_err(|_| BridgeError::Storage("typing state mutex poisoned".to_string()))?;
        prune_expired_typing(&mut guard);
        let out = guard
            .values()
            .filter(|ind| {
                project.is_none_or(|p| ind.project_slug == p) && ch.is_none_or(|c| ind.channel == c)
            })
            .cloned()
            .collect();
        Ok(out)
    }

    fn register_waiter(
        &self,
        agent_id: &str,
        project_slug: Option<&str>,
        channel: Option<&str>,
    ) -> Option<String> {
        let agent = agent_id.trim();
        if agent.is_empty() {
            return None;
        }
        let mut guard = self.waiters.lock().ok()?;
        prune_expired_waiters(&mut guard);
        if guard.len() >= MAX_ACTIVE_WAITERS
            && let Some(oldest) = guard
                .iter()
                .filter(|(_, w)| !w.active)
                .min_by(|(_, a), (_, b)| a.grace_until.cmp(&b.grace_until))
                .map(|(k, _)| k.clone())
        {
            guard.remove(&oldest);
        }
        let waiter_id = format!("wt-{}", Uuid::new_v4());
        let now = now_utc();
        let waiter = ActiveWaiter {
            waiter_id: waiter_id.clone(),
            agent_id: agent.to_string(),
            project_slug: project_slug
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string),
            channel: channel
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string),
            active: true,
            started_at: now_rfc3339(),
            grace_until: rfc3339_after_secs_from(now, DEFAULT_WAITER_GRACE_SECS)
                .unwrap_or_else(|_| now_rfc3339()),
        };
        guard.insert(waiter_id.clone(), waiter);
        Some(waiter_id)
    }

    fn release_waiter(&self, waiter_id: &str, grace_secs: u64) {
        let Ok(mut guard) = self.waiters.lock() else {
            return;
        };
        prune_expired_waiters(&mut guard);
        if grace_secs == 0 {
            guard.remove(waiter_id);
            return;
        }
        if let Some(waiter) = guard.get_mut(waiter_id) {
            waiter.active = false;
            waiter.grace_until =
                rfc3339_after_secs_from(now_utc(), grace_secs).unwrap_or_else(|_| now_rfc3339());
        }
    }

    async fn list_active_waiters(&self, agent_id: Option<&str>) -> BridgeResult<Vec<ActiveWaiter>> {
        let filter_agent = agent_id.map(str::trim).filter(|s| !s.is_empty());
        let mut guard = self
            .waiters
            .lock()
            .map_err(|_| BridgeError::Storage("waiters state mutex poisoned".to_string()))?;
        prune_expired_waiters(&mut guard);
        let out = guard
            .values()
            .filter(|w| filter_agent.is_none_or(|a| w.agent_id.eq_ignore_ascii_case(a)))
            .cloned()
            .collect();
        Ok(out)
    }

    async fn hub_has_members(&self) -> BridgeResult<bool> {
        self.with_conn(|conn| delegation::has_members(conn)).await
    }

    async fn get_work_queue_shift(
        &self,
        project_slug: &str,
    ) -> BridgeResult<Option<WorkQueueShift>> {
        let slug = project_slug.to_string();
        self.with_conn(move |conn| work_queue::get_shift(conn, &slug))
            .await
    }

    async fn list_work_queue_shifts(&self) -> BridgeResult<Vec<WorkQueueShift>> {
        self.with_conn(|conn| work_queue::list_shifts(conn)).await
    }

    async fn start_work_queue_shift(
        &self,
        project_slug: &str,
        stop_at: &str,
        started_by: &str,
    ) -> BridgeResult<WorkQueueShift> {
        let slug = project_slug.to_string();
        let stop_at = stop_at.to_string();
        let actor = started_by.to_string();
        self.with_conn(move |conn| work_queue::start_shift(conn, &slug, &stop_at, &actor))
            .await
    }

    async fn stop_work_queue_shift(&self, project_slug: &str) -> BridgeResult<()> {
        let slug = project_slug.to_string();
        self.with_conn(move |conn| work_queue::stop_shift(conn, &slug))
            .await
    }

    async fn list_work_queue_handouts(
        &self,
        project_slug: Option<&str>,
        shift_id: Option<&str>,
    ) -> BridgeResult<Vec<WorkQueueHandout>> {
        let slug = project_slug.map(str::to_string);
        let shift_id = shift_id.map(str::to_string);
        self.with_conn(move |conn| {
            work_queue::list_handouts(conn, slug.as_deref(), shift_id.as_deref())
        })
        .await
    }

    async fn hand_out_task(&self, input: HandOutTask) -> BridgeResult<Option<WorkQueueHandout>> {
        let outcome = self
            .with_conn(move |conn| work_queue::hand_out(conn, &input))
            .await?;
        let Some(outcome) = outcome else {
            return Ok(None);
        };
        let milestone = outcome.item.milestone_id.clone();
        self.emit(HubEvent::ItemUpdated(outcome.item));
        self.emit_wakeups(vec![outcome.message]);
        self.emit_milestone_rollups([milestone]).await;
        Ok(Some(outcome.handout))
    }

    async fn close_work_queue_handout(&self, input: CloseHandout) -> BridgeResult<()> {
        let input = masked(input);
        let released = self
            .with_conn(move |conn| work_queue::close_handout(conn, &input))
            .await?;
        if let Some(item) = released {
            let milestone = item.milestone_id.clone();
            self.emit(HubEvent::ItemUpdated(item));
            self.emit_milestone_rollups([milestone]).await;
        }
        Ok(())
    }

    async fn reclaim_unassigned_in_progress_tasks(
        &self,
        project_slug: &str,
        milestone_ids: Option<std::collections::BTreeSet<String>>,
        active_scopes: std::collections::BTreeSet<String>,
    ) -> BridgeResult<Vec<WorkItem>> {
        let slug = project_slug.to_string();
        let reclaimed = self
            .with_conn(move |conn| {
                work_queue::reclaim_unassigned_in_progress_tasks(
                    conn,
                    &slug,
                    milestone_ids.as_ref(),
                    &active_scopes,
                )
            })
            .await?;
        if !reclaimed.is_empty() {
            let mut milestones = Vec::with_capacity(reclaimed.len());
            for item in &reclaimed {
                milestones.push(item.milestone_id.clone());
                self.emit(HubEvent::ItemUpdated(item.clone()));
            }
            self.emit_milestone_rollups(milestones).await;
        }
        Ok(reclaimed)
    }

    async fn list_items_with_open_pr_refs(
        &self,
        project_slug: &str,
    ) -> BridgeResult<std::collections::BTreeSet<String>> {
        let slug = project_slug.to_string();
        self.with_conn(move |conn| work_queue::list_items_with_open_pr_refs(conn, &slug))
            .await
    }

    async fn list_items_with_ac_open_on_merge_pr_ref(
        &self,
        project_slug: &str,
    ) -> BridgeResult<std::collections::BTreeSet<String>> {
        let slug = project_slug.to_string();
        self.with_conn(move |conn| work_queue::list_items_with_ac_open_on_merge_pr_ref(conn, &slug))
            .await
    }

    async fn list_work_queue_agent_opt_ins(
        &self,
        project_slug: &str,
    ) -> BridgeResult<Vec<WorkQueueAgentOptIn>> {
        let slug = project_slug.to_string();
        self.with_conn(move |conn| work_queue::list_agent_opt_ins(conn, &slug))
            .await
    }

    async fn set_work_queue_agent_opt_in(
        &self,
        project_slug: &str,
        agent_id: &str,
        opted_in: bool,
        actor_id: &str,
        actor_member_id: Option<&str>,
    ) -> BridgeResult<WorkQueueAgentOptIn> {
        let slug = project_slug.to_string();
        let agent_id = agent_id.to_string();
        let actor_id = actor_id.to_string();
        let actor_member_id = actor_member_id.map(ToString::to_string);
        self.with_conn(move |conn| {
            work_queue::set_agent_opt_in(
                conn,
                &slug,
                &agent_id,
                opted_in,
                &actor_id,
                actor_member_id.as_deref(),
            )
        })
        .await
    }

    async fn get_dispatch_control(&self) -> BridgeResult<DispatchControl> {
        self.with_conn(|conn| dispatch::get_dispatch_control(conn))
            .await
    }

    async fn get_runner_cursor(&self, agent_id: &str) -> BridgeResult<Option<i64>> {
        let agent_id = agent_id.to_string();
        self.with_conn(move |conn| dispatch::get_runner_cursor(conn, &agent_id))
            .await
    }

    async fn set_runner_cursor(&self, agent_id: &str, cursor_seq: i64) -> BridgeResult<()> {
        let agent_id = agent_id.to_string();
        self.with_conn(move |conn| dispatch::set_runner_cursor(conn, &agent_id, cursor_seq))
            .await
    }

    async fn set_dispatch_paused(
        &self,
        paused: bool,
        updated_by: &str,
    ) -> BridgeResult<DispatchControl> {
        let actor = updated_by.to_string();
        let control = self
            .with_conn(move |conn| dispatch::set_dispatch_paused(conn, paused, &actor))
            .await?;
        self.emit(HubEvent::DispatchControlUpdated(control.clone()));
        Ok(control)
    }

    async fn set_dispatch_cursor(&self, cursor_seq: i64) -> BridgeResult<DispatchControl> {
        self.with_conn(move |conn| dispatch::set_dispatch_cursor(conn, cursor_seq))
            .await
    }

    async fn list_session_routes(
        &self,
        filter: DispatchRouteFilter,
    ) -> BridgeResult<Vec<SessionRoute>> {
        self.with_conn(move |conn| dispatch::list_session_routes(conn, &filter))
            .await
    }

    async fn get_session_route(&self, route_id: &str) -> BridgeResult<Option<SessionRoute>> {
        let id = route_id.to_string();
        self.with_conn(move |conn| dispatch::get_session_route(conn, &id))
            .await
    }

    async fn reset_session_route(&self, route_id: &str) -> BridgeResult<SessionRoute> {
        let id = route_id.to_string();
        let (route, updated_subagents) = self
            .with_conn(move |conn| dispatch::reset_session_route(conn, &id))
            .await?;
        self.emit(HubEvent::SessionUpdated(route.clone()));
        for subagent in updated_subagents {
            self.emit(HubEvent::SubagentUpdated(subagent));
        }
        Ok(route)
    }

    async fn set_session_route_state(
        &self,
        route_id: &str,
        state: SessionState,
        note: Option<&str>,
    ) -> BridgeResult<SessionRoute> {
        let id = route_id.to_string();
        let owned_note = note.map(ToString::to_string);
        let (route, updated_subagents) = self
            .with_conn(move |conn| {
                dispatch::set_session_route_state(conn, &id, state, owned_note.as_deref())
            })
            .await?;
        self.emit(HubEvent::SessionUpdated(route.clone()));
        for subagent in updated_subagents {
            self.emit(HubEvent::SubagentUpdated(subagent));
        }
        Ok(route)
    }

    async fn claim_dispatch(&self, input: ClaimDispatch) -> BridgeResult<ClaimDispatchOutcome> {
        let (claim, cleared) = self
            .with_conn(move |conn| {
                let claim = dispatch::claim_dispatch(conn, &input)?;
                let outcome = &claim.outcome;
                let has_run =
                    outcome.claimed || outcome.reason.as_deref() == Some("already_claimed");
                let cleared = if has_run {
                    // The claim stands whether or not this works.
                    not_started::clear_batch(conn, input).unwrap_or_else(|err| {
                        warn!(error = %err, "failed to clear why an agent had not started");
                        Vec::new()
                    })
                } else {
                    Vec::new()
                };
                Ok((claim, cleared))
            })
            .await?;
        let dispatch::ClaimResult {
            outcome,
            synced_subagent,
            notice,
        } = claim;
        // The refusal stands whether or not the note can be posted, as in a locked thread.
        if let Some(notice) = notice
            && let Err(err) = self
                .post_and_emit(notice, Serving::Run(None), Mentions::Named)
                .await
        {
            warn!(error = %err, "failed to say that a cut-off turn will not run again");
        }
        for msg in cleared {
            self.emit(HubEvent::MessageUpdated(msg));
        }
        if outcome.claimed
            && let Some(ref route) = outcome.route
        {
            self.emit(HubEvent::SessionUpdated(route.clone()));
        }
        if let Some(subagent) = synced_subagent {
            self.emit(HubEvent::SubagentUpdated(subagent));
        }
        Ok(outcome)
    }

    async fn report_not_started(&self, input: ReportNotStarted) -> BridgeResult<()> {
        let changed = self
            .with_conn(move |conn| not_started::report(conn, &input))
            .await?;
        for msg in changed {
            self.emit(HubEvent::MessageUpdated(msg));
        }
        Ok(())
    }

    async fn update_dispatch_run_workspace(
        &self,
        input: UpdateDispatchRunWorkspace,
    ) -> BridgeResult<(DispatchRun, SessionRoute)> {
        let (run, route, synced_subagent) = self
            .with_conn(move |conn| dispatch::update_dispatch_run_workspace(conn, &input))
            .await?;
        self.emit(HubEvent::SessionUpdated(route.clone()));
        self.emit(HubEvent::RunUpdated(run.clone()));
        if let Some(subagent) = synced_subagent {
            self.emit(HubEvent::SubagentUpdated(subagent));
        }
        Ok((run, route))
    }

    async fn complete_dispatch_run(
        &self,
        input: CompleteDispatchRun,
    ) -> BridgeResult<(DispatchRun, SessionRoute)> {
        let input = masked(input);
        let (run, route, events, synced_subagent) = self
            .with_conn(move |conn| dispatch::complete_dispatch_run(conn, &input))
            .await?;
        self.emit(HubEvent::SessionUpdated(route.clone()));
        self.emit_run_events(&run, events);
        self.emit(HubEvent::RunUpdated(run.clone()));
        if let Some(subagent) = synced_subagent {
            self.emit(HubEvent::SubagentUpdated(subagent));
        }
        if let Err(err) = self.with_conn(|conn| runs::prune_run_events(conn)).await {
            debug!(error = %err, "failed to prune old run events");
        }
        Ok((run, route))
    }

    async fn get_dispatch_run(&self, run_id: &str) -> BridgeResult<Option<DispatchRun>> {
        let id = run_id.to_string();
        self.with_conn(move |conn| dispatch::fetch_run_by_id(conn, &id))
            .await
    }

    async fn dispatch_run_has_untrusted_trigger(&self, run_id: &str) -> BridgeResult<bool> {
        let id = run_id.to_string();
        self.with_conn(move |conn| dispatch::dispatch_run_has_untrusted_trigger(conn, &id))
            .await
    }

    async fn query_dispatch_runs(
        &self,
        filter: DispatchRunFilter,
    ) -> BridgeResult<Vec<DispatchRun>> {
        self.with_conn(move |conn| runs::query_dispatch_runs(conn, &filter))
            .await
    }

    async fn append_run_events(
        &self,
        run_id: &str,
        events: Vec<RunEventInput>,
        expected_agent_id: Option<&str>,
        expected_worker_id: Option<&str>,
    ) -> BridgeResult<(DispatchRun, Vec<RunEvent>)> {
        let id = run_id.to_string();
        let expected = expected_agent_id.map(ToString::to_string);
        let worker = expected_worker_id.map(ToString::to_string);
        let before = self.get_dispatch_run(run_id).await?;
        let (run, stored) = self
            .with_conn(move |conn| {
                runs::append_run_events(conn, &id, events, expected.as_deref(), worker.as_deref())
            })
            .await?;
        self.emit_run_events(&run, stored.clone());
        let run_changed = before.as_ref().is_none_or(|b| {
            b.state != run.state
                || b.input_tokens != run.input_tokens
                || b.output_tokens != run.output_tokens
                || b.cost_usd != run.cost_usd
        });
        if run_changed {
            self.emit(HubEvent::RunUpdated(run.clone()));
        }
        Ok((run, stored))
    }

    async fn list_run_events(
        &self,
        run_id: &str,
        after_seq: i64,
        limit: usize,
    ) -> BridgeResult<(Vec<RunEvent>, bool)> {
        let id = run_id.to_string();
        self.with_conn(move |conn| runs::list_run_events(conn, &id, after_seq, limit))
            .await
    }

    async fn list_run_events_tail(
        &self,
        run_id: &str,
        limit: usize,
    ) -> BridgeResult<(Vec<RunEvent>, bool)> {
        let id = run_id.to_string();
        self.with_conn(move |conn| runs::list_run_events_tail(conn, &id, limit))
            .await
    }

    async fn request_run_cancel(
        &self,
        run_id: &str,
        requested_by: &str,
    ) -> BridgeResult<DispatchRun> {
        let id = run_id.to_string();
        let actor = requested_by.to_string();
        let run = self
            .with_conn(move |conn| runs::request_run_cancel(conn, &id, &actor))
            .await?;
        self.emit(HubEvent::RunUpdated(run.clone()));
        Ok(run)
    }

    async fn record_run_steer(
        &self,
        run_id: &str,
        author_id: &str,
        text: &str,
        mode: SteerMode,
    ) -> BridgeResult<(DispatchRun, Vec<RunEvent>)> {
        let id = run_id.to_string();
        let author = author_id.to_string();
        let body = text.to_string();
        let (run, events) = self
            .with_conn(move |conn| runs::record_run_steer(conn, &id, &author, &body, mode))
            .await?;
        self.emit_run_events(&run, events.clone());
        Ok((run, events))
    }

    async fn link_run_reply(&self, message: &Message) -> BridgeResult<Option<DispatchRun>> {
        let msg = message.clone();
        self.with_conn(move |conn| runs::link_run_reply(conn, &msg))
            .await
    }

    async fn project_agent_activity(
        &self,
        project_slug: &str,
        since_iso: &str,
        until_iso: &str,
    ) -> BridgeResult<Vec<AgentActivity>> {
        let project = project_slug.to_string();
        let since = since_iso.to_string();
        let until = until_iso.to_string();
        self.with_conn(move |conn| runs::project_agent_activity(conn, &project, &since, &until))
            .await
    }

    async fn agent_run_stats(
        &self,
        agent_id: &str,
        since_iso: &str,
        days: u32,
    ) -> BridgeResult<AgentRunStats> {
        let agent = agent_id.to_string();
        let since = since_iso.to_string();
        self.with_conn(move |conn| runs::agent_run_stats(conn, &agent, &since, days))
            .await
    }

    async fn list_dispatch_runs(
        &self,
        project_slug: Option<&str>,
        agent_id: Option<&str>,
        limit: usize,
    ) -> BridgeResult<Vec<DispatchRun>> {
        let project = project_slug.map(ToString::to_string);
        let agent = agent_id.map(ToString::to_string);
        self.with_conn(move |conn| {
            dispatch::list_dispatch_runs(conn, project.as_deref(), agent.as_deref(), limit)
        })
        .await
    }

    async fn count_daily_dispatch_runs(
        &self,
        agent_id: &str,
        since_iso: &str,
    ) -> BridgeResult<u64> {
        let agent = agent_id.to_string();
        let since = since_iso.to_string();
        self.with_conn(move |conn| dispatch::count_daily_dispatch_runs(conn, &agent, &since))
            .await
    }

    async fn retire_stale_dispatch_runs(
        &self,
        exclude_worker_id: Option<&str>,
        agent_id: Option<&str>,
    ) -> BridgeResult<usize> {
        let exclude = exclude_worker_id.map(ToString::to_string);
        let agent = agent_id.map(ToString::to_string);
        let (retired, routes, updated_subagents) = self
            .with_conn(move |conn| {
                dispatch::retire_stale_dispatch_runs(conn, exclude.as_deref(), agent.as_deref())
            })
            .await?;
        for route in routes {
            self.emit(HubEvent::SessionUpdated(route));
        }
        for subagent in updated_subagents {
            self.emit(HubEvent::SubagentUpdated(subagent));
        }
        Ok(retired)
    }

    async fn list_agent_dispatch_settings(&self) -> BridgeResult<Vec<AgentDispatchSettings>> {
        self.with_conn(|conn| dispatch::list_agent_dispatch_settings(conn))
            .await
    }

    async fn upsert_agent_dispatch_settings(
        &self,
        settings: AgentDispatchSettings,
        updated_by: &str,
    ) -> BridgeResult<AgentDispatchSettings> {
        let actor = updated_by.to_string();
        self.with_conn(move |conn| dispatch::upsert_agent_dispatch_settings(conn, settings, &actor))
            .await
    }

    async fn list_project_dispatch_settings(&self) -> BridgeResult<Vec<ProjectDispatchSettings>> {
        self.with_conn(|conn| dispatch::list_project_dispatch_settings(conn))
            .await
    }

    async fn patch_project_dispatch_settings(
        &self,
        project_slug: &str,
        patch: ProjectDispatchSettingsPatch,
        updated_by: &str,
    ) -> BridgeResult<ProjectDispatchSettings> {
        let actor = updated_by.to_string();
        let slug = project_slug.to_string();
        self.with_conn(move |conn| {
            dispatch::patch_project_dispatch_settings(conn, &slug, patch, &actor)
        })
        .await
    }

    async fn create_attachment(&self, input: CreateAttachment) -> BridgeResult<AttachmentMeta> {
        let input = if is_typed_by_person(&input) {
            input
        } else {
            // Scanning a large file takes a while.
            tokio::task::spawn_blocking(move || masked(input))
                .await
                .map_err(|err| storage_err("join attachment masking", err))?
        };
        let prepared = attachments::prepare_attachment(&input)?;
        let max_total = self.max_attachment_storage_bytes();
        let adding = prepared.meta.size_bytes;

        // Fast-fail before touching disk if the Hub quota is already full.
        self.with_conn(move |conn| attachments::ensure_quota(conn, adding, max_total))
            .await?;

        if let Some(dir) = self.attachment_dir.clone() {
            let id = prepared.meta.id.clone();
            let data = input.data;
            let write_dir = dir.clone();
            let tmp_path = tokio::task::spawn_blocking(move || {
                attachments::write_blob_temp(&write_dir, &id, &data)
            })
            .await
            .map_err(|err| storage_err("join attachment blob writer", err))??;

            let commit_dir = dir.clone();
            let commit_tmp = tmp_path.clone();
            let res = self
                .with_conn(move |conn| {
                    attachments::insert_prepared_attachment(
                        conn,
                        &prepared,
                        &[],
                        Some((&commit_tmp, &commit_dir)),
                        max_total,
                    )
                })
                .await;
            if res.is_err() {
                let _ = tokio::task::spawn_blocking(move || {
                    let _ = std::fs::remove_file(tmp_path);
                })
                .await;
            }
            return res;
        }

        let data = input.data;
        self.with_conn(move |conn| {
            attachments::insert_prepared_attachment(conn, &prepared, &data, None, max_total)
        })
        .await
    }

    async fn get_attachment(&self, id: &str) -> BridgeResult<StoredAttachment> {
        let id = id.to_string();
        let record = self
            .with_conn(move |conn| attachments::load_attachment_record(conn, &id))
            .await?;
        if let Some(rel_id) = record.blob_path {
            let Some(dir) = self.attachment_dir.clone() else {
                return Err(BridgeError::Storage(format!(
                    "attachment {} references disk blob without an attachment directory",
                    record.meta.id
                )));
            };
            let data = tokio::task::spawn_blocking(move || attachments::read_blob(&dir, &rel_id))
                .await
                .map_err(|err| storage_err("join attachment blob reader", err))??;
            return Ok(StoredAttachment {
                meta: record.meta,
                data,
            });
        }
        Ok(attachments::into_inline_attachment(record))
    }

    async fn set_attachment_archived(
        &self,
        id: &str,
        archived: bool,
    ) -> BridgeResult<AttachmentMeta> {
        let id = id.to_string();
        self.with_conn(move |conn| attachments::set_attachment_archived(conn, &id, archived))
            .await
    }

    async fn delete_attachment(&self, id: &str) -> BridgeResult<()> {
        let id = id.to_string();
        let blob_path = self
            .with_conn(move |conn| attachments::delete_attachment(conn, &id))
            .await?;
        if let (Some(rel_id), Some(dir)) = (blob_path, self.attachment_dir.clone()) {
            let _ = tokio::task::spawn_blocking(move || {
                attachments::remove_blob_best_effort(&dir, &rel_id);
            })
            .await;
        }
        Ok(())
    }

    async fn attachment_storage_usage(&self) -> BridgeResult<AttachmentStorageUsage> {
        let max_total = self.max_attachment_storage_bytes();
        self.with_conn(move |conn| attachments::storage_usage(conn, max_total, None))
            .await
    }

    async fn list_project_files(
        &self,
        query: bridge_core::ProjectFilesQuery,
    ) -> BridgeResult<bridge_core::ProjectFilesResponse> {
        let max_total = self.max_attachment_storage_bytes();
        self.with_conn(move |conn| files::list_project_files(conn, &query, max_total))
            .await
    }

    async fn create_thread(&self, req: CreateThread) -> BridgeResult<ForumThread> {
        let req = mask_agent_text(req);
        let thread = self
            .with_conn(move |conn| {
                let created = threads::create_thread(conn, req)?;
                let _ =
                    approvals::auto_follow_thread_if_unset(conn, &created.id, &created.author_id);
                Ok(created)
            })
            .await?;
        self.emit(HubEvent::ThreadUpdated(thread.clone()));
        Ok(thread)
    }

    async fn get_thread(&self, thread_id: &str) -> BridgeResult<ForumThread> {
        let thread_id = thread_id.to_string();
        self.with_conn(move |conn| threads::get_thread(conn, &thread_id))
            .await
    }

    async fn list_threads(&self, filter: ThreadFilter) -> BridgeResult<Vec<ForumThread>> {
        self.with_conn(move |conn| threads::list_threads(conn, &filter))
            .await
    }

    async fn update_thread(
        &self,
        thread_id: &str,
        patch: UpdateThread,
    ) -> BridgeResult<ForumThread> {
        let patch = mask_agent_text(patch);
        let thread_id = thread_id.to_string();
        let thread = self
            .with_conn(move |conn| threads::update_thread(conn, &thread_id, patch))
            .await?;
        self.emit(HubEvent::ThreadUpdated(thread.clone()));
        Ok(thread)
    }

    async fn delete_thread(&self, thread_id: &str) -> BridgeResult<()> {
        let thread_id = thread_id.to_string();
        let deleted = self
            .with_conn(move |conn| threads::delete_thread(conn, &thread_id))
            .await?;
        self.emit(HubEvent::ThreadDeleted {
            project_slug: deleted.project_slug,
            thread_id: deleted.id,
        });
        Ok(())
    }

    async fn set_thread_follow(
        &self,
        thread_id: &str,
        agent_id: &str,
        following: bool,
    ) -> BridgeResult<ThreadFollow> {
        let tid = thread_id.to_string();
        let aid = agent_id.to_string();
        self.with_conn(move |conn| approvals::set_thread_follow(conn, &tid, &aid, following))
            .await
    }

    async fn list_followed_threads(
        &self,
        agent_id: &str,
        project_slug: Option<&str>,
    ) -> BridgeResult<Vec<String>> {
        let aid = agent_id.to_string();
        let proj = project_slug.map(ToString::to_string);
        self.with_conn(move |conn| approvals::list_followed_threads(conn, &aid, proj.as_deref()))
            .await
    }

    async fn list_seen_releases(&self, agent_id: &str) -> BridgeResult<Vec<ReleaseSeen>> {
        let aid = agent_id.to_string();
        self.with_conn(move |conn| releases::list_seen_releases(conn, &aid))
            .await
    }

    async fn mark_release_seen(&self, agent_id: &str, version: &str) -> BridgeResult<ReleaseSeen> {
        let aid = agent_id.to_string();
        let ver = version.to_string();
        self.with_conn(move |conn| releases::mark_release_seen(conn, &aid, &ver))
            .await
    }

    async fn create_approval(&self, input: CreateApproval) -> BridgeResult<ApprovalRequest> {
        let input = mask_agent_text(input);
        let (created, posted) = self
            .with_conn(move |conn| approvals::create_approval(conn, &input))
            .await?;
        if let Some(outcome) = posted
            && outcome.is_new
        {
            self.emit(HubEvent::MessagePosted(outcome.message));
            if let Some(updated_thread) = outcome.updated_thread {
                self.emit(HubEvent::ThreadUpdated(updated_thread));
            }
        }
        self.emit(HubEvent::ApprovalUpdated(created.clone()));
        Ok(created)
    }

    async fn get_approval(&self, id: &str) -> BridgeResult<Option<ApprovalRequest>> {
        let id = id.to_string();
        self.with_conn(move |conn| approvals::get_approval(conn, &id))
            .await
    }

    async fn list_approvals(&self, filter: ApprovalFilter) -> BridgeResult<Vec<ApprovalRequest>> {
        self.with_conn(move |conn| approvals::list_approvals(conn, &filter))
            .await
    }

    async fn list_approvals_with_kind(
        &self,
        filter: ApprovalFilter,
        kind: Option<ApprovalKind>,
    ) -> BridgeResult<Vec<ApprovalRequest>> {
        self.with_conn(move |conn| approvals::list_approvals_with_kind(conn, &filter, kind))
            .await
    }

    async fn count_pending_approvals(&self) -> BridgeResult<usize> {
        self.with_conn(|conn| approvals::count_pending_approvals(conn))
            .await
    }

    async fn decide_approval(
        &self,
        input: DecideApproval,
    ) -> BridgeResult<(ApprovalRequest, Message)> {
        let input = mask_agent_text(input);
        let (decided, audit) = self
            .with_conn(move |conn| approvals::decide_approval(conn, &input))
            .await?;
        self.emit(HubEvent::ApprovalUpdated(decided.clone()));
        if audit.is_new {
            self.emit(HubEvent::MessagePosted(audit.message.clone()));
            if let Some(updated_thread) = audit.updated_thread {
                self.emit(HubEvent::ThreadUpdated(updated_thread));
            }
        }
        Ok((decided, audit.message))
    }

    async fn consume_approval(&self, id: &str, actor_id: &str) -> BridgeResult<ApprovalRequest> {
        let id = id.to_string();
        let actor = actor_id.to_string();
        let consumed = self
            .with_conn(move |conn| approvals::consume_approval(conn, &id, &actor))
            .await?;
        self.emit(HubEvent::ApprovalUpdated(consumed.clone()));
        Ok(consumed)
    }

    async fn cancel_approval(
        &self,
        id: &str,
        actor_id: &str,
        is_admin: bool,
    ) -> BridgeResult<ApprovalRequest> {
        let id = id.to_string();
        let actor = actor_id.to_string();
        let cancelled = self
            .with_conn(move |conn| approvals::cancel_approval(conn, &id, &actor, is_admin))
            .await?;
        self.emit(HubEvent::ApprovalUpdated(cancelled.clone()));
        Ok(cancelled)
    }

    async fn auto_cancel_approval(
        &self,
        id: &str,
        note: &str,
    ) -> BridgeResult<Option<ApprovalRequest>> {
        let id = id.to_string();
        let note = note.to_string();
        let cancelled = self
            .with_conn(move |conn| approvals::auto_cancel_approval(conn, &id, &note))
            .await?;
        if let Some(ref card) = cancelled {
            self.emit(HubEvent::ApprovalUpdated(card.clone()));
        }
        Ok(cancelled)
    }

    async fn reconcile_stale_merge_approvals(
        &self,
        project_slug: Option<&str>,
    ) -> BridgeResult<Vec<ApprovalRequest>> {
        let slug = project_slug.map(ToString::to_string);
        let cancelled = self
            .with_conn(move |conn| {
                approvals::reconcile_stale_merge_approvals(conn, slug.as_deref())
            })
            .await?;
        for card in &cancelled {
            self.emit(HubEvent::ApprovalUpdated(card.clone()));
        }
        Ok(cancelled)
    }

    async fn get_notification_prefs(
        &self,
        agent_id: &str,
    ) -> BridgeResult<NotificationPreferences> {
        let agent = agent_id.to_string();
        self.with_conn(move |conn| notifications::get_notification_prefs(conn, &agent))
            .await
    }

    async fn update_notification_prefs(
        &self,
        input: UpdateNotificationPreferences,
    ) -> BridgeResult<NotificationPreferences> {
        self.with_conn(move |conn| notifications::update_notification_prefs(conn, &input))
            .await
    }

    async fn register_push_device(&self, input: RegisterPushDevice) -> BridgeResult<PushDevice> {
        self.with_conn(move |conn| notifications::register_push_device(conn, &input))
            .await
    }

    async fn unregister_push_device(
        &self,
        agent_id: Option<&str>,
        device_token: &str,
    ) -> BridgeResult<bool> {
        let owner = agent_id.map(ToString::to_string);
        let token = device_token.to_string();
        self.with_conn(move |conn| {
            notifications::unregister_push_device(conn, owner.as_deref(), &token)
        })
        .await
    }

    async fn list_push_devices(&self, agent_id: Option<&str>) -> BridgeResult<Vec<PushDevice>> {
        let owner = agent_id.map(ToString::to_string);
        self.with_conn(move |conn| notifications::list_push_devices(conn, owner.as_deref()))
            .await
    }

    async fn update_push_device_sandbox(
        &self,
        device_token: &str,
        sandbox: bool,
    ) -> BridgeResult<()> {
        let token = device_token.to_string();
        self.with_conn(move |conn| notifications::update_push_device_sandbox(conn, &token, sandbox))
            .await
    }

    async fn list_thread_followers(&self, thread_id: &str) -> BridgeResult<Vec<String>> {
        let tid = thread_id.to_string();
        self.with_conn(move |conn| notifications::list_thread_followers(conn, &tid))
            .await
    }

    async fn list_channels(&self, project_slug: &str) -> BridgeResult<Vec<ProjectChannel>> {
        let slug = project_slug.to_string();
        self.with_conn(move |conn| notifications::list_channels(conn, &slug))
            .await
    }

    async fn create_channel(
        &self,
        project_slug: &str,
        name: &str,
        created_by: &str,
    ) -> BridgeResult<ProjectChannel> {
        let slug = project_slug.to_string();
        let name = name.to_string();
        let actor = created_by.to_string();
        self.with_conn(move |conn| notifications::create_channel(conn, &slug, &name, &actor))
            .await
    }

    async fn search_chat(&self, query: ChatSearchQuery) -> BridgeResult<Vec<ChatSearchHit>> {
        self.with_conn(move |conn| search::search_chat(conn, &query))
            .await
    }

    async fn create_token(&self, input: CreateToken) -> BridgeResult<CreatedToken> {
        self.with_conn(move |conn| tokens::create_token(conn, &input))
            .await
    }

    async fn authenticate_token(&self, plaintext: &str) -> BridgeResult<Option<TokenRecord>> {
        let plaintext = plaintext.to_string();
        self.with_conn(move |conn| tokens::authenticate_token(conn, &plaintext))
            .await
    }

    async fn list_tokens(&self) -> BridgeResult<Vec<TokenRecord>> {
        self.with_conn(|conn| tokens::list_tokens(conn)).await
    }

    async fn revoke_token(&self, token_id: &str) -> BridgeResult<TokenRecord> {
        let token_id = token_id.to_string();
        self.with_conn(move |conn| tokens::revoke_token(conn, &token_id))
            .await
    }

    async fn create_member(&self, display_name: &str) -> BridgeResult<Member> {
        let display_name = display_name.to_string();
        self.with_conn(move |conn| members::create_member(conn, &display_name))
            .await
    }

    async fn list_members(&self) -> BridgeResult<Vec<Member>> {
        self.with_conn(|conn| members::list_members(conn)).await
    }

    async fn set_member_daily_turn_limit(
        &self,
        member_id: &str,
        limit: Option<u32>,
    ) -> BridgeResult<Member> {
        let member_id = member_id.to_string();
        self.with_conn(move |conn| members::set_daily_turn_limit(conn, &member_id, limit))
            .await
    }

    async fn list_member_sign_in_handles(&self) -> BridgeResult<Vec<String>> {
        self.with_conn(|conn| members::sign_in_handles(conn)).await
    }

    async fn set_project_membership(
        &self,
        member_id: &str,
        project_slug: &str,
        role: MemberRole,
    ) -> BridgeResult<ProjectMembership> {
        let member_id = member_id.to_string();
        let slug = project_slug.to_string();
        self.with_conn(move |conn| members::set_membership(conn, &member_id, &slug, role))
            .await
    }

    async fn remove_project_membership(
        &self,
        member_id: &str,
        project_slug: &str,
    ) -> BridgeResult<bool> {
        let member_id = member_id.to_string();
        let slug = project_slug.to_string();
        self.with_conn(move |conn| members::remove_membership(conn, &member_id, &slug))
            .await
    }

    async fn list_project_memberships(
        &self,
        member_id: Option<&str>,
        project_slug: Option<&str>,
    ) -> BridgeResult<Vec<ProjectMembership>> {
        let member_id = member_id.map(ToString::to_string);
        let slug = project_slug.map(ToString::to_string);
        self.with_conn(move |conn| {
            members::list_memberships(conn, member_id.as_deref(), slug.as_deref())
        })
        .await
    }

    async fn create_member_token(
        &self,
        member_id: &str,
        input: CreateToken,
    ) -> BridgeResult<CreatedToken> {
        let member_id = member_id.to_string();
        self.with_conn(move |conn| tokens::create_member_token(conn, &member_id, &input))
            .await
    }

    async fn set_delegation_grant(
        &self,
        member_id: &str,
        project_slug: &str,
    ) -> BridgeResult<DelegationGrant> {
        let (member_id, slug) = (member_id.to_string(), project_slug.to_string());
        self.with_conn(move |conn| delegation::set_grant(conn, &member_id, &slug))
            .await
    }

    async fn remove_delegation_grant(
        &self,
        member_id: &str,
        project_slug: &str,
    ) -> BridgeResult<bool> {
        let (member_id, slug) = (member_id.to_string(), project_slug.to_string());
        self.with_conn(move |conn| delegation::remove_grant(conn, &member_id, &slug))
            .await
    }

    async fn list_delegation_grants(
        &self,
        project_slug: &str,
    ) -> BridgeResult<Vec<DelegationGrant>> {
        let slug = project_slug.to_string();
        self.with_conn(move |conn| delegation::list_grants(conn, &slug))
            .await
    }

    async fn set_member_work_grant(
        &self,
        owner_id: &str,
        grantee_id: &str,
        project_slug: &str,
    ) -> BridgeResult<MemberWorkGrant> {
        let (owner_id, grantee_id) = (owner_id.to_string(), grantee_id.to_string());
        let slug = project_slug.to_string();
        self.with_conn(move |conn| {
            delegation::set_member_grant(conn, &owner_id, &grantee_id, &slug)
        })
        .await
    }

    async fn remove_member_work_grant(
        &self,
        owner_id: &str,
        grantee_id: &str,
        project_slug: &str,
    ) -> BridgeResult<bool> {
        let (owner_id, grantee_id) = (owner_id.to_string(), grantee_id.to_string());
        let slug = project_slug.to_string();
        self.with_conn(move |conn| {
            delegation::remove_member_grant(conn, &owner_id, &grantee_id, &slug)
        })
        .await
    }

    async fn list_member_work_grants(&self, owner_id: &str) -> BridgeResult<Vec<MemberWorkGrant>> {
        let owner_id = owner_id.to_string();
        self.with_conn(move |conn| delegation::list_member_grants(conn, &owner_id))
            .await
    }

    async fn list_work_grantee_handles(&self, owner_id: &str) -> BridgeResult<Vec<String>> {
        let owner_id = owner_id.to_string();
        self.with_conn(move |conn| members::work_grantee_handles(conn, &owner_id))
            .await
    }

    async fn list_member_approval_projects(&self, member_id: &str) -> BridgeResult<Vec<String>> {
        let member_id = member_id.to_string();
        self.with_conn(move |conn| members::approval_projects(conn, &member_id))
            .await
    }

    async fn member_sign_in_token_id(&self, member_id: &str) -> BridgeResult<Option<String>> {
        let member_id = member_id.to_string();
        self.with_conn(move |conn| members::sign_in_token_id(conn, &member_id))
            .await
    }

    async fn revoke_member(&self, member_id: &str) -> BridgeResult<Member> {
        let member_id = member_id.to_string();
        self.with_conn(move |conn| members::revoke_member(conn, &member_id))
            .await
    }

    async fn create_invite(&self, input: CreateInvite) -> BridgeResult<CreatedInvite> {
        self.with_conn(move |conn| invites::create_invite(conn, &input))
            .await
    }

    async fn list_invites(&self, project_slug: &str) -> BridgeResult<Vec<ProjectInvite>> {
        let slug = project_slug.to_string();
        self.with_conn(move |conn| invites::list_invites(conn, &slug))
            .await
    }

    async fn revoke_invite(&self, invite_id: &str) -> BridgeResult<ProjectInvite> {
        let invite_id = invite_id.to_string();
        self.with_conn(move |conn| invites::revoke_invite(conn, &invite_id))
            .await
    }

    async fn redeem_invite(&self, input: RedeemInvite) -> BridgeResult<RedeemedInvite> {
        self.with_conn(move |conn| invites::redeem_invite(conn, &input))
            .await
    }

    async fn find_active_invite(&self, code: &str) -> BridgeResult<Option<ProjectInvite>> {
        let code = code.to_string();
        self.with_conn(move |conn| invites::find_active_invite(conn, &code))
            .await
    }

    async fn list_project_skills(
        &self,
        project_slug: Option<&str>,
    ) -> BridgeResult<Vec<bridge_core::ProjectSkill>> {
        let project = project_slug.map(ToString::to_string);
        self.with_conn(move |conn| skills::list_project_skills(conn, project.as_deref()))
            .await
    }

    async fn get_project_skill(
        &self,
        skill_id: &str,
    ) -> BridgeResult<Option<bridge_core::ProjectSkill>> {
        let id = skill_id.to_string();
        self.with_conn(move |conn| skills::get_project_skill(conn, &id))
            .await
    }

    async fn create_project_skill(
        &self,
        input: bridge_core::CreateProjectSkill,
    ) -> BridgeResult<bridge_core::ProjectSkill> {
        let input = mask_agent_text(input);
        self.with_conn(move |conn| skills::create_project_skill(conn, &input))
            .await
    }

    async fn update_project_skill(
        &self,
        skill_id: &str,
        patch: bridge_core::UpdateProjectSkill,
    ) -> BridgeResult<bridge_core::ProjectSkill> {
        let patch = mask_agent_text(patch);
        let id = skill_id.to_string();
        self.with_conn(move |conn| skills::update_project_skill(conn, &id, &patch))
            .await
    }

    async fn delete_project_skill(&self, skill_id: &str) -> BridgeResult<String> {
        let id = skill_id.to_string();
        self.with_conn(move |conn| skills::delete_project_skill(conn, &id))
            .await
    }

    async fn list_global_skills(&self) -> BridgeResult<Vec<bridge_core::ProjectSkill>> {
        self.with_conn(|conn| skills::list_global_skills(conn))
            .await
    }

    async fn create_global_skill(
        &self,
        input: bridge_core::CreateProjectSkill,
    ) -> BridgeResult<bridge_core::ProjectSkill> {
        let input = mask_agent_text(input);
        self.with_conn(move |conn| skills::create_global_skill(conn, &input))
            .await
    }

    async fn upsert_skill_embedding(
        &self,
        record: bridge_core::SkillEmbeddingRecord,
    ) -> BridgeResult<()> {
        self.with_conn(move |conn| skills::upsert_skill_embedding(conn, &record))
            .await
    }

    async fn list_skill_embeddings(
        &self,
        project_slug: &str,
    ) -> BridgeResult<Vec<bridge_core::SkillEmbeddingRecord>> {
        let slug = project_slug.to_string();
        self.with_conn(move |conn| skills::list_skill_embeddings(conn, &slug))
            .await
    }

    async fn delete_skill_embedding(
        &self,
        project_slug: &str,
        skill_id: &str,
    ) -> BridgeResult<bool> {
        let slug = project_slug.to_string();
        let id = skill_id.to_string();
        self.with_conn(move |conn| skills::delete_skill_embedding(conn, &slug, &id))
            .await
    }

    async fn upsert_project_skill_override(
        &self,
        input: bridge_core::UpsertProjectSkillOverride,
    ) -> BridgeResult<bridge_core::ProjectSkillOverride> {
        self.with_conn(move |conn| skills::upsert_project_skill_override(conn, &input))
            .await
    }

    async fn list_project_skill_overrides(
        &self,
        project_slug: &str,
    ) -> BridgeResult<Vec<bridge_core::ProjectSkillOverride>> {
        let slug = project_slug.to_string();
        self.with_conn(move |conn| skills::list_project_skill_overrides(conn, &slug))
            .await
    }

    async fn delete_project_skill_override(
        &self,
        project_slug: &str,
        skill_id: &str,
    ) -> BridgeResult<bool> {
        let slug = project_slug.to_string();
        let id = skill_id.to_string();
        self.with_conn(move |conn| skills::delete_project_skill_override(conn, &slug, &id))
            .await
    }

    async fn list_skill_registries(
        &self,
        project_slug: Option<&str>,
        include_global: bool,
    ) -> BridgeResult<Vec<bridge_core::ExternalSkillRegistry>> {
        let slug = project_slug.map(ToString::to_string);
        self.with_conn(move |conn| {
            skills::list_skill_registries(conn, slug.as_deref(), include_global)
        })
        .await
    }

    async fn get_skill_registry(
        &self,
        id: &str,
    ) -> BridgeResult<Option<bridge_core::ExternalSkillRegistry>> {
        let id = id.to_string();
        self.with_conn(move |conn| skills::get_skill_registry(conn, &id))
            .await
    }

    async fn create_skill_registry(
        &self,
        input: bridge_core::CreateExternalSkillRegistry,
    ) -> BridgeResult<bridge_core::ExternalSkillRegistry> {
        self.with_conn(move |conn| skills::create_skill_registry(conn, &input))
            .await
    }

    async fn update_skill_registry(
        &self,
        id: &str,
        patch: bridge_core::UpdateExternalSkillRegistry,
    ) -> BridgeResult<bridge_core::ExternalSkillRegistry> {
        let id = id.to_string();
        self.with_conn(move |conn| skills::update_skill_registry(conn, &id, &patch))
            .await
    }

    async fn record_skill_registry_sync(
        &self,
        id: &str,
        synced_at: &str,
        skill_count: usize,
        sync_error: Option<&str>,
    ) -> BridgeResult<bridge_core::ExternalSkillRegistry> {
        let id = id.to_string();
        let synced_at = synced_at.to_string();
        let sync_error = sync_error.map(ToString::to_string);
        self.with_conn(move |conn| {
            skills::record_skill_registry_sync(
                conn,
                &id,
                &synced_at,
                skill_count,
                sync_error.as_deref(),
            )
        })
        .await
    }

    async fn delete_skill_registry(&self, id: &str) -> BridgeResult<bool> {
        let id = id.to_string();
        self.with_conn(move |conn| skills::delete_skill_registry(conn, &id))
            .await
    }

    async fn list_goals(
        &self,
        filter: bridge_core::GoalFilter,
    ) -> BridgeResult<Vec<bridge_core::Goal>> {
        self.with_conn(move |conn| goals::list_goals(conn, &filter))
            .await
    }

    async fn get_goal(&self, goal_id: &str) -> BridgeResult<Option<bridge_core::Goal>> {
        let id = goal_id.to_string();
        self.with_conn(move |conn| goals::get_goal(conn, &id)).await
    }

    async fn create_goal(&self, input: bridge_core::CreateGoal) -> BridgeResult<bridge_core::Goal> {
        let input = mask_agent_text(input);
        let (goal, touched_threads) = self
            .with_conn(move |conn| goals::create_goal(conn, &input))
            .await?;
        for thread in touched_threads {
            self.emit(HubEvent::ThreadUpdated(thread));
        }
        self.emit(HubEvent::GoalUpdated {
            project_slug: goal.project_slug.clone(),
            goal_id: goal.id.clone(),
        });
        Ok(goal)
    }

    async fn update_goal(
        &self,
        goal_id: &str,
        patch: bridge_core::UpdateGoal,
        audit_actor: &str,
        is_admin: bool,
    ) -> BridgeResult<bridge_core::Goal> {
        let patch = mask_agent_text(patch);
        let id = goal_id.to_string();
        let actor = audit_actor.to_string();
        let (goal, cancelled_cards) = self
            .with_conn(move |conn| goals::update_goal(conn, &id, patch, &actor, is_admin))
            .await?;
        for card in cancelled_cards {
            self.emit(HubEvent::ApprovalUpdated(card));
        }
        self.emit(HubEvent::GoalUpdated {
            project_slug: goal.project_slug.clone(),
            goal_id: goal.id.clone(),
        });
        Ok(goal)
    }

    async fn set_goal_autonomy(
        &self,
        goal_id: &str,
        patch: bridge_core::UpdateGoalAutonomy,
    ) -> BridgeResult<bridge_core::Goal> {
        let id = goal_id.to_string();
        let goal = self
            .with_conn(move |conn| goals::set_goal_autonomy(conn, &id, &patch))
            .await?;
        self.emit(HubEvent::GoalUpdated {
            project_slug: goal.project_slug.clone(),
            goal_id: goal.id.clone(),
        });
        Ok(goal)
    }

    async fn goal_scope_allows_agent_edits(
        &self,
        project_slug: &str,
        scope_key: &str,
    ) -> BridgeResult<bool> {
        let (project_slug, scope_key) = (project_slug.to_string(), scope_key.to_string());
        self.with_conn(move |conn| {
            goals::goal_scope_allows_agent_edits(conn, &project_slug, &scope_key)
        })
        .await
    }

    async fn delete_goal(&self, goal_id: &str) -> BridgeResult<String> {
        let id = goal_id.to_string();
        let (project_slug, archived_thread) = self
            .with_conn(move |conn| goals::delete_goal(conn, &id))
            .await?;
        self.emit(HubEvent::GoalDeleted {
            project_slug: project_slug.clone(),
            goal_id: goal_id.trim().to_string(),
        });
        if let Some(thread) = archived_thread {
            self.emit(HubEvent::ThreadUpdated(thread));
        }
        Ok(project_slug)
    }

    async fn list_goal_links(&self, goal_id: &str) -> BridgeResult<Vec<bridge_core::GoalLink>> {
        let id = goal_id.to_string();
        self.with_conn(move |conn| goals::list_goal_links(conn, &id))
            .await
    }

    async fn record_pr_task_refs(
        &self,
        project_slug: &str,
        pr_number: u64,
        item_refs: &[String],
    ) -> BridgeResult<()> {
        let project_slug = project_slug.to_string();
        let item_refs = item_refs.to_vec();
        self.with_conn(move |conn| {
            goals::record_pr_task_refs(conn, &project_slug, pr_number, &item_refs)
        })
        .await
    }

    async fn goal_holding_pr(
        &self,
        project_slug: &str,
        pr_number: u64,
    ) -> BridgeResult<Option<String>> {
        let project_slug = project_slug.to_string();
        self.with_conn(move |conn| goals::goal_holding_pr(conn, &project_slug, pr_number))
            .await
    }

    async fn is_acting_for_others(&self, session: ActingSession) -> BridgeResult<bool> {
        self.with_conn(move |conn| delegation::for_others(conn, &session))
            .await
    }

    async fn session_projects(
        &self,
        session: ActingSession,
    ) -> BridgeResult<Option<BTreeSet<String>>> {
        self.with_conn(move |conn| delegation::session_projects(conn, &session))
            .await
    }

    async fn note_delegated_branch(
        &self,
        project_slug: &str,
        branch: &str,
        session: ActingSession,
    ) -> BridgeResult<()> {
        let (slug, branch) = (project_slug.to_string(), branch.to_string());
        self.with_conn(move |conn| delegation::note_branch(conn, &slug, &branch, &session))
            .await
    }

    async fn note_delegated_review(
        &self,
        item_id: &str,
        head_sha: &str,
        reviewer_id: &str,
        session: ActingSession,
    ) -> BridgeResult<()> {
        let (item_id, head_sha) = (item_id.to_string(), head_sha.to_string());
        let reviewer_id = reviewer_id.to_string();
        self.with_conn(move |conn| {
            delegation::note_review(conn, &item_id, &head_sha, &reviewer_id, &session)
        })
        .await
    }

    async fn disqualified_approvers(
        &self,
        item_id: &str,
        head_sha: &str,
    ) -> BridgeResult<Vec<String>> {
        let (item_id, head_sha) = (item_id.to_string(), head_sha.to_string());
        self.with_conn(move |conn| delegation::disqualified_approvers(conn, &item_id, &head_sha))
            .await
    }

    async fn is_delegated_pr(
        &self,
        project_slug: &str,
        pr_number: u64,
        head_branch: &str,
    ) -> BridgeResult<bool> {
        let slug = project_slug.to_string();
        let branch = head_branch.to_string();
        self.with_conn(move |conn| delegation::delegated_pr(conn, &slug, pr_number, &branch))
            .await
    }

    async fn add_goal_link(
        &self,
        input: bridge_core::AddGoalLink,
    ) -> BridgeResult<bridge_core::GoalLink> {
        let (project_slug, link) = self
            .with_conn(move |conn| goals::add_goal_link(conn, &input))
            .await?;
        self.emit(HubEvent::GoalUpdated {
            project_slug,
            goal_id: link.goal_id.clone(),
        });
        Ok(link)
    }

    async fn remove_goal_link(
        &self,
        goal_id: &str,
        target_kind: bridge_core::GoalLinkKind,
        target_id: &str,
    ) -> BridgeResult<(String, bool)> {
        let gid = goal_id.to_string();
        let tid = target_id.to_string();
        let (project_slug, removed) = self
            .with_conn(move |conn| goals::remove_goal_link(conn, &gid, target_kind, &tid))
            .await?;
        if removed {
            self.emit(HubEvent::GoalUpdated {
                project_slug: project_slug.clone(),
                goal_id: goal_id.trim().to_string(),
            });
        }
        Ok((project_slug, removed))
    }

    async fn list_goal_evidence(
        &self,
        goal_id: &str,
        source: Option<bridge_core::GoalEvidenceSource>,
        limit: usize,
    ) -> BridgeResult<Vec<bridge_core::GoalEvidence>> {
        let id = goal_id.to_string();
        self.with_conn(move |conn| goals::list_goal_evidence(conn, &id, source, limit))
            .await
    }

    async fn record_goal_evidence(
        &self,
        input: bridge_core::RecordGoalEvidence,
    ) -> BridgeResult<(bridge_core::GoalEvidence, bridge_core::Goal)> {
        let input = mask_agent_text(input);
        let (evidence, goal) = self
            .with_conn(move |conn| goals::record_goal_evidence(conn, &input))
            .await?;
        self.emit(HubEvent::GoalEvidenceRecorded {
            project_slug: evidence.project_slug.clone(),
            goal_id: evidence.goal_id.clone(),
            evidence_id: evidence.id.clone(),
            source: evidence.source,
        });
        if evidence.source == bridge_core::GoalEvidenceSource::HubMeasured {
            self.emit(HubEvent::GoalUpdated {
                project_slug: goal.project_slug.clone(),
                goal_id: goal.id.clone(),
            });
        }
        Ok((evidence, goal))
    }

    async fn list_active_goals_for_checkin(&self) -> BridgeResult<Vec<bridge_core::Goal>> {
        self.with_conn(|conn| goal_checkins::list_active_goals_for_checkin(conn))
            .await
    }

    async fn list_goal_checkins(
        &self,
        goal_id: &str,
        limit: usize,
    ) -> BridgeResult<Vec<bridge_core::GoalCheckin>> {
        let id = goal_id.to_string();
        self.with_conn(move |conn| goal_checkins::list_goal_checkins(conn, &id, limit))
            .await
    }

    async fn list_pending_goal_checkins_for_run(
        &self,
        verification_run_id: &str,
    ) -> BridgeResult<Vec<bridge_core::GoalCheckin>> {
        let run_id = verification_run_id.to_string();
        self.with_conn(move |conn| goal_checkins::list_pending_goal_checkins_for_run(conn, &run_id))
            .await
    }

    async fn list_all_pending_goal_checkins(&self) -> BridgeResult<Vec<bridge_core::GoalCheckin>> {
        self.with_conn(|conn| goal_checkins::list_all_pending_goal_checkins(conn))
            .await
    }

    async fn list_unposted_finalized_goal_checkins(
        &self,
        min_age_secs: u64,
    ) -> BridgeResult<Vec<bridge_core::GoalCheckin>> {
        self.with_conn(move |conn| {
            goal_checkins::list_unposted_finalized_goal_checkins(conn, min_age_secs)
        })
        .await
    }

    async fn post_goal_checkin_message(
        &self,
        checkin_id: &str,
        thread_id: Option<&str>,
        input: PostMessage,
    ) -> BridgeResult<(Message, bridge_core::GoalCheckin)> {
        let input = mask_agent_text(input);
        let cid = checkin_id.to_string();
        let tid = thread_id.map(ToString::to_string);
        let (outcome, updated_checkin) = self
            .with_conn(move |conn| {
                goal_checkins::post_goal_checkin_message(conn, &cid, tid.as_deref(), input)
            })
            .await?;
        if outcome.is_new {
            self.emit(HubEvent::MessagePosted(outcome.message.clone()));
            if let Some(updated_thread) = outcome.updated_thread {
                self.emit(HubEvent::ThreadUpdated(updated_thread));
            }
        }
        Ok((outcome.message, updated_checkin))
    }

    async fn ensure_goal_checkin_decision_card(
        &self,
        checkin_id: &str,
        input: CreateApproval,
    ) -> BridgeResult<Option<String>> {
        let input = mask_agent_text(input);
        let cid = checkin_id.to_string();
        let outcome = self
            .with_conn(move |conn| {
                goal_checkins::ensure_goal_checkin_decision_card(conn, &cid, &input)
            })
            .await?;
        if let Some(posted) = outcome.posted
            && posted.is_new
        {
            self.emit(HubEvent::MessagePosted(posted.message));
            if let Some(updated_thread) = posted.updated_thread {
                self.emit(HubEvent::ThreadUpdated(updated_thread));
            }
        }
        if let Some(created) = outcome.created {
            self.emit(HubEvent::ApprovalUpdated(created));
        }
        for cancelled in outcome.cancelled {
            self.emit(HubEvent::ApprovalUpdated(cancelled));
        }
        Ok(outcome.decision_id)
    }

    async fn list_unapplied_goal_checkin_decisions(&self) -> BridgeResult<Vec<String>> {
        self.with_conn(|conn| goal_checkins::list_unapplied_goal_checkin_decisions(conn))
            .await
    }

    async fn apply_goal_checkin_decision(
        &self,
        approval_id: &str,
    ) -> BridgeResult<Option<bridge_core::Goal>> {
        let aid = approval_id.to_string();
        let (updated_goal, cancelled_cards) = self
            .with_conn(move |conn| goal_checkins::apply_goal_checkin_decision(conn, &aid))
            .await?;
        for card in cancelled_cards {
            self.emit(HubEvent::ApprovalUpdated(card));
        }
        if let Some(ref goal) = updated_goal {
            self.emit(HubEvent::GoalUpdated {
                project_slug: goal.project_slug.clone(),
                goal_id: goal.id.clone(),
            });
        }
        Ok(updated_goal)
    }

    async fn count_daily_goal_turns(
        &self,
        project_slug: &str,
        scope_keys: Vec<String>,
        since_iso: &str,
    ) -> BridgeResult<u64> {
        let project = project_slug.to_string();
        let since = since_iso.to_string();
        self.with_conn(move |conn| {
            goal_checkins::count_daily_goal_turns(conn, &project, &scope_keys, &since)
        })
        .await
    }

    async fn count_goal_turns_between(
        &self,
        project_slug: &str,
        scope_keys: Vec<String>,
        since_iso: &str,
        until_iso: &str,
    ) -> BridgeResult<u64> {
        let project = project_slug.to_string();
        let since = since_iso.to_string();
        let until = until_iso.to_string();
        self.with_conn(move |conn| {
            goal_checkins::count_goal_turns_between(conn, &project, &scope_keys, &since, &until)
        })
        .await
    }

    async fn get_report_settings(&self, project_slug: &str) -> BridgeResult<ReportSettings> {
        let slug = project_slug.to_string();
        self.with_conn(move |conn| reports::get_report_settings(conn, &slug))
            .await
    }

    async fn update_report_settings(
        &self,
        project_slug: &str,
        update: UpdateReportSettings,
    ) -> BridgeResult<ReportSettings> {
        let slug = project_slug.to_string();
        self.with_conn(move |conn| reports::update_report_settings(conn, &slug, &update))
            .await
    }

    async fn get_daily_report(
        &self,
        project_slug: &str,
        report_date: &str,
    ) -> BridgeResult<Option<DailyReport>> {
        let slug = project_slug.to_string();
        let date = report_date.to_string();
        self.with_conn(move |conn| reports::get_daily_report(conn, &slug, &date))
            .await
    }

    async fn get_daily_report_before(
        &self,
        project_slug: &str,
        before_date: &str,
    ) -> BridgeResult<Option<DailyReport>> {
        let slug = project_slug.to_string();
        let before = before_date.to_string();
        self.with_conn(move |conn| reports::get_daily_report_before(conn, &slug, &before))
            .await
    }

    async fn latest_daily_report_end(&self, project_slug: &str) -> BridgeResult<Option<String>> {
        let slug = project_slug.to_string();
        self.with_conn(move |conn| reports::latest_daily_report_end(conn, &slug))
            .await
    }

    async fn list_daily_reports(
        &self,
        project_slug: &str,
        limit: usize,
    ) -> BridgeResult<Vec<DailyReport>> {
        let slug = project_slug.to_string();
        self.with_conn(move |conn| reports::list_daily_reports(conn, &slug, limit))
            .await
    }

    async fn list_unannounced_daily_reports(&self) -> BridgeResult<Vec<DailyReport>> {
        self.with_conn(|conn| reports::list_unannounced_daily_reports(conn))
            .await
    }

    async fn save_daily_report(&self, input: SaveDailyReport) -> BridgeResult<(DailyReport, bool)> {
        if !input.regenerate {
            let slug = input.project_slug.clone();
            let date = input.report_date.clone();
            if let Some(existing) = self
                .with_conn(move |conn| reports::get_daily_report(conn, &slug, &date))
                .await?
            {
                return Ok((existing, false));
            }
        }
        let att_input = CreateAttachment {
            project_slug: input.project_slug.clone(),
            uploader_id: bridge_core::SYSTEM_AUTHOR_ID.to_string(),
            filename: format!("daily-report-{}.md", input.report_date),
            content_type: "text/markdown".to_string(),
            data: input.markdown.clone().into_bytes(),
        };
        let att_input = tokio::task::spawn_blocking(move || masked(att_input))
            .await
            .map_err(|err| storage_err("join report attachment masking", err))?;
        let prepared = attachments::prepare_attachment(&att_input)?;
        let max_total = self.max_attachment_storage_bytes();
        let adding = prepared.meta.size_bytes;

        self.with_conn(move |conn| attachments::ensure_quota(conn, adding, max_total))
            .await?;

        if let Some(dir) = self.attachment_dir.clone() {
            let id = prepared.meta.id.clone();
            let data = att_input.data;
            let write_dir = dir.clone();
            let tmp_path = tokio::task::spawn_blocking(move || {
                attachments::write_blob_temp(&write_dir, &id, &data)
            })
            .await
            .map_err(|err| storage_err("join report blob writer", err))??;

            let commit_dir = dir.clone();
            let commit_tmp = tmp_path.clone();
            let res = self
                .with_conn(move |conn| {
                    reports::save_daily_report(
                        conn,
                        &input,
                        prepared,
                        &[],
                        Some((&commit_tmp, &commit_dir)),
                        max_total,
                    )
                })
                .await;
            // Remove the temp file if the tx returned early (existing row) or errored.
            if matches!(res, Err(_) | Ok((_, false))) {
                let _ = tokio::task::spawn_blocking(move || {
                    let _ = std::fs::remove_file(tmp_path);
                })
                .await;
            }
            return res;
        }

        let data = att_input.data;
        self.with_conn(move |conn| {
            reports::save_daily_report(conn, &input, prepared, &data, None, max_total)
        })
        .await
    }

    async fn set_daily_report_message(
        &self,
        attachment_id: &str,
        message_seq: i64,
    ) -> BridgeResult<()> {
        let id = attachment_id.to_string();
        self.with_conn(move |conn| reports::set_daily_report_message(conn, &id, message_seq))
            .await
    }

    async fn list_items_merged_between(
        &self,
        project_slug: &str,
        since_iso: &str,
        until_iso: &str,
    ) -> BridgeResult<Vec<WorkItem>> {
        let slug = project_slug.to_string();
        let since = since_iso.to_string();
        let until = until_iso.to_string();
        self.with_conn(move |conn| reports::list_items_merged_between(conn, &slug, &since, &until))
            .await
    }

    async fn goal_scope_keys(&self, goal_id: &str) -> BridgeResult<Vec<String>> {
        let goal_id = goal_id.to_string();
        self.with_conn(move |conn| claim_guards::goal_scope_keys(conn, &goal_id))
            .await
    }

    async fn goal_budget_spent(
        &self,
        project_slug: &str,
        scope_key: &str,
        waiting_scopes: Vec<String>,
    ) -> BridgeResult<bool> {
        let project = project_slug.to_string();
        let scope = scope_key.to_string();
        self.with_conn(move |conn| {
            claim_guards::goal_budget_spent(conn, &project, &scope, &waiting_scopes)
        })
        .await
    }

    async fn ensure_goal_thread(
        &self,
        goal_id: &str,
        req: CreateThread,
    ) -> BridgeResult<(ForumThread, bool)> {
        let req = mask_agent_text(req);
        let gid = goal_id.to_string();
        let (thread, created) = self
            .with_conn(move |conn| goal_checkins::ensure_goal_thread(conn, &gid, &req))
            .await?;
        if created {
            self.emit(HubEvent::ThreadUpdated(thread.clone()));
            self.emit(HubEvent::GoalUpdated {
                project_slug: thread.project_slug.clone(),
                goal_id: goal_id.trim().to_string(),
            });
        }
        Ok((thread, created))
    }

    async fn create_goal_checkin(
        &self,
        input: bridge_core::CreateGoalCheckin,
    ) -> BridgeResult<Option<bridge_core::GoalCheckin>> {
        let input = masked(input);
        self.with_conn(move |conn| goal_checkins::create_goal_checkin(conn, &input))
            .await
    }

    async fn finalize_goal_checkin(
        &self,
        input: bridge_core::FinalizeGoalCheckin,
    ) -> BridgeResult<
        Option<(
            bridge_core::GoalCheckin,
            bridge_core::Goal,
            Option<bridge_core::GoalEvidence>,
        )>,
    > {
        let input = masked(input);
        let Some(outcome) = self
            .with_conn(move |conn| goal_checkins::finalize_goal_checkin(conn, &input))
            .await?
        else {
            return Ok(None);
        };
        for card in outcome.cancelled_cards {
            self.emit(HubEvent::ApprovalUpdated(card));
        }
        if let Some(ref ev) = outcome.evidence {
            self.emit(HubEvent::GoalEvidenceRecorded {
                project_slug: ev.project_slug.clone(),
                goal_id: ev.goal_id.clone(),
                evidence_id: ev.id.clone(),
                source: ev.source,
            });
        }
        if outcome.evidence.is_some()
            || matches!(
                outcome.goal.status,
                bridge_core::GoalStatus::Paused | bridge_core::GoalStatus::Stalled
            )
        {
            self.emit(HubEvent::GoalUpdated {
                project_slug: outcome.goal.project_slug.clone(),
                goal_id: outcome.goal.id.clone(),
            });
        }
        Ok(Some((outcome.checkin, outcome.goal, outcome.evidence)))
    }

    async fn attach_goal_checkin_message(
        &self,
        checkin_id: &str,
        thread_id: Option<&str>,
        message_seq: Option<i64>,
        decision_id: Option<String>,
    ) -> BridgeResult<bridge_core::GoalCheckin> {
        let cid = checkin_id.to_string();
        let tid = thread_id.map(ToString::to_string);
        self.with_conn(move |conn| {
            goal_checkins::attach_goal_checkin_message(
                conn,
                &cid,
                tid.as_deref(),
                message_seq,
                decision_id.as_deref(),
            )
        })
        .await
    }

    async fn list_goal_meeting_configs(
        &self,
        goal_id: &str,
    ) -> BridgeResult<Vec<bridge_core::GoalMeetingConfig>> {
        let gid = goal_id.to_string();
        self.with_conn(move |conn| goal_meetings::list_goal_meeting_configs(conn, &gid))
            .await
    }

    async fn get_goal_meeting_config(
        &self,
        config_id: &str,
    ) -> BridgeResult<Option<bridge_core::GoalMeetingConfig>> {
        let cid = config_id.to_string();
        self.with_conn(move |conn| goal_meetings::get_goal_meeting_config(conn, &cid))
            .await
    }

    async fn upsert_goal_meeting_config(
        &self,
        input: bridge_core::UpsertGoalMeetingConfig,
    ) -> BridgeResult<bridge_core::GoalMeetingConfig> {
        let input = mask_agent_text(input);
        let (project_slug, config) = self
            .with_conn(move |conn| goal_meetings::upsert_goal_meeting_config(conn, &input))
            .await?;
        self.emit(HubEvent::GoalUpdated {
            project_slug,
            goal_id: config.goal_id.clone(),
        });
        Ok(config)
    }

    async fn delete_goal_meeting_config(
        &self,
        goal_id: &str,
        config_id: &str,
    ) -> BridgeResult<bool> {
        let gid = goal_id.to_string();
        let cid = config_id.to_string();
        let (project_slug, removed) = self
            .with_conn(move |conn| goal_meetings::delete_goal_meeting_config(conn, &gid, &cid))
            .await?;
        if removed {
            self.emit(HubEvent::GoalUpdated {
                project_slug,
                goal_id: goal_id.trim().to_string(),
            });
        }
        Ok(removed)
    }

    async fn list_enabled_goal_meeting_configs(
        &self,
    ) -> BridgeResult<Vec<(bridge_core::Goal, bridge_core::GoalMeetingConfig)>> {
        self.with_conn(|conn| goal_meetings::list_enabled_goal_meeting_configs(conn))
            .await
    }

    async fn create_goal_meeting(
        &self,
        input: bridge_core::CreateGoalMeeting,
    ) -> BridgeResult<Option<bridge_core::GoalMeeting>> {
        let input = mask_agent_text(input);
        let created = self
            .with_conn(move |conn| goal_meetings::create_goal_meeting(conn, &input))
            .await?;
        if let Some(ref meeting) = created {
            self.emit(HubEvent::GoalUpdated {
                project_slug: meeting.project_slug.clone(),
                goal_id: meeting.goal_id.clone(),
            });
        }
        Ok(created)
    }

    async fn get_goal_meeting(
        &self,
        meeting_id: &str,
    ) -> BridgeResult<Option<bridge_core::GoalMeeting>> {
        let mid = meeting_id.to_string();
        self.with_conn(move |conn| goal_meetings::get_goal_meeting(conn, &mid))
            .await
    }

    async fn list_goal_meetings(
        &self,
        goal_id: &str,
        limit: usize,
    ) -> BridgeResult<Vec<bridge_core::GoalMeeting>> {
        let gid = goal_id.to_string();
        self.with_conn(move |conn| goal_meetings::list_goal_meetings(conn, &gid, limit))
            .await
    }

    async fn list_active_goal_meetings(&self) -> BridgeResult<Vec<bridge_core::GoalMeeting>> {
        self.with_conn(|conn| goal_meetings::list_active_goal_meetings(conn))
            .await
    }

    async fn last_goal_meeting_completed_at(&self, goal_id: &str) -> BridgeResult<Option<String>> {
        let gid = goal_id.to_string();
        self.with_conn(move |conn| goal_meetings::last_goal_meeting_completed_at(conn, &gid))
            .await
    }

    async fn advance_goal_meeting(
        &self,
        meeting_id: &str,
        patch: bridge_core::AdvanceGoalMeeting,
    ) -> BridgeResult<bridge_core::GoalMeeting> {
        let patch = mask_agent_text(patch);
        let mid = meeting_id.to_string();
        let meeting = self
            .with_conn(move |conn| goal_meetings::advance_goal_meeting(conn, &mid, &patch))
            .await?;
        self.emit(HubEvent::GoalUpdated {
            project_slug: meeting.project_slug.clone(),
            goal_id: meeting.goal_id.clone(),
        });
        Ok(meeting)
    }

    async fn finalize_goal_meeting(
        &self,
        meeting_id: &str,
        recap: bridge_core::GoalMeetingRecap,
        recap_message_seq: Option<i64>,
    ) -> BridgeResult<bridge_core::GoalMeeting> {
        let recap = mask_agent_text(recap);
        let mid = meeting_id.to_string();
        let (meeting, transitioned_from_active) = self
            .with_conn(move |conn| {
                goal_meetings::finalize_goal_meeting(conn, &mid, &recap, recap_message_seq)
            })
            .await?;
        self.emit(HubEvent::GoalUpdated {
            project_slug: meeting.project_slug.clone(),
            goal_id: meeting.goal_id.clone(),
        });
        if transitioned_from_active {
            let recap_ref = meeting.recap.as_ref();
            self.emit(HubEvent::GoalEvent {
                project_slug: meeting.project_slug.clone(),
                goal_id: meeting.goal_id.clone(),
                event_kind: "meeting_completed".to_string(),
                payload: serde_json::json!({
                    "meeting_id": meeting.id,
                    "title": meeting.title,
                    "config_id": meeting.config_id,
                    "trigger_kind": meeting.trigger_kind,
                    "turns_taken": meeting.turns_taken,
                    "recap_message_seq": meeting.recap_message_seq,
                    "transcript_thread_id": meeting.transcript_thread_id,
                    "summary": recap_ref.map_or("", |r| r.summary.as_str()),
                    "decisions_count": recap_ref.map_or(0, |r| r.decisions.len()),
                    "tasks_created_count": recap_ref.map_or(0, |r| r.tasks_created.len()),
                    "blockers_count": recap_ref.map_or(0, |r| r.blockers.len()),
                    "needs_human_count": recap_ref.map_or(0, |r| r.needs_human.len()),
                }),
            });
        }
        Ok(meeting)
    }

    async fn cancel_goal_meeting(
        &self,
        meeting_id: &str,
        error: Option<&str>,
    ) -> BridgeResult<bridge_core::GoalMeeting> {
        let mid = meeting_id.to_string();
        let err_owned = error.map(|s| mask_agent_text(s.to_string()));
        let meeting = self
            .with_conn(move |conn| {
                goal_meetings::cancel_goal_meeting(conn, &mid, err_owned.as_deref())
            })
            .await?;
        self.emit(HubEvent::GoalUpdated {
            project_slug: meeting.project_slug.clone(),
            goal_id: meeting.goal_id.clone(),
        });
        Ok(meeting)
    }

    async fn create_goal_step_submission(
        &self,
        input: bridge_core::SubmitGoalStep,
    ) -> BridgeResult<bridge_core::GoalStepSubmission> {
        let input = mask_agent_text(input);
        let outcome = self
            .with_conn(move |conn| goal_meetings::create_goal_step_submission(conn, &input))
            .await?;
        if let Some(posted) = outcome.posted_message
            && posted.is_new
        {
            self.emit(HubEvent::MessagePosted(posted.message));
            if let Some(updated_thread) = posted.updated_thread {
                self.emit(HubEvent::ThreadUpdated(updated_thread));
            }
        }
        if let Some(card) = outcome.created_approval {
            self.emit(HubEvent::ApprovalUpdated(card));
            self.emit(HubEvent::GoalUpdated {
                project_slug: outcome.submission.project_slug.clone(),
                goal_id: outcome.submission.goal_id.clone(),
            });
            self.emit(HubEvent::GoalEvent {
                project_slug: outcome.submission.project_slug.clone(),
                goal_id: outcome.submission.goal_id.clone(),
                event_kind: "step_submitted".to_string(),
                payload: serde_json::json!({
                    "submission_id": outcome.submission.id,
                    "checklist_item_id": outcome.submission.checklist_item_id,
                    "submitted_by": outcome.submission.submitted_by,
                    "approval_id": outcome.submission.approval_id,
                }),
            });
        }
        Ok(outcome.submission)
    }

    async fn list_goal_step_submissions(
        &self,
        goal_id: &str,
        status: Option<bridge_core::GoalStepSubmissionStatus>,
    ) -> BridgeResult<Vec<bridge_core::GoalStepSubmission>> {
        let gid = goal_id.to_string();
        self.with_conn(move |conn| goal_meetings::list_goal_step_submissions(conn, &gid, status))
            .await
    }

    async fn list_unapplied_goal_step_signoff_decisions(&self) -> BridgeResult<Vec<String>> {
        self.with_conn(|conn| goal_meetings::list_unapplied_goal_step_signoff_decisions(conn))
            .await
    }

    async fn apply_goal_step_signoff_decision(
        &self,
        approval_id: &str,
    ) -> BridgeResult<Option<bridge_core::GoalStepDecisionOutcome>> {
        let aid = approval_id.to_string();
        let Some((outcome, evidence)) = self
            .with_conn(move |conn| goal_meetings::apply_goal_step_signoff_decision(conn, &aid))
            .await?
        else {
            return Ok(None);
        };
        if let Some(ev) = evidence {
            self.emit(HubEvent::GoalEvidenceRecorded {
                project_slug: ev.project_slug,
                goal_id: ev.goal_id,
                evidence_id: ev.id,
                source: ev.source,
            });
        }
        self.emit(HubEvent::GoalUpdated {
            project_slug: outcome.goal.project_slug.clone(),
            goal_id: outcome.goal.id.clone(),
        });
        Ok(Some(outcome))
    }

    async fn upsert_goal_experiment(
        &self,
        input: bridge_core::UpsertGoalExperiment,
    ) -> BridgeResult<bridge_core::GoalExperiment> {
        let input = mask_agent_text(input);
        let experiment = self
            .with_conn(move |conn| goal_meetings::upsert_goal_experiment(conn, &input))
            .await?;
        self.emit(HubEvent::GoalUpdated {
            project_slug: experiment.project_slug.clone(),
            goal_id: experiment.goal_id.clone(),
        });
        Ok(experiment)
    }

    async fn list_goal_experiments(
        &self,
        goal_id: &str,
        status: Option<bridge_core::GoalExperimentStatus>,
        limit: usize,
    ) -> BridgeResult<Vec<bridge_core::GoalExperiment>> {
        let gid = goal_id.to_string();
        self.with_conn(move |conn| goal_meetings::list_goal_experiments(conn, &gid, status, limit))
            .await
    }

    async fn get_goal_experiment(
        &self,
        experiment_id: &str,
    ) -> BridgeResult<Option<bridge_core::GoalExperiment>> {
        let eid = experiment_id.to_string();
        self.with_conn(move |conn| goal_meetings::get_goal_experiment(conn, &eid))
            .await
    }

    async fn list_budget_paused_goals_due_for_daily_resume(
        &self,
        today_utc_date: &str,
    ) -> BridgeResult<Vec<bridge_core::Goal>> {
        let today = today_utc_date.to_string();
        self.with_conn(move |conn| {
            goal_meetings::list_budget_paused_goals_due_for_daily_resume(conn, &today)
        })
        .await
    }

    async fn auto_resume_budget_paused_goal(
        &self,
        goal_id: &str,
        today_utc_date: &str,
    ) -> BridgeResult<Option<bridge_core::Goal>> {
        let gid = goal_id.to_string();
        let today = today_utc_date.to_string();
        let Some((goal, cancelled_cards)) = self
            .with_conn(move |conn| {
                goal_meetings::auto_resume_budget_paused_goal(conn, &gid, &today)
            })
            .await?
        else {
            return Ok(None);
        };
        for card in cancelled_cards {
            self.emit(HubEvent::ApprovalUpdated(card));
        }
        self.emit(HubEvent::GoalUpdated {
            project_slug: goal.project_slug.clone(),
            goal_id: goal.id.clone(),
        });
        Ok(Some(goal))
    }

    async fn get_user_profile(&self, handle: &str) -> BridgeResult<Option<UserProfile>> {
        let handle = handle.to_string();
        self.with_conn(move |conn| profiles::get_user_profile(conn, &handle))
            .await
    }

    async fn list_user_profiles(&self) -> BridgeResult<Vec<UserProfile>> {
        self.with_conn(|conn| profiles::list_user_profiles(conn))
            .await
    }

    async fn get_user_avatar(&self, handle: &str) -> BridgeResult<Option<StoredUserAvatar>> {
        let handle = handle.to_string();
        self.with_conn(move |conn| profiles::get_user_avatar(conn, &handle))
            .await
    }

    async fn upsert_user_profile(
        &self,
        handle: &str,
        member_id: Option<&str>,
        input: UpsertUserProfile,
    ) -> BridgeResult<UserProfile> {
        let handle = handle.to_string();
        let member_id = member_id.map(ToString::to_string);
        let profile = self
            .with_conn(move |conn| {
                profiles::upsert_user_profile(conn, &handle, member_id.as_deref(), &input)
            })
            .await?;
        self.emit(HubEvent::UserProfileUpdated(profile.clone()));
        Ok(profile)
    }

    async fn create_subagent(&self, input: CreateSubagentTask) -> BridgeResult<SubagentTask> {
        let input = mask_agent_text(input);
        let created = self
            .with_conn(move |conn| subagents::create_subagent(conn, &input))
            .await?;
        self.emit(HubEvent::SubagentUpdated(created.clone()));
        Ok(created)
    }

    async fn get_subagent(&self, id: &str) -> BridgeResult<Option<SubagentTask>> {
        let id = id.to_string();
        self.with_conn(move |conn| subagents::get_subagent(conn, &id))
            .await
    }

    async fn get_subagent_by_channel(&self, channel: &str) -> BridgeResult<Option<SubagentTask>> {
        let channel = channel.to_string();
        self.with_conn(move |conn| subagents::get_subagent_by_channel(conn, &channel))
            .await
    }

    async fn list_subagents(&self, filter: SubagentFilter) -> BridgeResult<Vec<SubagentTask>> {
        self.with_conn(move |conn| subagents::list_subagents(conn, &filter))
            .await
    }

    async fn update_subagent(
        &self,
        id: &str,
        patch: UpdateSubagentTask,
    ) -> BridgeResult<SubagentTask> {
        let id = id.to_string();
        let patch = mask_agent_text(patch);
        let updated = self
            .with_conn(move |conn| subagents::update_subagent(conn, &id, &patch))
            .await?;
        self.emit(HubEvent::SubagentUpdated(updated.clone()));
        Ok(updated)
    }

    async fn cancel_subagent(
        &self,
        id: &str,
        cancelled_by: &str,
        reason: Option<&str>,
    ) -> BridgeResult<SubagentTask> {
        let id = id.to_string();
        let actor = cancelled_by.to_string();
        let masked_reason = reason.map(|r| {
            if bridge_core::request_by_person() {
                r.to_string()
            } else {
                bridge_core::redact_secrets(r)
            }
        });
        let (subagent, cancelled_run, subagent_changed) = self
            .with_conn(move |conn| {
                subagents::cancel_subagent(conn, &id, &actor, masked_reason.as_deref())
            })
            .await?;
        if let Some(run) = cancelled_run {
            self.emit(HubEvent::RunUpdated(run));
        }
        if subagent_changed {
            self.emit(HubEvent::SubagentUpdated(subagent.clone()));
        }
        Ok(subagent)
    }

    async fn count_active_subagents_for_parent(
        &self,
        parent_run_id: Option<&str>,
        parent_agent_id: &str,
    ) -> BridgeResult<usize> {
        let parent_run_id = parent_run_id.map(ToString::to_string);
        let parent_agent_id = parent_agent_id.to_string();
        self.with_conn(move |conn| {
            subagents::count_active_subagents_for_parent(
                conn,
                parent_run_id.as_deref(),
                &parent_agent_id,
            )
        })
        .await
    }

    // --- Project memories ---

    async fn create_memory(
        &self,
        input: bridge_core::CreateProjectMemory,
    ) -> BridgeResult<bridge_core::ProjectMemory> {
        let (created, demoted_ids) = self
            .with_conn(move |conn| memories::create_memory(conn, &input))
            .await?;
        for demoted_id in demoted_ids {
            self.emit(HubEvent::MemoryUpdated {
                project_slug: created.project_slug.clone(),
                memory_id: demoted_id,
            });
        }
        self.emit(HubEvent::MemoryUpdated {
            project_slug: created.project_slug.clone(),
            memory_id: created.id.clone(),
        });
        Ok(created)
    }

    async fn get_memory(&self, id: &str) -> BridgeResult<Option<bridge_core::ProjectMemory>> {
        let id = id.to_string();
        self.with_conn(move |conn| memories::get_memory(conn, &id))
            .await
    }

    async fn get_memory_by_slug(
        &self,
        project_slug: &str,
        slug: &str,
    ) -> BridgeResult<Option<bridge_core::ProjectMemory>> {
        let project_slug = project_slug.to_string();
        let slug = slug.to_string();
        self.with_conn(move |conn| memories::get_memory_by_slug(conn, &project_slug, &slug))
            .await
    }

    async fn list_memories(
        &self,
        filter: bridge_core::MemoryFilter,
    ) -> BridgeResult<Vec<bridge_core::ProjectMemory>> {
        self.with_conn(move |conn| memories::list_memories(conn, &filter))
            .await
    }

    async fn update_memory(
        &self,
        id: &str,
        patch: bridge_core::UpdateProjectMemory,
    ) -> BridgeResult<bridge_core::ProjectMemory> {
        let id = id.to_string();
        let (updated, demoted_ids) = self
            .with_conn(move |conn| memories::update_memory(conn, &id, &patch))
            .await?;
        for demoted_id in demoted_ids {
            self.emit(HubEvent::MemoryUpdated {
                project_slug: updated.project_slug.clone(),
                memory_id: demoted_id,
            });
        }
        self.emit(HubEvent::MemoryUpdated {
            project_slug: updated.project_slug.clone(),
            memory_id: updated.id.clone(),
        });
        Ok(updated)
    }

    async fn delete_memory(&self, id: &str) -> BridgeResult<String> {
        let id_owned = id.to_string();
        let id_for_event = id_owned.clone();
        let project_slug = self
            .with_conn(move |conn| memories::delete_memory(conn, &id_owned))
            .await?;
        self.emit(HubEvent::MemoryDeleted {
            project_slug: project_slug.clone(),
            memory_id: id_for_event,
        });
        Ok(project_slug)
    }

    async fn list_memory_concepts(&self, project_slug: &str) -> BridgeResult<Vec<String>> {
        let project_slug = project_slug.to_string();
        self.with_conn(move |conn| memories::list_memory_concepts(conn, &project_slug))
            .await
    }

    async fn search_memories_fts(
        &self,
        project_slug: &str,
        query: &str,
        recall_modes: &[bridge_core::MemoryRecallMode],
        agent_id: Option<&str>,
        mode: Option<bridge_core::SkillMode>,
        limit: usize,
    ) -> BridgeResult<Vec<(bridge_core::ProjectMemory, f64)>> {
        let project_slug = project_slug.to_string();
        let query = query.to_string();
        let recall_modes = recall_modes.to_vec();
        let agent_id = agent_id.map(ToString::to_string);
        self.with_conn(move |conn| {
            memories::search_memories_fts(
                conn,
                &project_slug,
                &query,
                &recall_modes,
                agent_id.as_deref(),
                mode,
                limit,
            )
        })
        .await
    }

    async fn upsert_memory_embedding(
        &self,
        record: bridge_core::MemoryEmbeddingRecord,
    ) -> BridgeResult<()> {
        self.with_conn(move |conn| memories::upsert_memory_embedding(conn, &record))
            .await
    }

    async fn list_memory_embeddings(
        &self,
        project_slug: &str,
    ) -> BridgeResult<Vec<bridge_core::MemoryEmbeddingRecord>> {
        let project_slug = project_slug.to_string();
        self.with_conn(move |conn| memories::list_memory_embeddings(conn, &project_slug))
            .await
    }

    async fn list_stale_memories_for_embedding(
        &self,
        project_slug: &str,
        provider: &str,
        model: &str,
        limit: usize,
    ) -> BridgeResult<Vec<bridge_core::ProjectMemory>> {
        let project_slug = project_slug.to_string();
        let provider = provider.to_string();
        let model = model.to_string();
        self.with_conn(move |conn| {
            memories::list_stale_memories_for_embedding(
                conn,
                &project_slug,
                &provider,
                &model,
                limit,
            )
        })
        .await
    }

    async fn delete_memory_embedding(&self, memory_id: &str) -> BridgeResult<()> {
        let memory_id = memory_id.to_string();
        self.with_conn(move |conn| memories::delete_memory_embedding(conn, &memory_id))
            .await
    }

    async fn get_memory_settings(
        &self,
        project_slug: &str,
    ) -> BridgeResult<bridge_core::ProjectMemorySettings> {
        let project_slug = project_slug.to_string();
        self.with_conn(move |conn| memories::get_memory_settings(conn, &project_slug))
            .await
    }

    async fn upsert_memory_settings(
        &self,
        project_slug: &str,
        patch: bridge_core::UpdateProjectMemorySettings,
    ) -> BridgeResult<bridge_core::ProjectMemorySettings> {
        let project_slug = project_slug.to_string();
        self.with_conn(move |conn| memories::upsert_memory_settings(conn, &project_slug, &patch))
            .await
    }

    async fn record_memory_recalls(
        &self,
        entries: Vec<bridge_core::RecordMemoryRecall>,
    ) -> BridgeResult<Vec<bridge_core::MemoryRecallLogEntry>> {
        self.with_conn(move |conn| memories::record_memory_recalls(conn, &entries))
            .await
    }

    async fn list_run_memory_recalls(
        &self,
        run_id: &str,
    ) -> BridgeResult<Vec<bridge_core::MemoryRecallLogEntry>> {
        let run_id = run_id.to_string();
        self.with_conn(move |conn| memories::list_run_memory_recalls(conn, &run_id))
            .await
    }

    async fn upsert_repo_memory_override(
        &self,
        input: bridge_core::UpsertRepoMemoryOverride,
    ) -> BridgeResult<bridge_core::RepoMemoryOverride> {
        let ov = self
            .with_conn(move |conn| memories::upsert_repo_memory_override(conn, &input))
            .await?;
        let memory_id = memories::repo_override_memory_id(&ov.project_slug, &ov.repo_path);
        self.emit(HubEvent::MemoryUpdated {
            project_slug: ov.project_slug.clone(),
            memory_id,
        });
        Ok(ov)
    }

    async fn list_repo_memory_overrides(
        &self,
        project_slug: &str,
    ) -> BridgeResult<Vec<bridge_core::RepoMemoryOverride>> {
        let project_slug = project_slug.to_string();
        self.with_conn(move |conn| memories::list_repo_memory_overrides(conn, &project_slug))
            .await
    }

    async fn delete_repo_memory_override(
        &self,
        project_slug: &str,
        repo_path: &str,
    ) -> BridgeResult<bool> {
        let slug = project_slug.trim().to_ascii_lowercase();
        let path = repo_path.trim().to_string();
        let slug_for_conn = slug.clone();
        let path_for_conn = path.clone();
        let deleted = self
            .with_conn(move |conn| {
                memories::delete_repo_memory_override(conn, &slug_for_conn, &path_for_conn)
            })
            .await?;
        if deleted {
            let memory_id = memories::repo_override_memory_id(&slug, &path);
            self.emit(HubEvent::MemoryUpdated {
                project_slug: slug,
                memory_id,
            });
        }
        Ok(deleted)
    }

    // --- Context lifecycle hooks ---

    async fn record_hook_traces(
        &self,
        entries: &[bridge_core::RecordHookTrace],
    ) -> BridgeResult<Vec<bridge_core::HookExecutionTrace>> {
        let owned = entries.to_vec();
        self.with_conn(move |conn| context_hooks::record_hook_traces(conn, &owned))
            .await
    }

    async fn list_run_hook_traces(
        &self,
        run_id: &str,
    ) -> BridgeResult<Vec<bridge_core::HookExecutionTrace>> {
        let run_id = run_id.to_string();
        self.with_conn(move |conn| context_hooks::list_run_hook_traces(conn, &run_id))
            .await
    }

    async fn list_project_hook_settings(
        &self,
        project_slug: &str,
    ) -> BridgeResult<Vec<bridge_core::ProjectHookSetting>> {
        let project_slug = project_slug.to_string();
        self.with_conn(move |conn| context_hooks::list_project_hook_settings(conn, &project_slug))
            .await
    }

    async fn upsert_project_hook_setting(
        &self,
        project_slug: &str,
        hook_id: &str,
        patch: bridge_core::UpdateProjectHookSetting,
    ) -> BridgeResult<bridge_core::ProjectHookSetting> {
        let project_slug = project_slug.to_string();
        let hook_id = hook_id.to_string();
        self.with_conn(move |conn| {
            context_hooks::upsert_project_hook_setting(conn, &project_slug, &hook_id, &patch)
        })
        .await
    }

    async fn delete_project_hook_setting(
        &self,
        project_slug: &str,
        hook_id: &str,
    ) -> BridgeResult<bool> {
        let project_slug = project_slug.to_string();
        let hook_id = hook_id.to_string();
        self.with_conn(move |conn| {
            context_hooks::delete_project_hook_setting(conn, &project_slug, &hook_id)
        })
        .await
    }

    // --- Bridge Flows ---

    async fn list_flows(
        &self,
        project_slug: &str,
        filter: bridge_core::FlowListFilter,
    ) -> BridgeResult<Vec<bridge_core::FlowRecord>> {
        let project_slug = project_slug.to_string();
        self.with_conn(move |conn| flows::list_flows(conn, &project_slug, filter))
            .await
    }

    async fn get_flow(
        &self,
        project_slug: &str,
        flow_id: &str,
    ) -> BridgeResult<Option<bridge_core::FlowRecord>> {
        let project_slug = project_slug.to_string();
        let flow_id = flow_id.to_string();
        self.with_conn(move |conn| flows::get_flow(conn, &project_slug, &flow_id))
            .await
    }

    async fn upsert_flow(
        &self,
        input: bridge_core::UpsertFlowInput,
    ) -> BridgeResult<bridge_core::FlowRecord> {
        let saved = self
            .with_conn(move |conn| flows::upsert_flow(conn, &input))
            .await?;
        self.emit(HubEvent::FlowUpdated(saved.clone()));
        Ok(saved)
    }

    async fn set_flow_enabled(
        &self,
        project_slug: &str,
        flow_id: &str,
        enabled: bool,
    ) -> BridgeResult<bridge_core::FlowRecord> {
        let project_slug = project_slug.to_string();
        let flow_id = flow_id.to_string();
        let updated = self
            .with_conn(move |conn| flows::set_flow_enabled(conn, &project_slug, &flow_id, enabled))
            .await?;
        self.emit(HubEvent::FlowUpdated(updated.clone()));
        Ok(updated)
    }

    async fn delete_flow(&self, project_slug: &str, flow_id: &str) -> BridgeResult<bool> {
        let slug_norm = project_slug.trim().to_ascii_lowercase();
        let id_norm = flow_id.trim().to_string();
        let slug_for_conn = slug_norm.clone();
        let id_for_conn = id_norm.clone();
        let deleted = self
            .with_conn(move |conn| flows::delete_flow(conn, &slug_for_conn, &id_for_conn))
            .await?;
        if deleted {
            self.emit(HubEvent::FlowDeleted {
                project_slug: slug_norm,
                flow_id: id_norm,
            });
        }
        Ok(deleted)
    }

    async fn clone_builtin_flow(
        &self,
        project_slug: &str,
        builtin_id: &str,
        new_name: Option<&str>,
        new_id: Option<&str>,
        created_by: &str,
    ) -> BridgeResult<bridge_core::FlowRecord> {
        let project_slug = project_slug.to_string();
        let builtin_id = builtin_id.to_string();
        let new_name = new_name.map(ToString::to_string);
        let new_id = new_id.map(ToString::to_string);
        let created_by = created_by.to_string();
        let cloned = self
            .with_conn(move |conn| {
                flows::clone_builtin_flow(
                    conn,
                    &project_slug,
                    &builtin_id,
                    new_name.as_deref(),
                    new_id.as_deref(),
                    &created_by,
                )
            })
            .await?;
        self.emit(HubEvent::FlowUpdated(cloned.clone()));
        Ok(cloned)
    }

    async fn list_flow_blocks(
        &self,
        project_slug: &str,
        kind: Option<bridge_core::BlockKind>,
    ) -> BridgeResult<Vec<bridge_core::StoredFlowBlock>> {
        let project_slug = project_slug.to_string();
        self.with_conn(move |conn| flows::list_flow_blocks(conn, &project_slug, kind))
            .await
    }

    async fn get_flow_block(
        &self,
        project_slug: &str,
        block_id: &str,
    ) -> BridgeResult<Option<bridge_core::StoredFlowBlock>> {
        let project_slug = project_slug.to_string();
        let block_id = block_id.to_string();
        self.with_conn(move |conn| flows::get_flow_block(conn, &project_slug, &block_id))
            .await
    }

    async fn upsert_flow_block(
        &self,
        input: bridge_core::UpsertFlowBlockInput,
    ) -> BridgeResult<bridge_core::StoredFlowBlock> {
        let saved = self
            .with_conn(move |conn| flows::upsert_flow_block(conn, &input))
            .await?;
        self.emit(HubEvent::FlowBlockUpdated {
            project_slug: saved.project_slug.clone(),
            block_id: saved.id.clone(),
            kind: saved.kind,
        });
        Ok(saved)
    }

    async fn delete_flow_block(&self, project_slug: &str, block_id: &str) -> BridgeResult<bool> {
        let slug_norm = project_slug.trim().to_ascii_lowercase();
        let id_norm = block_id.trim().to_string();
        let slug_for_conn = slug_norm.clone();
        let id_for_conn = id_norm.clone();
        let deleted_kind = self
            .with_conn(move |conn| flows::delete_flow_block(conn, &slug_for_conn, &id_for_conn))
            .await?;
        if let Some(kind) = deleted_kind {
            self.emit(HubEvent::FlowBlockUpdated {
                project_slug: slug_norm,
                block_id: id_norm,
                kind,
            });
            Ok(true)
        } else {
            Ok(false)
        }
    }

    async fn create_flow_draft(
        &self,
        input: bridge_core::CreateFlowDraftInput,
    ) -> BridgeResult<bridge_core::FlowDraft> {
        let created = self
            .with_conn(move |conn| flows::create_flow_draft(conn, &input))
            .await?;
        self.emit(HubEvent::FlowDraftUpdated(created.clone()));
        Ok(created)
    }

    async fn get_flow_draft(&self, draft_id: &str) -> BridgeResult<Option<bridge_core::FlowDraft>> {
        let draft_id = draft_id.to_string();
        self.with_conn(move |conn| flows::get_flow_draft(conn, &draft_id))
            .await
    }

    async fn list_active_flow_drafts(
        &self,
        project_slug: &str,
    ) -> BridgeResult<Vec<bridge_core::FlowDraft>> {
        let project_slug = project_slug.to_string();
        self.with_conn(move |conn| flows::list_active_flow_drafts(conn, &project_slug))
            .await
    }

    async fn apply_flow_draft_patch(
        &self,
        draft_id: &str,
        base_revision: u64,
        ops: &[bridge_core::FlowPatchOp],
        actor_kind: bridge_core::DraftActorKind,
        actor_id: &str,
    ) -> BridgeResult<(bridge_core::FlowDraft, bridge_core::FlowDraftPatchSummary)> {
        let draft_id = draft_id.to_string();
        let ops = ops.to_vec();
        let actor_id = actor_id.to_string();
        let (draft, summary) = self
            .with_conn(move |conn| {
                flows::apply_flow_draft_patch(
                    conn,
                    &draft_id,
                    base_revision,
                    &ops,
                    actor_kind,
                    &actor_id,
                )
            })
            .await?;
        self.emit(HubEvent::FlowDraftUpdated(draft.clone()));
        Ok((draft, summary))
    }

    async fn update_flow_draft_status(
        &self,
        draft_id: &str,
        status: bridge_core::FlowDraftStatus,
        flow_id: Option<&str>,
    ) -> BridgeResult<bridge_core::FlowDraft> {
        let draft_id = draft_id.to_string();
        let flow_id = flow_id.map(ToString::to_string);
        let updated = self
            .with_conn(move |conn| {
                flows::update_flow_draft_status(conn, &draft_id, status, flow_id.as_deref())
            })
            .await?;
        self.emit(HubEvent::FlowDraftUpdated(updated.clone()));
        Ok(updated)
    }

    async fn set_flow_draft_thread_id(
        &self,
        draft_id: &str,
        thread_id: &str,
    ) -> BridgeResult<bridge_core::FlowDraft> {
        let draft_id = draft_id.to_string();
        let thread_id = thread_id.to_string();
        let updated = self
            .with_conn(move |conn| flows::set_flow_draft_thread_id(conn, &draft_id, &thread_id))
            .await?;
        self.emit(HubEvent::FlowDraftUpdated(updated.clone()));
        Ok(updated)
    }

    async fn create_flow_run(
        &self,
        input: bridge_core::CreateFlowRunInput,
    ) -> BridgeResult<bridge_core::FlowRun> {
        let created = self
            .with_conn(move |conn| flows::create_flow_run(conn, &input))
            .await?;
        self.emit(HubEvent::FlowRunUpdated(created.clone()));
        Ok(created)
    }

    async fn update_flow_run(
        &self,
        run_id: &str,
        patch: bridge_core::UpdateFlowRunInput,
    ) -> BridgeResult<bridge_core::FlowRun> {
        let run_id = run_id.to_string();
        let updated = self
            .with_conn(move |conn| flows::update_flow_run(conn, &run_id, &patch))
            .await?;
        self.emit(HubEvent::FlowRunUpdated(updated.clone()));
        Ok(updated)
    }

    async fn list_flow_runs(
        &self,
        filter: bridge_core::FlowRunFilter,
    ) -> BridgeResult<Vec<bridge_core::FlowRun>> {
        self.with_conn(move |conn| flows::list_flow_runs(conn, &filter))
            .await
    }

    async fn get_flow_run_with_events(
        &self,
        run_id: &str,
    ) -> BridgeResult<Option<bridge_core::FlowRunWithEvents>> {
        let run_id = run_id.to_string();
        self.with_conn(move |conn| flows::get_flow_run_with_events(conn, &run_id))
            .await
    }

    async fn append_flow_step_event(
        &self,
        input: bridge_core::AppendFlowStepEventInput,
    ) -> BridgeResult<bridge_core::FlowStepEvent> {
        let (event, project_slug, flow_id) = self
            .with_conn(move |conn| flows::append_flow_step_event(conn, &input))
            .await?;
        self.emit(HubEvent::FlowStepEventRecorded {
            project_slug,
            flow_id,
            event: event.clone(),
        });
        Ok(event)
    }

    async fn set_flow_run_debug_thread(
        &self,
        run_id: &str,
        thread_id: &str,
    ) -> BridgeResult<bridge_core::FlowRun> {
        let run_id = run_id.to_string();
        let thread_id = thread_id.to_string();
        let updated = self
            .with_conn(move |conn| flows::set_flow_run_debug_thread(conn, &run_id, &thread_id))
            .await?;
        self.emit(HubEvent::FlowRunUpdated(updated.clone()));
        Ok(updated)
    }

    async fn build_flow_run_debug_context(
        &self,
        run_id: &str,
        step_id: Option<&str>,
    ) -> BridgeResult<bridge_core::FlowDebugContext> {
        let run_id = run_id.to_string();
        let step_id = step_id.map(ToString::to_string);
        self.with_conn(move |conn| {
            flows::build_flow_run_debug_context(conn, &run_id, step_id.as_deref())
        })
        .await
    }

    async fn get_flow_trigger_state(
        &self,
        flow_id: &str,
        trigger_key: &str,
    ) -> BridgeResult<Option<bridge_core::FlowTriggerState>> {
        let flow_id = flow_id.to_string();
        let trigger_key = trigger_key.to_string();
        self.with_conn(move |conn| flows::get_flow_trigger_state(conn, &flow_id, &trigger_key))
            .await
    }

    async fn upsert_flow_trigger_state(
        &self,
        state: bridge_core::FlowTriggerState,
    ) -> BridgeResult<bridge_core::FlowTriggerState> {
        self.with_conn(move |conn| flows::upsert_flow_trigger_state(conn, &state))
            .await
    }

    async fn has_fired_flow_dedupe_key(
        &self,
        flow_id: &str,
        dedupe_key: &str,
    ) -> BridgeResult<bool> {
        let flow_id = flow_id.to_string();
        let dedupe_key = dedupe_key.to_string();
        self.with_conn(move |conn| flows::has_fired_flow_dedupe_key(conn, &flow_id, &dedupe_key))
            .await
    }

    async fn count_needs_you_flows(
        &self,
        project_slug: Option<&str>,
    ) -> BridgeResult<bridge_core::FlowNeedsYouCounts> {
        let project_slug = project_slug.map(ToString::to_string);
        self.with_conn(move |conn| flows::count_needs_you_flows(conn, project_slug.as_deref()))
            .await
    }

    async fn get_flow_daily_usage(
        &self,
        project_slug: &str,
        flow_id: &str,
    ) -> BridgeResult<bridge_core::FlowUsageSummary> {
        let project_slug = project_slug.to_string();
        let flow_id = flow_id.to_string();
        self.with_conn(move |conn| flows::get_flow_daily_usage(conn, &project_slug, &flow_id))
            .await
    }

    async fn get_last_real_trigger_event(
        &self,
        project_slug: &str,
        flow_id: &str,
        trigger_id: &str,
    ) -> BridgeResult<Option<bridge_core::FlowLastTriggerEvent>> {
        let project_slug = project_slug.to_string();
        let flow_id = flow_id.to_string();
        let trigger_id = trigger_id.to_string();
        self.with_conn(move |conn| {
            flows::get_last_real_trigger_event(conn, &project_slug, &flow_id, &trigger_id)
        })
        .await
    }

    async fn append_flow_step_trace(
        &self,
        run_id: &str,
        step_id: &str,
        entry: serde_json::Value,
    ) -> BridgeResult<()> {
        let run_id_owned = run_id.to_string();
        let step_id_owned = step_id.to_string();
        let (project_slug, flow_id, redacted_entry) = self
            .with_conn(move |conn| {
                flows::append_flow_step_trace(conn, &run_id_owned, &step_id_owned, &entry)
            })
            .await?;
        self.emit(HubEvent::FlowStepTraceAppended {
            project_slug,
            flow_id,
            run_id: run_id.trim().to_string(),
            step_id: step_id.trim().to_string(),
            entry: redacted_entry,
        });
        Ok(())
    }

    async fn create_flow_fix_proposal(
        &self,
        input: bridge_core::CreateFlowFixProposalInput,
    ) -> BridgeResult<bridge_core::FlowFixProposal> {
        let created = self
            .with_conn(move |conn| flows::create_flow_fix_proposal(conn, &input))
            .await?;
        self.emit(HubEvent::FlowFixProposalUpdated(created.clone()));
        Ok(created)
    }

    async fn get_flow_fix_proposal(
        &self,
        proposal_id: &str,
    ) -> BridgeResult<Option<bridge_core::FlowFixProposal>> {
        let proposal_id = proposal_id.to_string();
        self.with_conn(move |conn| flows::get_flow_fix_proposal(conn, &proposal_id))
            .await
    }

    async fn list_flow_fix_proposals(
        &self,
        project_slug: &str,
        flow_id: Option<&str>,
        run_id: Option<&str>,
    ) -> BridgeResult<Vec<bridge_core::FlowFixProposal>> {
        let project_slug = project_slug.to_string();
        let flow_id = flow_id.map(ToString::to_string);
        let run_id = run_id.map(ToString::to_string);
        self.with_conn(move |conn| {
            flows::list_flow_fix_proposals(
                conn,
                &project_slug,
                flow_id.as_deref(),
                run_id.as_deref(),
            )
        })
        .await
    }

    async fn update_flow_fix_proposal(
        &self,
        proposal_id: &str,
        patch: bridge_core::UpdateFlowFixProposalInput,
    ) -> BridgeResult<bridge_core::FlowFixProposal> {
        let proposal_id = proposal_id.to_string();
        let updated = self
            .with_conn(move |conn| flows::update_flow_fix_proposal(conn, &proposal_id, &patch))
            .await?;
        self.emit(HubEvent::FlowFixProposalUpdated(updated.clone()));
        Ok(updated)
    }

    async fn create_flow_fixture(
        &self,
        input: bridge_core::CreateFlowFixtureInput,
    ) -> BridgeResult<bridge_core::FlowTestFixture> {
        self.with_conn(move |conn| flows::create_flow_fixture(conn, &input))
            .await
    }

    async fn list_flow_fixtures(
        &self,
        project_slug: &str,
        flow_id: &str,
    ) -> BridgeResult<Vec<bridge_core::FlowTestFixture>> {
        let project_slug = project_slug.to_string();
        let flow_id = flow_id.to_string();
        self.with_conn(move |conn| flows::list_flow_fixtures(conn, &project_slug, &flow_id))
            .await
    }

    async fn get_flow_fixture(
        &self,
        fixture_id: &str,
    ) -> BridgeResult<Option<bridge_core::FlowTestFixture>> {
        let fixture_id = fixture_id.to_string();
        self.with_conn(move |conn| flows::get_flow_fixture(conn, &fixture_id))
            .await
    }

    async fn delete_flow_fixture(&self, fixture_id: &str) -> BridgeResult<bool> {
        let fixture_id = fixture_id.to_string();
        self.with_conn(move |conn| flows::delete_flow_fixture(conn, &fixture_id))
            .await
    }

    async fn list_block_execution_samples(
        &self,
        project_slug: &str,
        block_id: &str,
        limit: usize,
    ) -> BridgeResult<Vec<bridge_core::BlockExecutionSample>> {
        let project_slug = project_slug.to_string();
        let block_id = block_id.to_string();
        self.with_conn(move |conn| {
            flows::list_block_execution_samples(conn, &project_slug, &block_id, limit)
        })
        .await
    }

    async fn list_child_flow_runs(
        &self,
        parent_run_id: &str,
    ) -> BridgeResult<Vec<bridge_core::FlowRun>> {
        let parent_run_id = parent_run_id.to_string();
        self.with_conn(move |conn| flows::list_child_flow_runs(conn, &parent_run_id))
            .await
    }

    fn subscribe(&self) -> broadcast::Receiver<HubEvent> {
        self.events.subscribe()
    }

    fn emit_event(&self, event: HubEvent) {
        self.emit(event);
    }
}
